pub(crate) mod log_stream;
pub(crate) mod storage_item;
#[cfg(test)]
mod tests;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{DatabaseParameters, StorageItemPageGroupHeader};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::commit::StorageItemTemporaryCommit;
use crate::page_group::temporary::page_group_header::StorageItemTemporaryPageGroupHeader;
use crate::storage_backend::{
    ClientDatabaseStorageBackend, OwnedPages, SharedPages, StorageBackendError,
};
use crate::storage_backend_adapter::log_stream::{
    LogEnd, LogStream, StorageItemHandlerArg, read_pages,
};
use crate::storage_backend_adapter::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemLayout,
    StorageItemLink, UniqueStorageItem,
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
use std::collections::{BTreeMap, VecDeque};
use std::task::{Context, Poll, ready};
use std::{cmp, future, io, mem};
use tracing::{debug, error, warn};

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
    //  backend fits about twice the upper bound of the database size plus one page group, once
    //  both follow from chain parameters (freed page groups must stay intact for a while, see the
    //  crate documentation)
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

/// Page group header of the first page group in `first_page`, `None` if the storage backend is
/// not formatted
fn first_page_group_header(first_page: &SharedPages) -> Option<StorageItemPageGroupHeader> {
    let storage_item = EncodedStorageItem::read_from_pages(first_page).ok()?;
    if !(storage_item.sequence_number == 0 && storage_item.previous_link == StorageItemLink::NONE) {
        return None;
    }

    if let StorageItemContainer {
        sequence_number: _,
        storage_item: StorageItemPermanent::PageGroupHeader(page_group_header),
    } = storage_item.decode().ok()?
    {
        Some(page_group_header)
    } else {
        None
    }
}

/// Read the page group header of the first page, which defines the database, check that the
/// database can be opened and return its parameters
pub(crate) async fn read_database_parameters<StorageBackend>(
    storage_backend: &StorageBackend,
) -> Result<DatabaseParameters, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    let first_page = read_pages(storage_backend, OwnedPages::EMPTY, 1, 0)
        .await?
        .into_shared();
    let page_group_header =
        first_page_group_header(&first_page).ok_or(ClientDatabaseError::Unformatted)?;

    let database_parameters = page_group_header.database_parameters();
    if database_parameters.database_version != DATABASE_VERSION {
        return Err(ClientDatabaseError::UnsupportedDatabaseVersion {
            database_version: database_parameters.database_version,
        });
    }
    check_page_group_size(
        database_parameters.page_group_size,
        storage_backend.num_pages(),
    )
    .map_err(|error| ClientDatabaseError::InvalidPageGroupSize { error })?;
    if page_group_header.page_group_kind != PageGroupKind::Permanent {
        return Err(ClientDatabaseError::NonPermanentFirstPageGroup);
    }

    Ok(database_parameters)
}

/// Storage item of a single page at `page_offset`, `None` if there is no valid one there, reading
/// into `buffer`
pub(crate) async fn read_storage_item_at<StorageBackend, SI>(
    storage_backend: &StorageBackend,
    buffer: &mut OwnedPages,
    page_offset: u32,
) -> Result<Option<StorageItemContainer<SI>>, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    SI: StorageItem,
{
    let page = read_pages(storage_backend, mem::take(buffer), 1, page_offset)
        .await?
        .into_shared();
    let maybe_container = EncodedStorageItem::read_from_pages(&page)
        .ok()
        .and_then(|encoded| encoded.decode().ok());
    *buffer = page.try_into_owned().unwrap_or_default();

    Ok(maybe_container)
}

/// Write that was submitted to the storage backend and didn't finish yet
#[derive(Debug)]
struct WriteInFlight {
    /// Location of the storage item
    location: WriteLocation,
    receiver: oneshot::Receiver<(Result<(), StorageBackendError>, SharedPages)>,
}

/// Permanent or temporary storage item replayed by [`StorageBackendAdapter::open()`]
#[derive(Debug)]
pub(crate) enum ReplayedStorageItem {
    /// Replay starts over, everything replayed before is discarded
    Start,
    Permanent(StorageItemHandlerArg<StorageItemPermanent>),
    Temporary(StorageItemHandlerArg<StorageItemTemporary>),
}

/// Writes storage items to the storage backend and keeps track of where the logs end
#[derive(Debug)]
pub(crate) struct StorageBackendAdapter<StorageBackend> {
    database_parameters: DatabaseParameters,
    storage_backend: StorageBackend,
    write_buffer_size: usize,
    /// Buffers of free write buffer entries
    free_write_buffers: Vec<OwnedPages>,
    /// Writes of occupied write buffer entries
    writes_in_flight: Vec<WriteInFlight>,
    log_ends: EnumMap<PageGroupKind, LogEnd>,
    /// Indices of temporary page groups of the log, from the one it starts in to the one it ends
    /// in
    temporary_page_groups: VecDeque<u32>,
    /// Page offset of the base block that temporary page group headers record, see
    /// [`Self::set_base()`]
    maybe_base_page_offset: Option<u32>,
    /// Link to the permanent storage item of the last commit, which temporary page group headers
    /// record
    last_committed_link: StorageItemLink,
    /// Indices of free page groups.
    ///
    /// Newly freed page groups are added to the back, the oldest freed page groups are pulled from
    /// the front. [`Self::open()`] restores this order from the temporary page group headers of
    /// free page groups.
    free_page_groups: VecDeque<u32>,
    /// Session value of storage items written after [`Self::open()`]
    session_value: SessionValue,
}

/// Logs replayed by [`replay_logs()`]
struct ReplayedLogs {
    permanent_log_end: LogEnd,
    /// Indices of page groups of the permanent log
    permanent_page_groups: Vec<u32>,
    temporary_log_end: LogEnd,
    /// Indices of page groups of the temporary log
    temporary_page_groups: Vec<u32>,
    /// Sequence number the temporary log starts at
    start_sequence_number: u64,
    /// Page offset of the base block, `None` without one
    maybe_base_page_offset: Option<u32>,
    /// Link to the permanent storage item of the last commit
    last_committed_link: StorageItemLink,
}

impl ReplayedLogs {
    /// Logs that start empty, the temporary log at `next_sequence_number`
    async fn empty<StorageBackend>(
        storage_backend: &StorageBackend,
        database_parameters: DatabaseParameters,
        next_sequence_number: u64,
    ) -> Result<Self, ClientDatabaseError>
    where
        StorageBackend: ClientDatabaseStorageBackend,
    {
        let (permanent_log_end, permanent_page_groups) = LogStream::<_, StorageItemPermanent>::new(
            storage_backend,
            database_parameters,
            PageGroupKind::Permanent.first_page_group_index(),
            0,
        )
        .await?
        .finish();
        let first_page_group_index = PageGroupKind::Temporary.first_page_group_index();

        Ok(Self {
            permanent_log_end,
            permanent_page_groups,
            temporary_log_end: LogEnd {
                next_sequence_number,
                last_link: StorageItemLink::NONE,
                page_group_index: first_page_group_index,
                inner_next_page_offset: 0,
            },
            temporary_page_groups: vec![first_page_group_index],
            start_sequence_number: next_sequence_number,
            maybe_base_page_offset: None,
            last_committed_link: StorageItemLink::NONE,
        })
    }
}

/// Replay permanent storage items of `permanent_log_stream` up to the one `committed_link` links
/// to, none for [`StorageItemLink::NONE`]. Returns whether the log reaches it.
async fn replay_permanent_log_up_to<StorageBackend, StorageItemHandler>(
    permanent_log_stream: &mut LogStream<'_, StorageBackend, StorageItemPermanent>,
    committed_link: StorageItemLink,
    storage_item_handler: &mut StorageItemHandler,
) -> Result<bool, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
{
    if committed_link == StorageItemLink::NONE {
        return Ok(true);
    }

    while let Some((arg, link)) = permanent_log_stream.next().await? {
        storage_item_handler(ReplayedStorageItem::Permanent(arg))?;
        if link == committed_link {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Replay both logs from the base block recorded in the temporary page group header of
/// `tried_page_group_index` (see the crate documentation), `None` unless the temporary log reaches
/// that page group.
///
/// `temporary_page_group_headers` are temporary page group headers of the database by page group
/// index. The storage item handler gets [`ReplayedStorageItem::Start`] before anything is replayed.
async fn replay_logs<StorageBackend, StorageItemHandler>(
    storage_backend: &StorageBackend,
    database_parameters: DatabaseParameters,
    temporary_page_group_headers: &BTreeMap<
        u32,
        StorageItemContainer<StorageItemTemporaryPageGroupHeader>,
    >,
    tried_page_group_index: u32,
    storage_item_handler: &mut StorageItemHandler,
) -> Result<Option<ReplayedLogs>, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
{
    let page_group_size = database_parameters.page_group_size;
    let Some(tried_page_group_header) = temporary_page_group_headers.get(&tried_page_group_index)
    else {
        return Ok(None);
    };
    let maybe_base_page_offset = tried_page_group_header.storage_item.base_page_offset();
    let start_page_group_index = maybe_base_page_offset.map_or(
        PageGroupKind::Temporary.first_page_group_index(),
        |base_page_offset| base_page_offset / page_group_size,
    );
    let Some(start_page_group_header) = temporary_page_group_headers.get(&start_page_group_index)
    else {
        debug!(
            tried_page_group_index,
            start_page_group_index,
            "Temporary log can't start in a page group without a temporary page group header"
        );
        return Ok(None);
    };
    // The start page group's temporary page group header must be older than the tried one,
    // otherwise the start page group was reused since
    if start_page_group_index != tried_page_group_index
        && start_page_group_header.sequence_number >= tried_page_group_header.sequence_number
    {
        debug!(
            tried_page_group_index,
            start_page_group_index, "Page group the temporary log would start in was reused"
        );
        return Ok(None);
    }

    storage_item_handler(ReplayedStorageItem::Start)?;
    let mut permanent_log_stream = LogStream::<_, StorageItemPermanent>::new(
        storage_backend,
        database_parameters,
        PageGroupKind::Permanent.first_page_group_index(),
        0,
    )
    .await?;
    let committed_link = start_page_group_header.storage_item.committed_link;
    if !replay_permanent_log_up_to(
        &mut permanent_log_stream,
        committed_link,
        storage_item_handler,
    )
    .await?
    {
        return Ok(None);
    }
    let mut last_committed_link = committed_link;

    let mut temporary_log_stream = LogStream::<_, StorageItemTemporary>::new(
        storage_backend,
        database_parameters,
        start_page_group_index,
        start_page_group_header.sequence_number,
    )
    .await?;
    let skipped_page_offsets = maybe_base_page_offset.map_or(0..0, |base_page_offset| {
        base_page_offset / page_group_size * page_group_size..base_page_offset
    });
    // Every commit takes the next storage item of the permanent log, which must be the one it
    // links to. Blocks in front of the base block are skipped.
    while let Some((arg, _link)) = temporary_log_stream.next().await? {
        let link = match arg.storage_item {
            StorageItemTemporary::Commit(StorageItemTemporaryCommit { link }) => link,
            StorageItemTemporary::Block(_) if skipped_page_offsets.contains(&arg.page_offset) => {
                continue;
            }
            _ => {
                storage_item_handler(ReplayedStorageItem::Temporary(arg))?;
                continue;
            }
        };

        if let Some((permanent_arg, permanent_link)) = permanent_log_stream.next().await?
            && permanent_link == link
        {
            storage_item_handler(ReplayedStorageItem::Permanent(permanent_arg))?;
            last_committed_link = link;
            continue;
        }

        // The commit doesn't link to the next permanent storage item, like when that one was lost
        // in a crash while its commit reached the disk
        permanent_log_stream.end_before_last_entry();
        temporary_log_stream.end_before_last_entry();
        break;
    }

    let (temporary_log_end, temporary_page_groups) = temporary_log_stream.finish();
    if !temporary_page_groups.contains(&tried_page_group_index) {
        debug!(
            tried_page_group_index,
            "Temporary log doesn't reach the temporary page group header"
        );
        return Ok(None);
    }
    let (permanent_log_end, permanent_page_groups) = permanent_log_stream.finish();

    Ok(Some(ReplayedLogs {
        permanent_log_end,
        permanent_page_groups,
        temporary_log_end,
        temporary_page_groups,
        start_sequence_number: start_page_group_header.sequence_number,
        maybe_base_page_offset,
        last_committed_link,
    }))
}

impl<StorageBackend> StorageBackendAdapter<StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Find where the logs start and call the storage item handler for every storage item in the
    /// order they were written in.
    ///
    /// Temporary page group headers are tried newest first with [`replay_logs()`], the first one
    /// the temporary log reaches is accepted. If none is, both logs start empty, and the temporary
    /// log continues the sequence numbers of all temporary page group headers, so that they are not
    /// tried again.
    ///
    /// Page groups on neither log are free.
    pub(crate) async fn open<StorageItemHandler>(
        write_buffer_size: usize,
        mut storage_item_handler: StorageItemHandler,
        storage_backend: StorageBackend,
    ) -> Result<Self, ClientDatabaseError>
    where
        StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
    {
        let database_parameters = read_database_parameters(&storage_backend).await?;
        let page_group_size = database_parameters.page_group_size;
        let num_page_groups = storage_backend.num_pages() / page_group_size;
        let mut temporary_page_group_headers = BTreeMap::new();
        let mut buffer = OwnedPages::EMPTY;
        for page_group_index in 0..num_page_groups {
            if let Some(container) = read_storage_item_at::<_, StorageItemTemporary>(
                &storage_backend,
                &mut buffer,
                page_group_index * page_group_size,
            )
            .await?
                && let StorageItemTemporary::PageGroupHeader(page_group_header) =
                    container.storage_item
                && page_group_header.page_group_header.database_parameters() == database_parameters
                && page_group_header.page_group_header.page_group_kind == PageGroupKind::Temporary
            {
                temporary_page_group_headers.insert(
                    page_group_index,
                    StorageItemContainer {
                        sequence_number: container.sequence_number,
                        storage_item: page_group_header,
                    },
                );
            }
        }
        let mut newest_first = temporary_page_group_headers
            .iter()
            .map(|(&page_group_index, page_group_header)| {
                (page_group_header.sequence_number, page_group_index)
            })
            .collect::<Vec<_>>();
        newest_first.sort_unstable_by_key(|&sequence_number_and_index| {
            cmp::Reverse(sequence_number_and_index)
        });

        let mut maybe_replayed_logs = None;
        for (_sequence_number, page_group_index) in newest_first {
            if let Some(replayed_logs) = replay_logs(
                &storage_backend,
                database_parameters,
                &temporary_page_group_headers,
                page_group_index,
                &mut storage_item_handler,
            )
            .await?
            {
                maybe_replayed_logs = Some(replayed_logs);
                break;
            }
        }
        let replayed_logs = if let Some(replayed_logs) = maybe_replayed_logs {
            replayed_logs
        } else {
            if !temporary_page_group_headers.is_empty() {
                warn!(
                    "Temporary log can't start at any temporary page group header, the database \
                    starts empty"
                );
            }
            storage_item_handler(ReplayedStorageItem::Start)?;
            let next_sequence_number = temporary_page_group_headers
                .values()
                .map(|page_group_header| page_group_header.sequence_number + 1)
                .max()
                .unwrap_or(0);

            ReplayedLogs::empty(&storage_backend, database_parameters, next_sequence_number).await?
        };

        let ReplayedLogs {
            permanent_log_end,
            permanent_page_groups: mut used_page_groups,
            temporary_log_end,
            temporary_page_groups,
            start_sequence_number,
            maybe_base_page_offset,
            last_committed_link,
        } = replayed_logs;
        used_page_groups.extend_from_slice(&temporary_page_groups);
        used_page_groups.sort_unstable();
        let mut free_page_groups = (0..num_page_groups)
            .filter(|page_group_index| used_page_groups.binary_search(page_group_index).is_err())
            .collect::<Vec<_>>();
        // `None` is in front of any sequence number, so page groups without a temporary page group
        // header go first. Temporary page group headers at or above the sequence number the
        // temporary log starts at are left over from a log cut off by a crash, so their page groups
        // go first too.
        free_page_groups.sort_unstable_by_key(|page_group_index| {
            let maybe_sequence_number = temporary_page_group_headers
                .get(page_group_index)
                .map(|page_group_header| page_group_header.sequence_number)
                .filter(|&sequence_number| sequence_number < start_sequence_number);

            (maybe_sequence_number, *page_group_index)
        });

        let session_value = SessionValue::random()
            .map_err(|error| ClientDatabaseError::FailedToGenerateSessionValue { error })?;

        Ok(Self {
            database_parameters,
            storage_backend,
            write_buffer_size,
            free_write_buffers: vec![OwnedPages::EMPTY; write_buffer_size],
            writes_in_flight: Vec::with_capacity(write_buffer_size),
            log_ends: enum_map! {
                PageGroupKind::Permanent => permanent_log_end,
                PageGroupKind::Temporary => temporary_log_end,
            },
            temporary_page_groups: VecDeque::from(temporary_page_groups),
            maybe_base_page_offset,
            last_committed_link,
            free_page_groups: VecDeque::from(free_page_groups),
            session_value,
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

            buffer = pages.try_into_owned().unwrap_or_default();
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
            None::<&StorageItemContainer<StorageItemPermanent>>,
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

    /// Read the storage item at `write_location` of `storage_backend`
    pub(crate) async fn read_storage_item<SI>(
        storage_backend: &StorageBackend,
        write_location: WriteLocation,
    ) -> io::Result<SI>
    where
        SI: UniqueStorageItem,
    {
        let WriteLocation {
            page_offset,
            num_pages,
        } = write_location;

        let (result, pages) = storage_backend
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

    /// Write `storage_item` at the end of the log of its page group kind, followed by its commit if
    /// it is permanent, and return its location once its writes are submitted
    pub(crate) async fn write_storage_item<SI>(
        &mut self,
        storage_item: SI,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
    {
        debug_assert!(
            storage_item.as_page_group_header().is_none()
                && storage_item.as_next_page_group().is_none()
                && !storage_item.is_commit(),
            "Page group headers, next page group entries and commits are written by the adapter \
            itself"
        );

        let write_location = self.write_entry(storage_item).await?;
        if SI::PAGE_GROUP_KIND == PageGroupKind::Permanent {
            let link = self.log_ends[PageGroupKind::Permanent].last_link;
            self.write_entry(StorageItemTemporary::Commit(StorageItemTemporaryCommit {
                link,
            }))
            .await?;
            // Updated only after the commit is written: a temporary page group header written in
            // front of it must record the previous commit
            self.last_committed_link = link;
        }

        Ok(write_location)
    }

    /// Number of pages in a page group
    pub(crate) fn page_group_size(&self) -> u32 {
        self.database_parameters.page_group_size
    }

    /// Page offset of the base block, `None` without one
    pub(crate) fn base_page_offset(&self) -> Option<u32> {
        self.maybe_base_page_offset
    }

    /// Make the block at `page_offset` the base block. It takes effect when the next temporary page
    /// group header is written, which records it. Writing that temporary page group header frees
    /// temporary page groups in front of the page group of the base block.
    ///
    /// The base block must not be in front of the current one, and nothing in front of its page
    /// group may be needed anymore.
    pub(crate) fn set_base(&mut self, page_offset: u32) {
        self.maybe_base_page_offset = Some(page_offset);
    }

    /// Whether the write of the storage item at `write_location` was submitted and didn't finish
    /// yet
    pub(crate) fn is_write_in_flight(&self, write_location: WriteLocation) -> bool {
        self.writes_in_flight
            .iter()
            .any(|write_in_flight| write_in_flight.location == write_location)
    }

    /// Free write buffer entries whose writes finished.
    ///
    /// Returns `Poll::Ready` once at least one of them was freed and `Poll::Pending` while none of
    /// the writes in flight finished.
    pub(crate) fn poll_finished_writes(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let num_free_write_buffers = self.free_write_buffers.len();
        let mut index = 0;
        while let Some(write_in_flight) = self.writes_in_flight.get_mut(index) {
            match write_in_flight.receiver.poll_unpin(cx) {
                Poll::Ready(Ok((Ok(()), buffer))) => {
                    self.writes_in_flight.swap_remove(index);
                    // The buffer is reused unless the storage backend still references it, in
                    // which case the next write allocates a new one
                    self.free_write_buffers
                        .push(buffer.try_into_owned().unwrap_or(OwnedPages::EMPTY));
                }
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
                    index += 1;
                }
            }
        }

        if self.free_write_buffers.len() > num_free_write_buffers {
            Poll::Ready(Ok(()))
        } else {
            Poll::Pending
        }
    }

    /// Wait for all writes in flight to finish
    pub(crate) async fn finish_writes(&mut self) -> io::Result<()> {
        future::poll_fn(|cx| {
            while !self.writes_in_flight.is_empty() {
                ready!(self.poll_finished_writes(cx))?;
            }

            Poll::Ready(Ok(()))
        })
        .await
    }

    /// Write `storage_item` at the end of the log of its page group kind.
    ///
    /// If it doesn't fit into the rest of the active page group, a next page group entry is written
    /// first, and the storage item goes into the next page group with its header in front.
    async fn write_entry<SI>(&mut self, storage_item: SI) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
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
            self.write_log_entry(next_page_group, next_page_group_layout)
                .await?;
        }

        self.write_log_entry(storage_item, layout).await
    }

    /// Write `storage_item` with `layout` at the end of the log of its page group kind, with a page
    /// group header in front of it if the active page group is empty, and return its location
    async fn write_log_entry<SI>(
        &mut self,
        storage_item: SI,
        layout: StorageItemLayout,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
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

            Some(
                StorageItemPageGroupHeader::new(self.database_parameters, page_group_kind)
                    .map_err(io::Error::other)?,
            )
        } else {
            None
        };
        let page_group_header_sequence_number = log_end.next_sequence_number;
        let container = StorageItemContainer {
            sequence_number: log_end.next_sequence_number
                + u64::from(maybe_page_group_header.is_some()),
            storage_item,
        };
        let num_pages = layout.num_pages;

        // A write to the next page group that finishes after it is reused would overwrite what is
        // written there
        if let Some(next_page_group) = container.storage_item.as_next_page_group() {
            let page_group_index = next_page_group.page_group_index;
            future::poll_fn(|cx| {
                while self.writes_in_flight.iter().any(|write_in_flight| {
                    write_in_flight.location.page_offset / page_group_size == page_group_index
                }) {
                    ready!(self.poll_finished_writes(cx))?;
                }

                Poll::Ready(Ok::<_, io::Error>(()))
            })
            .await?;
        }

        // Without write buffer entries, a buffer is allocated on demand below
        let maybe_buffer = if self.write_buffer_size == 0 {
            None
        } else {
            // Wait for a free write buffer entry and take its buffer
            let buffer = future::poll_fn(|cx| {
                loop {
                    if let Some(buffer) = self.free_write_buffers.pop() {
                        return Poll::Ready(Ok::<_, io::Error>(buffer));
                    }
                    ready!(self.poll_finished_writes(cx))?;
                }
            })
            .await?;

            Some(buffer)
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
            if page_group_kind == PageGroupKind::Temporary {
                self.temporary_page_groups.push_back(page_group_index);
            }
        } else {
            // Add a page that corresponds to the page group header
            log_end.inner_next_page_offset +=
                num_pages + u32::from(maybe_page_group_header.is_some());
        }

        let is_buffered = maybe_buffer.is_some();
        let mut buffer = maybe_buffer.unwrap_or(OwnedPages::EMPTY);
        let result = match page_group_kind {
            PageGroupKind::Permanent => Self::write_pages_to_buffer(
                &container,
                layout,
                maybe_page_group_header
                    .map(|page_group_header| StorageItemContainer {
                        sequence_number: page_group_header_sequence_number,
                        storage_item: StorageItemPermanent::PageGroupHeader(page_group_header),
                    })
                    .as_ref(),
                previous_link,
                self.session_value,
                &mut buffer,
                write_page_offset,
            ),
            // Only temporary page group headers record the base block and the last commit
            PageGroupKind::Temporary => Self::write_pages_to_buffer(
                &container,
                layout,
                maybe_page_group_header
                    .map(|page_group_header| StorageItemContainer {
                        sequence_number: page_group_header_sequence_number,
                        storage_item: StorageItemTemporary::PageGroupHeader(
                            StorageItemTemporaryPageGroupHeader::new(
                                page_group_header,
                                self.last_committed_link,
                                self.maybe_base_page_offset,
                            ),
                        ),
                    })
                    .as_ref(),
                previous_link,
                self.session_value,
                &mut buffer,
                write_page_offset,
            ),
        };
        let (page_offset, link) = match result {
            Ok(result) => result,
            Err(error) => {
                if is_buffered {
                    self.free_write_buffers.push(buffer);
                }
                return Err(error);
            }
        };
        self.log_ends[page_group_kind].last_link = link;
        if page_group_kind == PageGroupKind::Temporary && maybe_page_group_header.is_some() {
            self.free_page_groups_in_front_of_base();
        }
        let location = WriteLocation {
            page_offset,
            num_pages,
        };

        // Without write buffer entries, wait for the write to finish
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

        let receiver = self
            .storage_backend
            .write(buffer.into_shared(), write_page_offset);
        self.writes_in_flight
            .push(WriteInFlight { location, receiver });

        Ok(location)
    }

    /// Move temporary page groups in front of the page group of the base block to the back of free
    /// page groups
    fn free_page_groups_in_front_of_base(&mut self) {
        let Some(base_page_offset) = self.maybe_base_page_offset else {
            return;
        };
        let base_page_group_index = base_page_offset / self.database_parameters.page_group_size;
        let Some(num_page_groups_to_free) = self
            .temporary_page_groups
            .iter()
            .position(|&page_group_index| page_group_index == base_page_group_index)
        else {
            error!(
                base_page_offset,
                "Base block is not in a temporary page group of the log, this is an implementation \
                bug"
            );
            return;
        };

        self.free_page_groups
            .extend(self.temporary_page_groups.drain(..num_page_groups_to_free));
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
    fn write_pages_to_buffer<SI, PageGroupHeader>(
        container: &StorageItemContainer<SI>,
        layout: StorageItemLayout,
        maybe_page_group_header: Option<&StorageItemContainer<PageGroupHeader>>,
        previous_link: StorageItemLink,
        session_value: SessionValue,
        buffer: &mut OwnedPages,
        preliminary_page_offset: u32,
    ) -> io::Result<(u32, StorageItemLink)>
    where
        SI: StorageItem,
        PageGroupHeader: StorageItem,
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
