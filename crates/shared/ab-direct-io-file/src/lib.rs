//! Cross-platform APIs for working with files using direct I/O.
//!
//! Depending on OS, this will use direct I/O, unbuffered, uncaches passthrough file reads/writes,
//! bypassing as much of OS machinery as possible.
//!
//! NOTE: There are major alignment requirements described here:
//! <https://learn.microsoft.com/en-us/windows/win32/fileio/file-buffering#alignment-and-file-access-requirements>
//! <https://man7.org/linux/man-pages/man2/open.2.html>
//!
//! APIs deliberately only take page-aligned buffers ([`OwnedPages`]) or buffers that are as
//! unaligned in memory as the offset is in the file, so whole pages go to and from disk without
//! copies and there is no need to handle arbitrarily aligned input. Only partially written pages at
//! the edges of a write are copied, see [`DirectIoFile::write_at()`].

#![feature(core_io_borrowed_buf)]
#![cfg_attr(unix, feature(read_buf_at))]
#![cfg_attr(windows, feature(seek_read_exact_seek_write_all))]

// TODO: Windows shims are incomplete under Miri: https://github.com/rust-lang/miri/issues/3482
#[cfg(all(test, not(all(miri, windows))))]
mod tests;

use ab_aligned_buffer::alignment::{Align1, Align4096};
use ab_aligned_buffer::{AlignedBuffer, AllocationError, OwnedAlignedBuffer, SharedAlignedBuffer};
use parking_lot::Mutex;
use std::fs::{File, OpenOptions};
use std::io::BorrowedBuf;
#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;
use std::path::Path;
use std::{io, mem};

/// Page of memory aligned to its size, used for read-modify-write of partially written pages
#[repr(C, align(4096))]
struct Page([u8; OwnedPages::ALIGN as usize]);

const _: () = {
    assert!(align_of::<Page>() == OwnedPages::ALIGN as usize);
};

/// Owned buffer of pages, which are the unit of direct I/O.
///
/// The size of a page is the alignment of the buffer, [`OwnedPages::ALIGN`] bytes. 4096 bytes is a
/// relatively safe size due to sector size on SSDs commonly being 512 or 4096 bytes.
pub type OwnedPages = OwnedAlignedBuffer<Align4096>;
/// Shared buffer of pages, see [`OwnedPages`]
pub type SharedPages = SharedAlignedBuffer<Align4096>;

/// Error of a direct I/O operation
#[derive(Debug, thiserror::Error)]
pub enum DirectIoError {
    /// Failed to allocate a buffer
    #[error("Failed to allocate a buffer: {0}")]
    AllocationFailed(#[from] AllocationError),
    /// I/O error
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

impl From<DirectIoError> for io::Error {
    #[inline]
    fn from(error: DirectIoError) -> Self {
        match error {
            DirectIoError::AllocationFailed(_) => io::Error::new(io::ErrorKind::OutOfMemory, error),
            DirectIoError::Io(error) => error,
        }
    }
}

/// Error of an operation that takes a buffer by value, which is returned back, so that its
/// allocation can be reused
#[derive(Debug, thiserror::Error)]
#[error("{error}")]
pub struct IoBufError<B> {
    /// Low-level error
    pub error: DirectIoError,
    /// Buffer that was given to the operation
    pub buffer: B,
}

impl<B> From<IoBufError<B>> for io::Error {
    #[inline]
    fn from(error: IoBufError<B>) -> Self {
        error.error.into()
    }
}

/// Wrapper data structure for direct/unbuffered/uncached I/O.
///
/// Depending on OS, this will use direct I/O, unbuffered, uncaches passthrough file reads/writes,
/// bypassing as much of OS machinery as possible.
///
/// NOTE: There are major alignment requirements described here:
/// <https://learn.microsoft.com/en-us/windows/win32/fileio/file-buffering#alignment-and-file-access-requirements>
/// <https://man7.org/linux/man-pages/man2/open.2.html>
#[derive(Debug)]
pub struct DirectIoFile {
    file: File,
    /// Serializes read-modify-write of partially written pages
    partial_pages: Mutex<()>,
}

impl DirectIoFile {
    /// Open a file with basic open options at the specified path for direct/unbuffered I/O for
    /// reads and writes.
    ///
    /// `options` allows configuring things like read/write/create/truncate, but custom options
    /// will be overridden internally.
    ///
    /// This is especially important on Windows to prevent huge memory usage.
    #[inline]
    pub fn open<P>(
        #[cfg(any(target_os = "linux", windows))] mut options: OpenOptions,
        #[cfg(not(any(target_os = "linux", windows)))] options: OpenOptions,
        path: P,
    ) -> io::Result<Self>
    where
        P: AsRef<Path>,
    {
        // Direct I/O on Linux
        #[cfg(target_os = "linux")]
        // TODO: Unlock under Miri once supported: https://github.com/rust-lang/miri/issues/4462
        if !cfg!(miri) {
            use std::os::unix::fs::OpenOptionsExt;

            options.custom_flags(libc::O_DIRECT);
        }
        // Unbuffered write-through on Windows
        #[cfg(windows)]
        // TODO: Unlock under Miri once supported: https://github.com/rust-lang/miri/issues/4462
        if !cfg!(miri) {
            use std::os::windows::fs::OpenOptionsExt;

            options.custom_flags(
                windows::Win32::Storage::FileSystem::FILE_FLAG_WRITE_THROUGH.0
                    | windows::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING.0,
            );
        }
        let file = options.open(path)?;

        // Disable caching on macOS
        #[cfg(target_os = "macos")]
        // TODO: Unlock under Miri once supported: https://github.com/rust-lang/miri/issues/4462
        if !cfg!(miri) {
            use std::os::unix::io::AsRawFd;

            // SAFETY: FFI call with correct file descriptor and arguments
            if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_NOCACHE, 1) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }

        Ok(Self {
            file,
            partial_pages: Mutex::new(()),
        })
    }

    /// Get file size, which is the size of the whole device for a block device (see
    /// [`Self::is_block_device()`])
    #[inline]
    pub fn len(&self) -> io::Result<u64> {
        cfg_select! {
            unix => {
                use std::os::unix::fs::FileTypeExt;

                let metadata = self.file.metadata()?;
                if metadata.file_type().is_block_device() {
                    self.block_device_len()
                } else {
                    Ok(metadata.len())
                }
            }
            windows => {
                match self.file.metadata() {
                    Ok(metadata) => Ok(metadata.len()),
                    // File information is not available for disks, volumes and partitions
                    Err(_error) => self.block_device_len(),
                }
            }
            _ => {
                compile_error!("Unsupported platform (consider contributing)")
            }
        }
    }

    /// Returns `Ok(true)` if the file is a block device.
    ///
    /// On Windows these are disks, volumes and partitions opened with paths like
    /// `\\.\PhysicalDrive0` or `\\.\C:`. A block device has a fixed size, it can't be allocated or
    /// resized.
    #[inline]
    pub fn is_block_device(&self) -> io::Result<bool> {
        cfg_select! {
            unix => {
                use std::os::unix::fs::FileTypeExt;

                Ok(self.file.metadata()?.file_type().is_block_device())
            }
            windows => {
                match self.file.metadata() {
                    Ok(_metadata) => Ok(false),
                    // File information is not available for disks, volumes and partitions
                    Err(_error) => self.block_device_len().map(|_len| true),
                }
            }
            _ => {
                compile_error!("Unsupported platform (consider contributing)")
            }
        }
    }

    /// Get the size of a block device
    fn block_device_len(&self) -> io::Result<u64> {
        cfg_select! {
            target_os = "linux" => {
                use std::io::{Seek, SeekFrom};

                // The end of a block device is its size. The position in the file doesn't matter,
                // reads and writes are positional.
                (&self.file).seek(SeekFrom::End(0))
            }
            target_os = "macos" => {
                use std::os::unix::io::AsRawFd;

                // `_IOR('d', 24, uint32_t)` and `_IOR('d', 25, uint64_t)` from `<sys/disk.h>`
                const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
                const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;

                let mut block_size = 0_u32;
                // SAFETY: The file descriptor is open while `self.file` is alive, the request
                // writes a `u32` into the location of a local `u32`
                if unsafe {
                    libc::ioctl(
                        self.file.as_raw_fd(),
                        DKIOCGETBLOCKSIZE,
                        &raw mut block_size,
                    )
                } != 0
                {
                    return Err(io::Error::last_os_error());
                }
                let mut block_count = 0_u64;
                // SAFETY: The file descriptor is open while `self.file` is alive, the request
                // writes a `u64` into the location of a local `u64`
                if unsafe {
                    libc::ioctl(
                        self.file.as_raw_fd(),
                        DKIOCGETBLOCKCOUNT,
                        &raw mut block_count,
                    )
                } != 0
                {
                    return Err(io::Error::last_os_error());
                }

                block_count
                    .checked_mul(u64::from(block_size))
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Block device size overflows `u64`",
                        )
                    })
            }
            windows => {
                use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
                use windows::Win32::Foundation::{ERROR_IO_PENDING, HANDLE, WIN32_ERROR};
                use windows::Win32::System::IO::{
                    DeviceIoControl, GetOverlappedResult, OVERLAPPED,
                };
                use windows::Win32::System::Ioctl::{
                    GET_LENGTH_INFORMATION, IOCTL_DISK_GET_LENGTH_INFO,
                };
                use windows::Win32::System::Threading::CreateEventW;

                // Checked at compile time, the structure is 8 bytes
                const LENGTH_INFO_SIZE: u32 = {
                    assert!(u32::MAX as usize >= size_of::<GET_LENGTH_INFORMATION>());
                    size_of::<GET_LENGTH_INFORMATION>() as u32
                };

                // `io::Error::from()` would keep the `HRESULT` instead of the Win32 error code
                let to_io_error =
                    |error: windows::core::Error| match WIN32_ERROR::from_error(&error) {
                        Some(code) => io::Error::from_raw_os_error(code.0.cast_signed()),
                        None => io::Error::other(error),
                    };

                let handle = HANDLE(self.file.as_raw_handle());

                // A request through a handle opened for overlapped I/O completes asynchronously,
                // it is waited for with a dedicated event, such that other requests through the
                // same handle don't end the wait early
                // SAFETY: FFI call without pointers that creates a new event
                let event =
                    unsafe { CreateEventW(None, true, false, None) }.map_err(to_io_error)?;
                // SAFETY: The event was just created and is owned by nothing else
                let _event = unsafe { OwnedHandle::from_raw_handle(event.0) };
                let mut overlapped = OVERLAPPED {
                    hEvent: event,
                    ..OVERLAPPED::default()
                };
                let mut length_info = GET_LENGTH_INFORMATION::default();
                let mut bytes_returned = 0_u32;

                // SAFETY: The file handle and the event are open until the end of this function.
                // The output buffer is a local `GET_LENGTH_INFORMATION` of the size given, which is
                // what the request writes. `overlapped` and the output buffer outlive the request:
                // it either completes before `DeviceIoControl()` returns or is waited for below.
                let result = unsafe {
                    DeviceIoControl(
                        handle,
                        IOCTL_DISK_GET_LENGTH_INFO,
                        None,
                        0,
                        Some((&raw mut length_info).cast()),
                        LENGTH_INFO_SIZE,
                        Some(&raw mut bytes_returned),
                        Some(&raw mut overlapped),
                    )
                };
                if let Err(error) = result {
                    if error.code() != ERROR_IO_PENDING.to_hresult() {
                        return Err(to_io_error(error));
                    }

                    // SAFETY: The file handle and the event are open until the end of this
                    // function, `overlapped` is the one the pending request was started with.
                    // With `bWait` the function doesn't return until the request has completed.
                    unsafe {
                        GetOverlappedResult(
                            handle,
                            &raw const overlapped,
                            &raw mut bytes_returned,
                            true,
                        )
                    }
                    .map_err(to_io_error)?;
                }

                u64::try_from(length_info.Length)
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            }
            _ => Err(io::Error::from(io::ErrorKind::Unsupported)),
        }
    }

    /// Returns `Ok(true)` if the file is empty
    #[inline]
    pub fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Make sure the file has a specified number of bytes allocated on the disk and its size is at
    /// least `len`.
    ///
    /// Later writes within `len` will not fail due to lack of disk space.
    #[inline]
    pub fn allocate(&self, len: u64) -> io::Result<()> {
        fs4::FileExt::allocate(&self.file, len)?;

        // TODO: Remove once `fs4` extends the file when enough space is already allocated:
        //  https://github.com/al8n/fs4/pull/52
        if self.file.metadata()?.len() < len {
            self.file.set_len(len)?;
        }

        Ok(())
    }

    /// Truncates or extends the underlying file, updating the size of this file to become `len`.
    ///
    /// Note if `len` is larger than the previous file size, it will result in a sparse file. If
    /// you'd like to pre-allocate space on disk, use [`Self::allocate()`], which may be followed by
    /// this method to truncate the file if the new file size is smaller than the previous
    /// ([`Self::allocate()`] doesn't truncate the file).
    #[inline(always)]
    pub fn set_len(&self, len: u64) -> io::Result<()> {
        self.file.set_len(len)
    }

    /// The file direct I/O happens on, for operations this type doesn't wrap, like locking.
    ///
    /// Reads and writes through it bypass the alignment handling of this type.
    #[inline(always)]
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Read `len` bytes at `offset` into `buffer`, replacing its contents.
    ///
    /// Whole pages that cover the requested bytes are read into the buffer, which grows if it
    /// doesn't have enough capacity. Existing contents are discarded, so they are never copied.
    /// The returned buffer contains exactly the requested bytes, which start at
    /// `offset % OwnedPages::ALIGN` from the beginning of the data region of its page-aligned
    /// allocation, see [`OwnedAlignedBuffer::into_empty()`] for reusing it for the next read.
    ///
    /// All pages that cover the requested bytes must exist in the file. The buffer is returned
    /// back on error too.
    #[inline]
    pub fn read_at(
        &self,
        mut buffer: OwnedPages,
        len: u32,
        offset: u64,
    ) -> Result<OwnedAlignedBuffer<Align1>, IoBufError<OwnedPages>> {
        if len == 0 {
            buffer.truncate(0);
            return Ok(buffer.into_start_align());
        }

        let head = u32::try_from(offset % u64::from(OwnedPages::ALIGN))
            .expect("Smaller than the size of a page; qed");
        let Some((end, span)) = head
            .checked_add(len)
            .and_then(|end| Some((end, end.checked_next_multiple_of(OwnedPages::ALIGN)?)))
        else {
            return Err(IoBufError {
                error: AllocationError::CapacityOverflow.into(),
                buffer,
            });
        };

        if let Err(error) = self.read_pages_into(&mut buffer, span, offset - u64::from(head)) {
            return Err(IoBufError { error, buffer });
        }

        let mut buffer = buffer.into_start_align::<Align1>();
        buffer.truncate(end);
        if !buffer.set_offset(head) {
            unreachable!(
                "Contents are `head + len` bytes at the beginning of the data region; qed"
            );
        }
        Ok(buffer)
    }

    /// Read `num_pages` pages at `page_offset` (in pages) into `buffer`, replacing its contents.
    ///
    /// The buffer grows if it doesn't have enough capacity. Existing contents are discarded, so
    /// they are never copied. All pages must exist in the file. The buffer is returned back on
    /// error too.
    #[inline]
    pub fn read_pages_at(
        &self,
        mut buffer: OwnedPages,
        num_pages: u32,
        page_offset: u64,
    ) -> Result<OwnedPages, IoBufError<OwnedPages>> {
        let Some(len) = num_pages.checked_mul(OwnedPages::ALIGN) else {
            return Err(IoBufError {
                error: AllocationError::CapacityOverflow.into(),
                buffer,
            });
        };
        let Some(offset) = page_offset.checked_mul(u64::from(OwnedPages::ALIGN)) else {
            return Err(IoBufError {
                error: io::Error::from(io::ErrorKind::InvalidInput).into(),
                buffer,
            });
        };

        match self.read_pages_into(&mut buffer, len, offset) {
            Ok(()) => Ok(buffer),
            Err(error) => Err(IoBufError { error, buffer }),
        }
    }

    /// Write the contents of `buffer` at `offset`.
    ///
    /// The contents must be as unaligned in memory as `offset` is in the file, both must have the
    /// same offset within a page, which is the case for a buffer returned by [`Self::read_at()`]
    /// at the same offset and for page-aligned buffers written at page-aligned offsets, otherwise
    /// [`io::ErrorKind::InvalidInput`] is returned. Whole pages are written directly from the
    /// buffer. Partially written pages at the beginning and the end are read from the file first,
    /// so they must exist in the file, and are written from a page on the stack, serialized with
    /// other such writes. The buffer is returned back on error too.
    #[inline]
    pub fn write_at<B>(&self, buffer: B, offset: u64) -> Result<B, IoBufError<B>>
    where
        B: AlignedBuffer,
    {
        match self.write_bytes(&buffer, offset) {
            Ok(()) => Ok(buffer),
            Err(error) => Err(IoBufError {
                error: error.into(),
                buffer,
            }),
        }
    }

    /// Read `len` bytes (whole pages) at page-aligned `offset` into `buffer`, replacing its
    /// contents
    fn read_pages_into(
        &self,
        buffer: &mut OwnedPages,
        len: u32,
        offset: u64,
    ) -> Result<(), DirectIoError> {
        // Content is replaced and moved to the beginning of the data region, so nothing is copied
        // if the buffer has to grow
        *buffer = mem::take(buffer).into_empty();
        buffer.try_ensure_capacity(len)?;

        self.read_exact(
            BorrowedBuf::from(&mut buffer.spare_capacity_mut()[..len as usize]),
            offset,
        )?;
        // SAFETY: `len` bytes were just read
        unsafe {
            buffer.set_len(len);
        }

        Ok(())
    }

    /// Read exactly the capacity of `buf` at `offset`, `buf` and `offset` are page-aligned and the
    /// capacity of `buf` is a multiple of the page size
    fn read_exact(&self, mut buf: BorrowedBuf<'_, u8>, offset: u64) -> io::Result<()> {
        debug_assert!(
            offset.is_multiple_of(u64::from(OwnedPages::ALIGN))
                && buf.capacity().is_multiple_of(OwnedPages::ALIGN as usize)
                && buf
                    .filled()
                    .as_ptr()
                    .addr()
                    .is_multiple_of(OwnedPages::ALIGN as usize),
            "Direct I/O requires page alignment"
        );

        cfg_select! {
            unix => self.file.read_buf_exact_at(buf.unfilled(), offset),
            windows => self.file.seek_read_buf_exact(buf.unfilled(), offset),
            _ => {
                compile_error!("Unsupported platform (consider contributing)")
            }
        }
    }

    /// Write `bytes` at `offset`, both have the same offset within a page
    fn write_bytes(&self, mut bytes: &[u8], mut offset: u64) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }

        let page = OwnedPages::ALIGN as usize;
        let head = usize::try_from(offset % u64::from(OwnedPages::ALIGN))
            .expect("Smaller than the size of a page; qed");
        if bytes.as_ptr().addr() % page != head {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Bytes have a different offset within a page than the file offset",
            ));
        }

        // Offsets are only advanced after a successful write at a smaller offset, which the OS
        // only accepts far below `u64::MAX`, so they don't overflow
        if head != 0 {
            let prefix;
            (prefix, bytes) = bytes.split_at((page - head).min(bytes.len()));
            let page_offset = offset - offset % u64::from(OwnedPages::ALIGN);
            self.write_partial_page(prefix, page_offset, head)?;
            offset = page_offset + u64::from(OwnedPages::ALIGN);
        }

        let middle;
        (middle, bytes) = bytes.split_at(bytes.len() - bytes.len() % page);
        if !middle.is_empty() {
            self.write_pages(middle, offset)?;
            offset += u64::try_from(middle.len()).expect("Buffers are smaller than 4 GiB; qed");
        }

        if !bytes.is_empty() {
            self.write_partial_page(bytes, offset, 0)?;
        }

        Ok(())
    }

    /// Write whole pages at page-aligned `offset`, `bytes` are page-aligned in memory
    fn write_pages(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        debug_assert!(
            offset.is_multiple_of(u64::from(OwnedPages::ALIGN))
                && bytes.len().is_multiple_of(OwnedPages::ALIGN as usize)
                && bytes
                    .as_ptr()
                    .addr()
                    .is_multiple_of(OwnedPages::ALIGN as usize),
            "Direct I/O requires page alignment"
        );

        cfg_select! {
            unix => self.file.write_all_at(bytes, offset),
            windows => self.file.seek_write_all(bytes, offset),
            _ => {
                compile_error!("Unsupported platform (consider contributing)")
            }
        }
    }

    /// Write `bytes` at `start` within the page at page-aligned `page_offset`, the rest of the
    /// page is read from the file first
    fn write_partial_page(&self, bytes: &[u8], page_offset: u64, start: usize) -> io::Result<()> {
        let mut page = Page([0; _]);

        // Read-modify-write of pages is serialized, such that concurrent writes to different bytes
        // of the same page don't overwrite each other
        let _guard = self.partial_pages.lock();

        self.read_exact(BorrowedBuf::from(page.0.as_mut_slice()), page_offset)?;
        page.0[start..][..bytes.len()].copy_from_slice(bytes);
        self.write_pages(&page.0, page_offset)
    }
}
