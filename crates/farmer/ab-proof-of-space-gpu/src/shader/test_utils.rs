use wgpu::Buffer;

/// Copy the contents of a mapped buffer and unmap it.
///
/// # Panics
/// Panics if the buffer is not mapped or its size is different from the size of `T`.
///
/// # Safety
/// Contents of the buffer must be a valid value of type `T`.
pub(super) unsafe fn read_buffer<T>(buffer: &Buffer) -> Box<T>
where
    T: Copy,
{
    let mut contents = Box::<T>::new_uninit();

    {
        let mapped_range = buffer.get_mapped_range(..).unwrap();
        assert_eq!(mapped_range.len(), size_of::<T>());
        // SAFETY: Both are of the size of `T` and do not overlap since `contents` was just
        // allocated, there are no alignment requirements for bytes
        unsafe {
            contents
                .as_mut_ptr()
                .cast::<u8>()
                .copy_from_nonoverlapping(mapped_range.as_ptr(), mapped_range.len());
        }
    }
    buffer.unmap();

    // SAFETY: Fully initialized above, the caller guarantees that the value is valid
    unsafe { contents.assume_init() }
}
