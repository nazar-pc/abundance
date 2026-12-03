mod log;
pub(crate) mod storage_item;
#[cfg(test)]
mod tests;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{DatabaseParameters, StorageItemPageGroupHeader};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::commit::StorageItemTemporaryCommit;
use crate::storage_backend::{
    ClientDatabaseStorageBackend, OwnedPages, SharedPages, StorageBackendError,
};
use crate::storage_backend_adapter::log::{LogEnd, LogStream, first_page_group_header};
use crate::storage_backend_adapter::storage_item::{
    SessionValue, StorageItem, StorageItemContainer, StorageItemLayout, StorageItemLink,
    UniqueStorageItem,
};
use crate::{
    ClientDatabaseError, ClientDatabaseFormatError, ClientDatabaseFormatOptions, DatabaseId,
    PageGroupSizeError,
};
use ab_aligned_buffer::AllocationError;
use ab_io_type::trivial_type::TrivialType;
use enum_map::{EnumMap, enum_map};
use futures::FutureExt;
use futures::channel::oneshot;
use rand::TryRng;
use rand::rngs::SysRng;
use std::collections::VecDeque;
use std::task::Poll;
use std::{future, io, iter};
use tracing::debug;

/// Current database version
const DATABASE_VERSION: u8 = 0;
/// Each page group at minimum has a header and a next page group entry
const NUM_PAGE_GROUP_OVERHEAD_PAGES: u32 = 2;

#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType, enum_map::Enum)]
#[repr(u8)]
pub(crate) enum PageGroupKind {
    /// These pages are stored permanently and are never freed
    Permanent = 0,
    /// These pages are temporary and are freed over time as blocks become buried deeper in
    /// blockchain history
    Temporary = 1,
}

impl PageGroupKind {
    /// Index of the page group the log of this kind starts in
    const fn first_page_group_index(self) -> u32 {
        match self {
            Self::Permanent => 0,
            Self::Temporary => 1,
        }
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct WriteLocation {
    pub(crate) page_offset: u32,
    pub(crate) num_pages: u32,
}

#[derive(Debug)]
enum WriteBufferEntry {
    /// Buffer that can be reused for the next write
    Free(OwnedPages),
    /// Write was submitted to the storage backend, but its result was not observed yet.
    ///
    /// Reads of the storage item are served from memory since the write may not have reached the
    /// storage backend yet.
    ///
    /// An entry stays occupied after its write failed or was aborted, since no further writes are
    /// allowed and its pages may not be in the storage backend.
    Occupied {
        /// Location of the storage item
        location: WriteLocation,
        /// Pages of the storage item
        item_pages: SharedPages,
        receiver: oneshot::Receiver<(Result<(), StorageBackendError>, SharedPages)>,
    },
}

#[derive(Debug)]
pub(crate) struct StorageItemHandlerArg<SI> {
    pub(crate) storage_item: SI,
    pub(crate) page_offset: u32,
    pub(crate) num_pages: u32,
}

/// Permanent or temporary storage item replayed by [`StorageBackendAdapter::open()`]
#[derive(Debug)]
pub(crate) enum ReplayedStorageItem {
    Permanent(StorageItemHandlerArg<StorageItemPermanent>),
    Temporary(StorageItemHandlerArg<StorageItemTemporary>),
}

#[derive(Debug)]
pub(crate) struct StorageBackendAdapter<StorageBackend> {
    database_parameters: DatabaseParameters,
    storage_backend: StorageBackend,
    /// Entries are reused in the order they were occupied, from front to back, see
    /// [`Self::take_write_buffer_entry()`]
    write_buffer: VecDeque<WriteBufferEntry>,
    log_ends: EnumMap<PageGroupKind, LogEnd>,
    /// Indices of free page groups.
    ///
    /// Newly freed page groups are added to the back, the oldest freed page groups are pulled from
    /// the front. [`Self::open()`] puts them in index order, so page groups are reused from the
    /// start of the storage backend.
    free_page_groups: VecDeque<u32>,
    /// Link to the permanent storage item whose commit is not submitted yet
    pending_commit: Option<StorageItemLink>,
    /// Session value of storage items written after [`Self::open()`]
    session_value: SessionValue,
    had_write_failure: bool,
}

/// Check that a page group of `page_group_size` pages has space for a storage item next to its
/// header and next page group entry, and fits into a storage backend of `num_pages` pages.
///
/// A whole page group must also fit into a buffer, which is necessary for reading it.
#[cfg_attr(
    target_pointer_width = "64",
    expect(
        clippy::absurd_extreme_comparisons,
        reason = "Max capacity is only lower than `u32::MAX` on 32-bit platforms"
    )
)]
fn check_page_group_size(page_group_size: u32, num_pages: u32) -> Result<(), PageGroupSizeError> {
    // TODO: Check that the largest storage item fits into a page group and that the storage
    //  backend fits the upper bound of the database size, once both follow from chain
    //  parameters
    if page_group_size <= NUM_PAGE_GROUP_OVERHEAD_PAGES {
        return Err(PageGroupSizeError::TooSmall { page_group_size });
    }
    if page_group_size > num_pages {
        return Err(PageGroupSizeError::TooLarge {
            page_group_size,
            num_pages,
        });
    }
    if page_group_size
        .checked_mul(OwnedPages::ALIGN)
        .is_none_or(|capacity| capacity > OwnedPages::MAX_CAPACITY)
    {
        return Err(PageGroupSizeError::ExceedsBufferCapacity { page_group_size });
    }

    Ok(())
}

/// Reclaim the buffer of `pages` for further reads.
///
/// Storage items are not supposed to keep references to the pages they were read from beyond
/// the storage item handler, but if they do, the next read allocates a new buffer.
fn reclaim_buffer(pages: SharedPages) -> OwnedPages {
    pages.try_into_owned().unwrap_or_else(|_pages| {
        debug!("Pages are still referenced, the next read allocates a new buffer");

        OwnedPages::EMPTY
    })
}

impl<StorageBackend> StorageBackendAdapter<StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Follow both logs from their first page groups and call the storage item handler for every
    /// storage item in the order they were written in.
    ///
    /// Every commit takes the next storage item of the permanent log, which must be the one it
    /// links to, otherwise both logs end in front of them. Page groups on neither log are free.
    pub(crate) async fn open<StorageItemHandler>(
        write_buffer_size: usize,
        mut storage_item_handler: StorageItemHandler,
        storage_backend: StorageBackend,
    ) -> Result<Self, ClientDatabaseError>
    where
        StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
    {
        let mut permanent_log_stream =
            LogStream::<_, StorageItemPermanent>::new(&storage_backend).await?;
        // TODO: Once temporary page groups are freed, the temporary log no longer starts in its
        //  first page group. Where it starts has to be recorded, since freed page groups keep
        //  valid headers. The header of a temporary page group needs the link to the last
        //  committed permanent storage item, which the writer has to track for that, so permanent
        //  storage items whose commits were freed are still replayed. A freed page group can only
        //  be reused after a flush of the writes that freed it, nothing waits for writes to reach
        //  the disk otherwise.
        let mut temporary_log_stream =
            LogStream::<_, StorageItemTemporary>::new(&permanent_log_stream).await?;
        while let Some((arg, _link)) = temporary_log_stream.next().await? {
            let StorageItemTemporary::Commit(StorageItemTemporaryCommit { link }) =
                arg.storage_item
            else {
                storage_item_handler(ReplayedStorageItem::Temporary(arg))?;
                continue;
            };

            if let Some((permanent_arg, permanent_link)) = permanent_log_stream.next().await?
                && permanent_link == link
            {
                storage_item_handler(ReplayedStorageItem::Permanent(permanent_arg))?;
                continue;
            }

            // The commit doesn't link to the next permanent storage item, like when that one was
            // lost in a crash while its commit reached the disk
            permanent_log_stream.end_before_last_entry();
            temporary_log_stream.end_before_last_entry();
            break;
        }

        let database_parameters = permanent_log_stream.database_parameters();
        let (permanent_log_end, mut used_page_groups) = permanent_log_stream.finish();
        let (temporary_log_end, temporary_page_groups) = temporary_log_stream.finish();
        used_page_groups.extend(temporary_page_groups);
        used_page_groups.sort_unstable();
        if let Some(&[page_group_index, _]) = used_page_groups
            .array_windows()
            .find(|[left, right]| left == right)
        {
            return Err(ClientDatabaseError::PageGroupUsedMoreThanOnce { page_group_index });
        }
        let num_page_groups = storage_backend.num_pages() / database_parameters.page_group_size;
        let free_page_groups = (0..num_page_groups)
            .filter(|page_group_index| used_page_groups.binary_search(page_group_index).is_err())
            .collect();

        let session_value = SessionValue::random()
            .map_err(|error| ClientDatabaseError::FailedToGenerateSessionValue { error })?;

        Ok(Self {
            database_parameters,
            storage_backend,
            write_buffer: iter::repeat_with(|| WriteBufferEntry::Free(OwnedPages::EMPTY))
                .take(write_buffer_size)
                .collect(),
            log_ends: enum_map! {
                PageGroupKind::Permanent => permanent_log_end,
                PageGroupKind::Temporary => temporary_log_end,
            },
            free_page_groups,
            pending_commit: None,
            session_value,
            had_write_failure: false,
        })
    }

    pub(crate) async fn format(
        storage_backend: &StorageBackend,
        options: ClientDatabaseFormatOptions,
    ) -> Result<(), ClientDatabaseFormatError> {
        let page_group_size = options.page_group_size.get();
        check_page_group_size(page_group_size, storage_backend.num_pages())
            .map_err(|error| ClientDatabaseFormatError::InvalidPageGroupSize { error })?;

        let mut buffer = OwnedPages::EMPTY;

        if !options.force {
            let (result, read_buffer) = storage_backend
                .read(buffer, 1, 0)
                .await
                .map_err(|_error| ClientDatabaseFormatError::ReadRequestCancelled)?;
            result.map_err(|error| ClientDatabaseFormatError::ReadError {
                error: error.into(),
            })?;
            let pages = read_buffer.into_shared();

            if first_page_group_header(&pages).is_some() {
                return Err(ClientDatabaseFormatError::AlreadyFormatted);
            }

            buffer = reclaim_buffer(pages);
        }

        let container = StorageItemContainer {
            sequence_number: 0,
            storage_item: StorageItemPermanent::PageGroupHeader(StorageItemPageGroupHeader::new(
                DatabaseParameters {
                    database_id: DatabaseId::new({
                        let mut id = [0; 32];
                        SysRng.try_fill_bytes(&mut id)?;
                        id
                    }),
                    database_version: DATABASE_VERSION,
                    page_group_size,
                },
                PageGroupKind::Permanent,
            )?),
        };
        // Page group header always takes a single page, just like when it is written in front of
        // another storage item
        let layout = StorageItemLayout::new(&container.storage_item).map_err(io::Error::other)?;
        Self::write_pages_to_buffer(
            &container,
            layout,
            None,
            StorageItemLink::NONE,
            SessionValue::random().map_err(|error| {
                ClientDatabaseFormatError::FailedToGenerateSessionValue { error }
            })?,
            &mut buffer,
            0,
        )?;

        let (result, _buffer) = storage_backend
            .write(buffer.into_shared(), 0)
            .await
            .map_err(|_cancelled| ClientDatabaseFormatError::WriteRequestCancelled)?;
        result.map_err(io::Error::from)?;

        Ok(())
    }

    pub(super) async fn read_storage_item<SI>(
        &self,
        write_location: WriteLocation,
    ) -> io::Result<SI>
    where
        SI: UniqueStorageItem,
    {
        // The write may not have reached the storage backend yet
        if let Some(item_pages) = self.write_buffer.iter().find_map(|entry| {
            if let WriteBufferEntry::Occupied {
                location,
                item_pages,
                receiver: _,
            } = entry
                && *location == write_location
            {
                Some(item_pages)
            } else {
                None
            }
        }) {
            let (container, _num_pages) = StorageItemContainer::read_from_pages(item_pages)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

            return Ok(container.storage_item);
        }

        let WriteLocation {
            page_offset,
            num_pages,
        } = write_location;

        let (result, pages) = self
            .storage_backend
            .read(OwnedPages::EMPTY, num_pages, page_offset)
            .await
            .map_err(|_cancelled| {
                io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Storage backend read was aborted",
                )
            })?;
        result?;

        let (container, _num_pages) =
            StorageItemContainer::read_from_pages(&pages.into_shared())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        Ok(container.storage_item)
    }

    pub(super) async fn write_storage_item<SI>(
        &mut self,
        storage_item: SI,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
    {
        self.write_storage_item_on_submitted(storage_item, || {})
            .await
    }

    /// Like [`Self::write_storage_item()`], but calls `on_submitted` once the write of
    /// `storage_item` is submitted, even if this future is dropped afterwards
    pub(super) async fn write_storage_item_on_submitted<SI, OnSubmitted>(
        &mut self,
        storage_item: SI,
        on_submitted: OnSubmitted,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
        OnSubmitted: FnOnce(),
    {
        debug_assert!(
            storage_item.as_page_group_header().is_none()
                && storage_item.as_next_page_group().is_none()
                && !storage_item.is_commit(),
            "Page group headers, next page group entries and commits are written by the adapter \
            itself"
        );

        if self.had_write_failure {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Previous write operation failed, writes are not allowed until restart",
            ));
        }

        self.write_storage_item_inner(storage_item, on_submitted)
            .await
            .inspect_err(|_error| {
                self.had_write_failure = true;
            })
    }

    /// Write the commit left pending by a dropped future, if there is one
    pub(super) async fn write_pending_commit(&mut self) -> io::Result<()> {
        if self.had_write_failure {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Previous write operation failed, writes are not allowed until restart",
            ));
        }

        self.write_pending_commit_inner()
            .await
            .inspect_err(|_error| {
                self.had_write_failure = true;
            })
    }

    /// Write `storage_item` at the end of the log of its page group kind, followed by its commit if
    /// it is permanent.
    ///
    /// A commit left pending by a dropped future is written first.
    async fn write_storage_item_inner<SI, OnSubmitted>(
        &mut self,
        storage_item: SI,
        on_submitted: OnSubmitted,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
        OnSubmitted: FnOnce(),
    {
        self.write_pending_commit_inner().await?;
        let write_location = self.write_entry(storage_item, on_submitted).await?;
        self.write_pending_commit_inner().await?;

        Ok(write_location)
    }

    /// Write the commit of [`Self::pending_commit`], if there is one
    async fn write_pending_commit_inner(&mut self) -> io::Result<()> {
        if let Some(link) = self.pending_commit {
            self.write_entry(
                StorageItemTemporary::Commit(StorageItemTemporaryCommit { link }),
                || {},
            )
            .await?;
        }

        Ok(())
    }

    /// Write `storage_item` at the end of the log of its page group kind and call `on_submitted`
    /// once its write is submitted.
    ///
    /// If it doesn't fit into the rest of the active page group, a next page group entry is written
    /// first, and the storage item goes into the next page group with its header in front.
    async fn write_entry<SI, OnSubmitted>(
        &mut self,
        storage_item: SI,
        on_submitted: OnSubmitted,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
        OnSubmitted: FnOnce(),
    {
        let page_group_size = self.database_parameters.page_group_size;
        let layout = StorageItemLayout::new(&storage_item)
            .map_err(|error| io::Error::new(io::ErrorKind::QuotaExceeded, error))?;
        let num_pages = layout.num_pages;
        let max_num_pages = page_group_size - NUM_PAGE_GROUP_OVERHEAD_PAGES;
        if num_pages > max_num_pages {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                format!(
                    "Storage item is too large: {num_pages} pages, max supported is \
                    {max_num_pages} pages"
                ),
            ));
        }

        // The storage item must leave a page for a next page group entry, which it always does in
        // an empty page group
        if self.log_ends[SI::PAGE_GROUP_KIND].inner_next_page_offset + num_pages >= page_group_size
        {
            let Some(&page_group_index) = self.free_page_groups.front() else {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "No free pages available to write a new storage item",
                ));
            };
            let next_page_group =
                SI::from_next_page_group(StorageItemNextPageGroup { page_group_index });
            let next_page_group_layout =
                StorageItemLayout::new(&next_page_group).map_err(io::Error::other)?;
            self.write_log_entry(next_page_group, next_page_group_layout, || {})
                .await?;
        }

        self.write_log_entry(storage_item, layout, on_submitted)
            .await
    }

    /// Write `storage_item` with `layout` at the end of the log of its page group kind, with a page
    /// group header in front of it if the active page group is empty, and return its location.
    /// `on_submitted` is called once it is submitted.
    ///
    /// Taking a free write buffer entry is the only await before the write is submitted, and
    /// nothing that affects the log changes before it, so a dropped future leaves no gap in the
    /// log.
    async fn write_log_entry<SI, OnSubmitted>(
        &mut self,
        storage_item: SI,
        layout: StorageItemLayout,
        on_submitted: OnSubmitted,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
        OnSubmitted: FnOnce(),
    {
        let page_group_kind = SI::PAGE_GROUP_KIND;
        let page_group_size = self.database_parameters.page_group_size;
        let log_end = &self.log_ends[page_group_kind];
        let previous_link = log_end.last_link;
        let maybe_page_group_header = if log_end.inner_next_page_offset == 0 {
            // Only the first temporary page group can be missing, in a storage backend with a
            // single page group
            if log_end.page_group_index >= self.storage_backend.num_pages() / page_group_size {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    format!("Page group {} doesn't exist", log_end.page_group_index),
                ));
            }

            Some(StorageItemContainer {
                sequence_number: log_end.next_sequence_number,
                storage_item: SI::from_page_group_header(
                    StorageItemPageGroupHeader::new(self.database_parameters, page_group_kind)
                        .map_err(io::Error::other)?,
                ),
            })
        } else {
            None
        };
        let container = StorageItemContainer {
            sequence_number: log_end.next_sequence_number
                + u64::from(maybe_page_group_header.is_some()),
            storage_item,
        };
        let num_pages = layout.num_pages;

        // In case buffering is disabled, a buffer is allocated on demand below
        let maybe_buffer = if self.write_buffer.is_empty() {
            None
        } else {
            Some(self.take_write_buffer_entry().await?)
        };

        let log_end = &mut self.log_ends[page_group_kind];
        let write_page_offset =
            log_end.page_group_index * page_group_size + log_end.inner_next_page_offset;
        log_end.next_sequence_number = container.sequence_number + 1;
        if let Some(next_page_group) = container.storage_item.as_next_page_group() {
            let page_group_index = self
                .free_page_groups
                .pop_front()
                .expect("Caller checked there is one, waiting doesn't change page groups; qed");
            debug_assert_eq!(
                page_group_index, next_page_group.page_group_index,
                "Caller names the first free page group"
            );
            log_end.page_group_index = page_group_index;
            log_end.inner_next_page_offset = 0;
        } else {
            // Add a page that corresponds to the page group header
            log_end.inner_next_page_offset +=
                num_pages + u32::from(maybe_page_group_header.is_some());
        }

        let is_buffered = maybe_buffer.is_some();
        let mut buffer = maybe_buffer.unwrap_or(OwnedPages::EMPTY);
        let (page_offset, link) = match Self::write_pages_to_buffer(
            &container,
            layout,
            maybe_page_group_header.as_ref(),
            previous_link,
            self.session_value,
            &mut buffer,
            write_page_offset,
        ) {
            Ok(result) => result,
            Err(error) => {
                if is_buffered {
                    self.write_buffer.push_back(WriteBufferEntry::Free(buffer));
                }
                return Err(error);
            }
        };
        self.log_ends[page_group_kind].last_link = link;
        if container.storage_item.is_commit() {
            self.pending_commit = None;
        } else if page_group_kind == PageGroupKind::Permanent
            && container.storage_item.as_next_page_group().is_none()
        {
            self.pending_commit = Some(link);
        }
        on_submitted();
        let location = WriteLocation {
            page_offset,
            num_pages,
        };

        // In case buffering is disabled, wait for write to finish
        if !is_buffered {
            let (result, _buffer) = self
                .storage_backend
                .write(buffer.into_shared(), write_page_offset)
                .await
                .map_err(|_cancelled| {
                    io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Storage backend write was aborted",
                    )
                })?;
            result?;

            return Ok(location);
        }

        let buffer = buffer.into_shared();
        let item_pages = if maybe_page_group_header.is_some() {
            buffer
                .get_slice(SharedPages::ALIGN..)
                .and_then(|item_pages| item_pages.try_into_start_align().ok())
                .expect(
                    "Page group header page is in front of storage item pages, which start at a \
                    page boundary; qed",
                )
        } else {
            buffer.clone()
        };
        let receiver = self.storage_backend.write(buffer, write_page_offset);
        self.write_buffer.push_back(WriteBufferEntry::Occupied {
            location,
            item_pages,
            receiver,
        });

        Ok(location)
    }

    /// Wait for the first write buffer entry that is free or whose write finished, remove it and
    /// return its buffer.
    ///
    /// Entries in front of it are still in flight, so entries are reused in the order they were
    /// occupied, which bounds how long a finished write keeps its pages in memory.
    async fn take_write_buffer_entry(&mut self) -> io::Result<OwnedPages> {
        future::poll_fn(|cx| {
            for index in 0..self.write_buffer.len() {
                let written_buffer = match &mut self.write_buffer[index] {
                    WriteBufferEntry::Free(_buffer) => None,
                    WriteBufferEntry::Occupied {
                        location: _,
                        item_pages: _,
                        receiver,
                    } => match receiver.poll_unpin(cx) {
                        Poll::Ready(Ok((Ok(()), buffer))) => Some(buffer),
                        // Write failed, the entry stays occupied since its pages may not be in the
                        // storage backend
                        Poll::Ready(Ok((Err(error), _buffer))) => {
                            return Poll::Ready(Err(io::Error::from(error)));
                        }
                        Poll::Ready(Err(_cancelled)) => {
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "Storage backend write was aborted",
                            )));
                        }
                        Poll::Pending => {
                            continue;
                        }
                    },
                };

                // The entry is removed before the written buffer is reclaimed, since pages of the
                // storage item reference it. The buffer is reused unless it is still referenced
                // elsewhere (like by storage items that were read from it), in which case a new
                // one will be allocated.
                let buffer = match self.write_buffer.remove(index) {
                    Some(WriteBufferEntry::Free(buffer)) => buffer,
                    Some(WriteBufferEntry::Occupied {
                        location: _,
                        item_pages: _,
                        receiver: _,
                    })
                    | None => written_buffer
                        .and_then(|buffer| buffer.try_into_owned().ok())
                        .unwrap_or(OwnedPages::EMPTY),
                };
                return Poll::Ready(Ok(buffer));
            }

            Poll::Pending
        })
        .await
    }

    /// Write a storage item with `layout` with an optional page group header in front of it into
    /// `buffer`, replacing its contents.
    ///
    /// The first of them links to the storage item `previous_link` links to, both have
    /// `session_value`.
    ///
    /// Returns page offset at which an item is written based on `preliminary_page_offset` and the
    /// link to the storage item.
    #[inline(always)]
    fn write_pages_to_buffer<SI>(
        container: &StorageItemContainer<SI>,
        layout: StorageItemLayout,
        maybe_page_group_header: Option<&StorageItemContainer<SI>>,
        previous_link: StorageItemLink,
        session_value: SessionValue,
        buffer: &mut OwnedPages,
        preliminary_page_offset: u32,
    ) -> io::Result<(u32, StorageItemLink)>
    where
        SI: StorageItem,
    {
        // Content is replaced, so nothing is copied if the buffer has to grow
        buffer.truncate(0);
        let num_pages_to_write = layout.num_pages + u32::from(maybe_page_group_header.is_some());
        num_pages_to_write
            .checked_mul(OwnedPages::ALIGN)
            .ok_or(AllocationError::CapacityOverflow)
            .and_then(|length| buffer.try_ensure_capacity(length))
            .map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;

        let (result, page_offset) = if let Some(page_group_header) = maybe_page_group_header {
            let page_group_header_layout = StorageItemLayout::new(&page_group_header.storage_item)
                .map_err(io::Error::other)?;
            let result = page_group_header
                .write_to_pages(
                    page_group_header_layout,
                    previous_link,
                    session_value,
                    buffer,
                )
                .and_then(|page_group_header_link| {
                    container.write_to_pages(layout, page_group_header_link, session_value, buffer)
                });

            // +1 because the page header was written in front of the storage item
            (result, preliminary_page_offset + 1)
        } else {
            (
                container.write_to_pages(layout, previous_link, session_value, buffer),
                preliminary_page_offset,
            )
        };
        let link = result.map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;

        Ok((page_offset, link))
    }
}
