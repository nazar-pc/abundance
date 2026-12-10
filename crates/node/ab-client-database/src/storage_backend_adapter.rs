pub(crate) mod log_replay;
pub(crate) mod log_stream;
#[cfg(test)]
mod tests;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{
    DatabaseId, DatabaseParameters, LogStarts, StorageItemPageGroupHeader,
};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::{PageGroupKind, UniqueStorageItem};
use crate::storage_backend::{
    ClientDatabaseStorageBackend, OwnedPages, SharedPages, StorageBackendError,
};
use crate::storage_backend_adapter::log_replay::{
    ReplayedLogs, ReplayedStorageItem, is_log_start, replay_newest_logs,
};
use crate::storage_backend_adapter::log_stream::{LogEnd, read_pages};
use crate::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemLayout,
    StorageItemLink,
};
use crate::{
    ClientDatabaseError, ClientDatabaseFormatError, ClientDatabaseFormatOptions, PageGroupSizeError,
};
use ab_core_primitives::shard::{ShardIndex, ShardKind};
use enum_map::{EnumMap, enum_map};
use futures::FutureExt;
use futures::channel::oneshot;
use rand::TryRng;
use rand::rngs::SysRng;
use std::collections::{BTreeMap, VecDeque};
use std::task::{Context, Poll, ready};
use std::{cmp, future, io, mem};
use tracing::error;

/// Current database version
const DATABASE_VERSION: u8 = 0;
/// Each page group at minimum has a header and a next page group entry
pub(crate) const NUM_PAGE_GROUP_OVERHEAD_PAGES: u32 = 2;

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

    Some(storage_item.decode().ok()?.storage_item)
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
    if page_group_header.shard_index != ShardIndex::BEACON_CHAIN {
        return Err(ClientDatabaseError::NonBeaconChainFirstPageGroup {
            shard_index: page_group_header.shard_index,
        });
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

/// Replay the closed logs of `shard_index` in page groups `page_group_indices`, like
/// [`StorageBackendAdapter::open()`] does for the beacon chain.
///
/// Nothing may write these page groups during replay. Replay only enters them. The storage item
/// handler gets every storage item in the order it was written. Returns `None` if no temporary page
/// group header of the shard is accepted. The logs then start empty.
pub(crate) async fn replay_closed_logs<StorageBackend, StorageItemHandler>(
    storage_backend: &StorageBackend,
    database_parameters: DatabaseParameters,
    shard_index: ShardIndex,
    page_group_indices: &[u32],
    mut storage_item_handler: StorageItemHandler,
) -> Result<Option<Logs>, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
{
    let page_group_size = database_parameters.page_group_size;
    let mut page_group_headers = BTreeMap::new();
    let mut buffer = OwnedPages::EMPTY;
    for &page_group_index in page_group_indices {
        let container_fut = read_storage_item_at::<_, StorageItemPageGroupHeader>(
            storage_backend,
            &mut buffer,
            page_group_index * page_group_size,
        );
        let Some(container) = container_fut.await? else {
            continue;
        };
        if container.storage_item.database_parameters() == database_parameters
            && container.storage_item.shard_index == shard_index
        {
            page_group_headers.insert(page_group_index, container);
        }
    }

    let maybe_replayed_logs = replay_newest_logs(
        storage_backend,
        database_parameters,
        shard_index,
        &page_group_headers,
        &mut storage_item_handler,
    )
    .await?;

    Ok(maybe_replayed_logs
        .map(|replayed_logs| Logs::new(shard_index, replayed_logs, &page_group_headers)))
}

/// Page groups on the closed logs of the shard whose page group headers are `page_group_headers`.
/// Returns `None` without a temporary page group header, since nothing can be replayed.
///
/// The order is the one of [`Logs::page_group_indices()`].
///
/// Stale page groups are left out, since they are plain free (see the crate documentation). If a
/// log can't start where the newest temporary page group header records, no page group of its kind
/// is stale.
///
/// Temporary page group headers in front of where the newest one records that the temporary log
/// starts are not followed. Replay tries them only after all newer ones fail, which takes a lost
/// write in front of the page group of the base block. That page group trails the newest one by
/// several page groups, so writes would have to be in flight across all of them.
fn closed_logs_page_groups(
    page_group_headers: &BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
) -> Option<Vec<u32>> {
    let temporary_page_group_headers = page_group_headers
        .iter()
        .filter(|(_page_group_index, container)| {
            container.storage_item.page_group_kind == PageGroupKind::Temporary
        })
        .collect::<Vec<_>>();
    let &(&newest_page_group_index, _newest_page_group_header) = temporary_page_group_headers
        .iter()
        .max_by_key(|(_page_group_index, container)| container.storage_item.global_header_index)?;

    // Global header index of the page group where the temporary page group header of
    // `tried_page_group_index` records that the log of `page_group_kind` starts, `None` if it
    // can't start there
    let log_start_global_header_index = |tried_page_group_index, page_group_kind| {
        let tried_page_group_header = page_group_headers
            .get(&tried_page_group_index)
            .expect("Only called with page group indices of page group headers; qed")
            .storage_item;
        let page_group_index = match page_group_kind {
            PageGroupKind::Permanent => tried_page_group_header.permanent_log_start,
            PageGroupKind::Temporary => tried_page_group_header.temporary_log_start,
        };

        is_log_start(
            page_group_headers,
            tried_page_group_index,
            page_group_index,
            page_group_kind,
        )
        .then(|| {
            page_group_headers
                .get(&page_group_index)
                .expect("`is_log_start()` found its page group header; qed")
                .storage_item
                .global_header_index
        })
    };

    let newest_log_start_global_header_indices = enum_map! {
        page_group_kind => log_start_global_header_index(newest_page_group_index, page_group_kind),
    };
    let newest_temporary_log_start_global_header_index =
        newest_log_start_global_header_indices[PageGroupKind::Temporary].unwrap_or(0);

    // Temporary page group headers that the newest one keeps, including itself
    let kept_temporary_page_group_indices = temporary_page_group_headers
        .into_iter()
        .filter(|(_page_group_index, container)| {
            container.storage_item.global_header_index
                >= newest_temporary_log_start_global_header_index
        })
        .map(|(&page_group_index, _container)| page_group_index)
        .collect::<Vec<_>>();

    // The lowest log start of each kind among them. Nothing of a kind is stale if its log can't
    // start where the newest one records.
    let log_start_global_header_indices = enum_map! {
        page_group_kind => {
            if newest_log_start_global_header_indices[page_group_kind].is_none() {
                0
            } else {
                kept_temporary_page_group_indices
                    .iter()
                    .filter_map(|&page_group_index| {
                        log_start_global_header_index(page_group_index, page_group_kind)
                    })
                    .min()
                    .expect("The newest temporary page group header is kept; qed")
            }
        }
    };

    let mut page_groups = page_group_headers
        .iter()
        .filter(|(_page_group_index, container)| {
            container.storage_item.global_header_index
                >= log_start_global_header_indices[container.storage_item.page_group_kind]
        })
        .map(|(&page_group_index, container)| {
            (
                container.storage_item.page_group_kind == PageGroupKind::Permanent,
                cmp::Reverse(container.storage_item.global_header_index),
                page_group_index,
            )
        })
        .collect::<Vec<_>>();
    page_groups.sort_unstable();

    Some(
        page_groups
            .into_iter()
            .map(|(_is_permanent, _global_header_index, page_group_index)| page_group_index)
            .collect(),
    )
}

/// Temporary page group of the log
#[derive(Debug, Copy, Clone)]
struct TemporaryPageGroup {
    index: u32,
    /// The number of pages of orphaned blocks written into it, see
    /// [`Logs::add_orphaned_pages()`]
    num_orphaned_pages: u32,
}

/// Both logs of a shard: where each log ends and which page groups it is on. Also the base block
/// and the orphaned blocks that temporary page group headers record.
#[derive(Debug)]
pub(crate) struct Logs {
    shard_index: ShardIndex,
    log_ends: EnumMap<PageGroupKind, LogEnd>,
    /// Permanent page groups of the log, from the one it starts in to the one it ends in
    permanent_page_groups: Vec<u32>,
    /// Temporary page groups of the log, from the one it starts in to the one it ends in
    temporary_page_groups: VecDeque<TemporaryPageGroup>,
    /// The number of pages of orphaned blocks in temporary page groups freed since the last
    /// [`Self::take_num_freed_orphaned_pages()`]
    num_freed_orphaned_pages: u64,
    /// Page offset of the base block that temporary page group headers record, see
    /// [`Self::set_base()`]
    maybe_base_page_offset: Option<u32>,
}

impl Logs {
    /// Logs of `shard_index` from `replayed_logs`. `page_group_headers` are the headers of their
    /// page groups by page group index.
    fn new(
        shard_index: ShardIndex,
        replayed_logs: ReplayedLogs,
        page_group_headers: &BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
    ) -> Self {
        let ReplayedLogs {
            permanent_log_end,
            permanent_page_groups,
            temporary_log_end,
            temporary_page_groups,
            maybe_base_page_offset,
        } = replayed_logs;
        // Each temporary page group header records the orphaned blocks of the page group in front
        // of it, the caller adds the ones of the page group the log ends in
        let num_orphaned_pages = temporary_page_groups
            .iter()
            .skip(1)
            .map(|page_group_index| {
                page_group_headers
                    .get(page_group_index)
                    .expect(
                        "Page groups of the temporary log start with temporary page group headers, \
                        which were all read; qed",
                    )
                    .storage_item
                    .previous_page_group_orphaned_pages
            })
            .chain([0]);
        let temporary_page_groups = temporary_page_groups
            .iter()
            .zip(num_orphaned_pages)
            .map(|(&index, num_orphaned_pages)| TemporaryPageGroup {
                index,
                num_orphaned_pages,
            })
            .collect();

        Self {
            shard_index,
            log_ends: enum_map! {
                PageGroupKind::Permanent => permanent_log_end,
                PageGroupKind::Temporary => temporary_log_end,
            },
            permanent_page_groups,
            temporary_page_groups,
            num_freed_orphaned_pages: 0,
            maybe_base_page_offset,
        }
    }

    /// The number of page groups of both logs
    pub(crate) fn num_page_groups(&self) -> usize {
        self.permanent_page_groups.len() + self.temporary_page_groups.len()
    }

    /// Indices of page groups of both logs, in the order they go to the back of the free page
    /// groups once the logs are closed.
    ///
    /// Temporary page groups go first, then permanent page groups, newest first within each kind.
    /// So a page group is reused before the page groups that its temporary page group header
    /// records as log starts. The logs can then still start at each remaining temporary page group
    /// header.
    pub(crate) fn page_group_indices(&self) -> impl Iterator<Item = u32> {
        self.temporary_page_groups
            .iter()
            .rev()
            .map(|temporary_page_group| temporary_page_group.index)
            .chain(self.permanent_page_groups.iter().rev().copied())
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

    /// Add `num_orphaned_pages` pages of orphaned blocks to the temporary page group the log ends
    /// in, which the temporary page group header of the next page group records
    pub(crate) fn add_orphaned_pages(&mut self, num_orphaned_pages: u32) {
        let temporary_page_group = self
            .temporary_page_groups
            .back_mut()
            .expect("The temporary log always has a page group; qed");
        // Saturating keeps the count above the budget, the safe direction
        temporary_page_group.num_orphaned_pages = temporary_page_group
            .num_orphaned_pages
            .saturating_add(num_orphaned_pages);
    }

    /// The number of pages of orphaned blocks in temporary page groups of the log
    pub(crate) fn num_orphaned_pages(&self) -> u64 {
        self.temporary_page_groups
            .iter()
            .map(|temporary_page_group| u64::from(temporary_page_group.num_orphaned_pages))
            .sum()
    }

    /// The number of pages of orphaned blocks in temporary page groups freed since the last call
    pub(crate) fn take_num_freed_orphaned_pages(&mut self) -> u64 {
        mem::take(&mut self.num_freed_orphaned_pages)
    }

    /// Index of the temporary page group the log ends in
    pub(crate) fn last_temporary_page_group_index(&self) -> u32 {
        self.log_ends[PageGroupKind::Temporary].page_group_index
    }
}

/// Free page group and when it can be reused
#[derive(Debug, Copy, Clone)]
struct FreePageGroup {
    /// Next submission index when the page group was freed. The page group is reused once no write
    /// with a lower submission index is in flight.
    freed_at_submission_index: u64,
    index: u32,
    /// Shard whose closed logs the page group is on, `None` for a plain free page group.
    ///
    /// The logs stay where they are until the page group is reused.
    closed_shard: Option<ShardIndex>,
}

/// Write that was submitted to the storage backend and didn't finish yet
#[derive(Debug)]
struct WriteInFlight {
    /// Location of the storage item
    location: WriteLocation,
    /// Index of the write in the order writes were submitted in
    submission_index: u64,
    receiver: oneshot::Receiver<(Result<(), StorageBackendError>, SharedPages)>,
}

/// Writes storage items of [`Logs`] to the storage backend and keeps track of free page groups
#[derive(Debug)]
pub(crate) struct StorageBackendAdapter<StorageBackend> {
    database_parameters: DatabaseParameters,
    storage_backend: StorageBackend,
    write_buffer_size: usize,
    /// Buffers of free write buffer entries
    free_write_buffers: Vec<OwnedPages>,
    /// Writes of occupied write buffer entries
    writes_in_flight: Vec<WriteInFlight>,
    /// Free page groups in the order they are reused.
    ///
    /// Page groups that [`Self::open()`] finds free have submission index 0, and their order is
    /// restored from their temporary page group headers.
    free_page_groups: VecDeque<FreePageGroup>,
    /// Submission index of the next write, see [`WriteInFlight::submission_index`]
    next_submission_index: u64,
    /// Global header index of the next page group header, see
    /// [`StorageItemPageGroupHeader::global_header_index`]
    next_global_header_index: u64,
    /// Session value of storage items written after [`Self::open()`]
    session_value: SessionValue,
}

impl<StorageBackend> StorageBackendAdapter<StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Replay the logs of the beacon chain in `storage_backend`. `database_parameters` come from
    /// [`read_database_parameters()`]. The storage item handler gets every storage item in the
    /// order it was written.
    ///
    /// The logs start at the newest temporary page group header they can start at, see
    /// [`replay_newest_logs()`]. If there is none, both logs start empty. The permanent log then
    /// starts after the first page group header, and the temporary log in the free page group that
    /// is reused first.
    ///
    /// Page groups on neither log are free. Plain free page groups go first, then the closed logs
    /// of other shards (see [`closed_logs_page_groups()`]). Shards go there in the order of the
    /// highest global header index of their page group headers, so the one written most recently
    /// is reused last.
    ///
    /// Returns the adapter and the logs of the beacon chain.
    pub(crate) async fn open<StorageItemHandler>(
        database_parameters: DatabaseParameters,
        write_buffer_size: usize,
        mut storage_item_handler: StorageItemHandler,
        storage_backend: StorageBackend,
    ) -> Result<(Self, Logs), ClientDatabaseError>
    where
        StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
    {
        let shard_index = ShardIndex::BEACON_CHAIN;
        let page_group_size = database_parameters.page_group_size;
        let num_page_groups = storage_backend.num_pages() / page_group_size;

        let mut page_group_headers_by_shard = BTreeMap::<_, BTreeMap<_, _>>::new();
        let mut next_global_header_index = 0;
        let mut buffer = OwnedPages::EMPTY;
        for page_group_index in 0..num_page_groups {
            let container_fut = read_storage_item_at::<_, StorageItemPageGroupHeader>(
                &storage_backend,
                &mut buffer,
                page_group_index * page_group_size,
            );
            let Some(container) = container_fut.await? else {
                continue;
            };
            if container.storage_item.database_parameters() != database_parameters {
                continue;
            }

            // The next global header index follows the highest one of any shard. A header with
            // `u64::MAX` leaves none, and `Self::page_group_header()` then refuses to create
            // another header.
            next_global_header_index = cmp::max(
                next_global_header_index,
                container.storage_item.global_header_index.saturating_add(1),
            );

            let page_group_shard_index = container.storage_item.shard_index;
            if page_group_shard_index
                .shard_kind()
                .and_then(ShardKind::to_real)
                .is_none()
            {
                error!(
                    page_group_index,
                    shard_index = %page_group_shard_index,
                    "Page group header of an invalid or phantom shard, the page group is free"
                );
                continue;
            }

            page_group_headers_by_shard
                .entry(page_group_shard_index)
                .or_default()
                .insert(page_group_index, container);
        }
        let page_group_headers = page_group_headers_by_shard
            .remove(&shard_index)
            .unwrap_or_default();

        let maybe_replayed_logs = replay_newest_logs(
            &storage_backend,
            database_parameters,
            shard_index,
            &page_group_headers,
            &mut storage_item_handler,
        )
        .await?;

        // An empty permanent log starts in the first page group, which holds the page group header
        // that defines the database. Every temporary page group header is older than where an empty
        // temporary log starts.
        let (mut used_page_groups, temporary_log_start_global_header_index) =
            if let Some(replayed_logs) = &maybe_replayed_logs {
                let used_page_groups = [
                    replayed_logs.permanent_page_groups.as_slice(),
                    &replayed_logs.temporary_page_groups,
                ]
                .concat();
                let temporary_log_start = replayed_logs.temporary_page_groups[0];
                let temporary_log_start_global_header_index = page_group_headers
                    .get(&temporary_log_start)
                    .expect("The temporary log starts with a page group header read above; qed")
                    .storage_item
                    .global_header_index;

                (used_page_groups, temporary_log_start_global_header_index)
            } else {
                (vec![0], next_global_header_index)
            };

        // Closed logs of other shards, the shard written least recently first
        let mut closed_logs = page_group_headers_by_shard
            .iter()
            .filter_map(|(&closed_shard_index, page_group_headers)| {
                let page_group_indices = closed_logs_page_groups(page_group_headers)?;
                let newest_global_header_index = page_group_headers
                    .values()
                    .map(|container| container.storage_item.global_header_index)
                    .max();

                Some((
                    newest_global_header_index,
                    closed_shard_index,
                    page_group_indices,
                ))
            })
            .collect::<Vec<_>>();
        closed_logs.sort_unstable();

        used_page_groups.extend(closed_logs.iter().flat_map(
            |(_newest_global_header_index, _closed_shard_index, page_group_indices)| {
                page_group_indices
            },
        ));
        used_page_groups.sort_unstable();
        let mut plain_free_page_groups = (0..num_page_groups)
            .filter(|page_group_index| used_page_groups.binary_search(page_group_index).is_err())
            .collect::<Vec<_>>();

        // `None` sorts first, so page groups without a temporary page group header go first. A
        // temporary page group header with a global header index at or above the one where the
        // temporary log starts is left over from a log cut off by a crash. Its page group goes
        // first too.
        plain_free_page_groups.sort_unstable_by_key(|page_group_index| {
            let maybe_global_header_index = page_group_headers
                .get(page_group_index)
                .map(|container| container.storage_item)
                .filter(|page_group_header| {
                    page_group_header.page_group_kind == PageGroupKind::Temporary
                        && page_group_header.global_header_index
                            < temporary_log_start_global_header_index
                })
                .map(|page_group_header| page_group_header.global_header_index);

            (maybe_global_header_index, *page_group_index)
        });
        let mut free_page_groups = plain_free_page_groups
            .into_iter()
            .map(|page_group_index| FreePageGroup {
                freed_at_submission_index: 0,
                index: page_group_index,
                closed_shard: None,
            })
            .chain(closed_logs.into_iter().flat_map(
                |(_newest_global_header_index, closed_shard_index, page_group_indices)| {
                    page_group_indices
                        .into_iter()
                        .map(move |page_group_index| FreePageGroup {
                            freed_at_submission_index: 0,
                            index: page_group_index,
                            closed_shard: Some(closed_shard_index),
                        })
                },
            ))
            .collect::<VecDeque<_>>();

        let replayed_logs = if let Some(replayed_logs) = maybe_replayed_logs {
            replayed_logs
        } else {
            let Some(FreePageGroup {
                freed_at_submission_index: _,
                index: temporary_page_group_index,
                closed_shard: _,
            }) = free_page_groups.pop_front()
            else {
                return Err(ClientDatabaseError::StorageBackendTooSmall {
                    num_pages: storage_backend.num_pages(),
                    min_num_pages: 2 * page_group_size,
                    num_permanent_page_groups: 1,
                    num_temporary_page_groups: 1,
                });
            };

            ReplayedLogs::empty(
                &storage_backend,
                database_parameters,
                &page_group_headers,
                temporary_page_group_index,
            )
            .await?
        };

        let session_value = SessionValue::random()
            .map_err(|error| ClientDatabaseError::FailedToGenerateSessionValue { error })?;

        let storage_backend_adapter = Self {
            database_parameters,
            storage_backend,
            write_buffer_size,
            free_write_buffers: vec![OwnedPages::EMPTY; write_buffer_size],
            writes_in_flight: Vec::with_capacity(write_buffer_size),
            free_page_groups,
            next_submission_index: 0,
            next_global_header_index,
            session_value,
        };
        let logs = Logs::new(shard_index, replayed_logs, &page_group_headers);

        Ok((storage_backend_adapter, logs))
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
            storage_item: StorageItemPageGroupHeader::new(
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
                ShardIndex::BEACON_CHAIN,
                0,
                LogStarts {
                    permanent: 0,
                    temporary: 0,
                },
                None,
                0,
            )?,
        };
        // Page group header always takes a single page, just like when it is written in front of
        // another storage item
        let layout = StorageItemLayout::new(&container.storage_item).map_err(io::Error::other)?;
        container.write_pages_to_buffer(
            layout,
            None::<&StorageItemContainer<StorageItemPageGroupHeader>>,
            StorageItemLink::NONE,
            StorageItemLink::NONE,
            SessionValue::random().map_err(|error| {
                ClientDatabaseFormatError::FailedToGenerateSessionValue { error }
            })?,
            &mut buffer,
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

    /// Write `storage_item` at the end of the permanent log of `logs` and return its location once
    /// its writes are submitted.
    ///
    /// It is committed by the next temporary storage item, see
    /// [`Self::write_temporary_storage_item()`].
    pub(crate) async fn write_permanent_storage_item(
        &mut self,
        logs: &mut Logs,
        storage_item: StorageItemPermanent,
    ) -> io::Result<WriteLocation> {
        self.write_entry(logs, storage_item).await
    }

    /// The number of pages the next permanent storage item of `logs` can take without a switch to
    /// another page group. When the active permanent page group has no room left, it is the number
    /// of pages a storage item can take in an empty page group.
    pub(crate) fn num_permanent_pages_left(&self, logs: &Logs) -> u32 {
        let page_group_size = self.database_parameters.page_group_size;
        let inner_next_page_offset = logs.log_ends[PageGroupKind::Permanent].inner_next_page_offset;
        // The last page is left for a next page group entry
        let num_pages_left = page_group_size - 1 - inner_next_page_offset;
        // An empty page group still needs a page for its page group header
        if inner_next_page_offset == 0 || num_pages_left == 0 {
            page_group_size - NUM_PAGE_GROUP_OVERHEAD_PAGES
        } else {
            num_pages_left
        }
    }

    /// Write `storage_item` at the end of the temporary log of `logs` and return its location once
    /// its writes are submitted.
    ///
    /// Its link to the last permanent storage item commits that storage item and the permanent
    /// storage items in front of it.
    pub(crate) async fn write_temporary_storage_item(
        &mut self,
        logs: &mut Logs,
        storage_item: StorageItemTemporary,
    ) -> io::Result<WriteLocation> {
        self.write_entry(logs, storage_item).await
    }

    /// Shards with closed logs in free page groups, the one closed or written most recently first
    pub(crate) fn closed_shards(&self) -> Vec<ShardIndex> {
        let mut closed_shards = Vec::new();
        for free_page_group in self.free_page_groups.iter().rev() {
            if let Some(closed_shard) = free_page_group.closed_shard
                && !closed_shards.contains(&closed_shard)
            {
                closed_shards.push(closed_shard);
            }
        }

        closed_shards
    }

    /// The number of page groups of the storage backend
    pub(crate) fn num_page_groups(&self) -> u32 {
        self.storage_backend.num_pages() / self.database_parameters.page_group_size
    }

    /// The number of free page groups on the closed logs of `shard_index`
    pub(crate) fn num_closed_page_groups(&self, shard_index: ShardIndex) -> u32 {
        let num_closed_page_groups = self
            .free_page_groups
            .iter()
            .filter(|free_page_group| free_page_group.closed_shard == Some(shard_index))
            .count();

        u32::try_from(num_closed_page_groups)
            .expect("Page groups are distinct and their indices fit into `u32`; qed")
    }

    /// Take the page groups on the closed logs of `shard_index` out of the free page groups and
    /// return them in the order they were in.
    ///
    /// Waits for the writes submitted before these page groups were freed. Nothing else writes them
    /// after that.
    pub(crate) async fn take_closed_page_groups(
        &mut self,
        shard_index: ShardIndex,
    ) -> io::Result<Vec<u32>> {
        let maybe_freed_at_submission_index = self
            .free_page_groups
            .iter()
            .filter(|free_page_group| free_page_group.closed_shard == Some(shard_index))
            .map(|free_page_group| free_page_group.freed_at_submission_index)
            .max();
        if let Some(freed_at_submission_index) = maybe_freed_at_submission_index {
            self.wait_for_writes_before(freed_at_submission_index)
                .await?;
        }

        let mut page_group_indices = Vec::new();
        // Removing entries keeps the order of the rest
        self.free_page_groups.retain(|free_page_group| {
            if free_page_group.closed_shard == Some(shard_index) {
                page_group_indices.push(free_page_group.index);
                false
            } else {
                true
            }
        });

        Ok(page_group_indices)
    }

    /// Make `page_group_indices` plain free page groups that are reused first.
    ///
    /// No write to them may be in flight, and nothing may write to them anymore.
    pub(crate) fn free_first(&mut self, page_group_indices: &[u32]) {
        for &index in page_group_indices.iter().rev() {
            self.free_page_groups.push_front(FreePageGroup {
                freed_at_submission_index: 0,
                index,
                closed_shard: None,
            });
        }
    }

    /// Move `page_group_indices` of the closed logs of `shard_index` to the back of the free page
    /// groups. They are reused once the writes submitted so far finish.
    pub(crate) fn free_closed_logs<PageGroupIndices>(
        &mut self,
        shard_index: ShardIndex,
        page_group_indices: PageGroupIndices,
    ) where
        PageGroupIndices: IntoIterator<Item = u32>,
    {
        let freed_at_submission_index = self.next_submission_index;
        self.free_page_groups
            .extend(page_group_indices.into_iter().map(|index| FreePageGroup {
                freed_at_submission_index,
                index,
                closed_shard: Some(shard_index),
            }));
    }

    /// Start empty logs of `shard_index` in two free page groups.
    ///
    /// The permanent log starts in the first one, the temporary log in the second one. The
    /// permanent page group header is written right away. Replay then finds it where temporary page
    /// group headers say the permanent log starts.
    pub(crate) async fn start_logs(&mut self, shard_index: ShardIndex) -> io::Result<Logs> {
        let permanent_page_group_index = self.pop_free_page_group().await?;
        let temporary_page_group_index = self.pop_free_page_group().await?;

        let mut logs = Logs {
            shard_index,
            log_ends: enum_map! {
                PageGroupKind::Permanent => LogEnd {
                    next_sequence_number: 0,
                    last_link: StorageItemLink::NONE,
                    page_group_index: permanent_page_group_index,
                    inner_next_page_offset: 0,
                },
                PageGroupKind::Temporary => LogEnd {
                    next_sequence_number: 0,
                    last_link: StorageItemLink::NONE,
                    page_group_index: temporary_page_group_index,
                    inner_next_page_offset: 0,
                },
            },
            permanent_page_groups: vec![permanent_page_group_index],
            temporary_page_groups: VecDeque::from([TemporaryPageGroup {
                index: temporary_page_group_index,
                num_orphaned_pages: 0,
            }]),
            num_freed_orphaned_pages: 0,
            maybe_base_page_offset: None,
        };

        let container = self.page_group_header(&logs, PageGroupKind::Permanent)?;
        let layout = StorageItemLayout::new(&container.storage_item).map_err(io::Error::other)?;
        let page_offset = permanent_page_group_index * self.database_parameters.page_group_size;
        let session_value = self.session_value;
        let link = self
            .write_pages(
                page_offset,
                WriteLocation {
                    page_offset,
                    num_pages: layout.num_pages,
                },
                |buffer| {
                    container.write_pages_to_buffer(
                        layout,
                        None::<&StorageItemContainer<StorageItemPageGroupHeader>>,
                        StorageItemLink::NONE,
                        StorageItemLink::NONE,
                        session_value,
                        buffer,
                    )
                },
            )
            .await?;

        self.next_global_header_index += 1;
        logs.log_ends[PageGroupKind::Permanent] = LogEnd {
            next_sequence_number: 1,
            last_link: link,
            page_group_index: permanent_page_group_index,
            inner_next_page_offset: layout.num_pages,
        };

        Ok(logs)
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

    /// Write `storage_item` at the end of the log of its page group kind of `logs`.
    ///
    /// If it doesn't fit into the rest of the active page group, a next page group entry that names
    /// the first free page group is written first, and the storage item goes into that page group
    /// with its header in front.
    async fn write_entry<SI>(
        &mut self,
        logs: &mut Logs,
        storage_item: SI,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
    {
        let page_group_kind = SI::PAGE_GROUP_KIND;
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
        if logs.log_ends[page_group_kind].inner_next_page_offset + num_pages >= page_group_size {
            let page_group_index = self.pop_free_page_group().await?;
            let next_page_group = StorageItemNextPageGroup { page_group_index };
            let next_page_group_layout =
                StorageItemLayout::new(&next_page_group).map_err(io::Error::other)?;
            self.write_log_entry(
                logs,
                page_group_kind,
                next_page_group,
                next_page_group_layout,
            )
            .await?;

            let log_end = &mut logs.log_ends[page_group_kind];
            log_end.page_group_index = page_group_index;
            log_end.inner_next_page_offset = 0;
            match page_group_kind {
                PageGroupKind::Permanent => {
                    logs.permanent_page_groups.push(page_group_index);
                }
                PageGroupKind::Temporary => {
                    logs.temporary_page_groups.push_back(TemporaryPageGroup {
                        index: page_group_index,
                        num_orphaned_pages: 0,
                    });
                }
            }
        }

        self.write_log_entry(logs, page_group_kind, storage_item, layout)
            .await
    }

    /// Take the first free page group once it can be reused.
    ///
    /// Later free page groups have no lower `freed_at_submission_index`. So if it can't be reused
    /// yet, neither can they.
    async fn pop_free_page_group(&mut self) -> io::Result<u32> {
        // Popping a page group of closed logs takes it away from its shard
        let Some(&FreePageGroup {
            freed_at_submission_index,
            index,
            closed_shard: _,
        }) = self.free_page_groups.front()
        else {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "No free pages available to write a new storage item",
            ));
        };
        self.wait_for_writes_before(freed_at_submission_index)
            .await?;
        // Nothing else changes free page groups while waiting
        self.free_page_groups.pop_front();

        Ok(index)
    }

    /// Wait until no write with a submission index lower than `submission_index` is in flight
    async fn wait_for_writes_before(&mut self, submission_index: u64) -> io::Result<()> {
        future::poll_fn(|cx| {
            while self.is_write_before_in_flight(submission_index) {
                ready!(self.poll_finished_writes(cx))?;
            }

            Poll::Ready(Ok(()))
        })
        .await
    }

    /// Write `storage_item` with `layout` at the end of the `page_group_kind` log of `logs` and
    /// return its location. A page group header goes in front of it if the active page group is
    /// empty.
    ///
    /// In the temporary log, the page group header and the storage item both have the link to the
    /// last permanent storage item as their committed link.
    async fn write_log_entry<SI>(
        &mut self,
        logs: &mut Logs,
        page_group_kind: PageGroupKind,
        storage_item: SI,
        layout: StorageItemLayout,
    ) -> io::Result<WriteLocation>
    where
        SI: StorageItem,
    {
        let log_end = logs.log_ends[page_group_kind];
        let committed_link = if page_group_kind == PageGroupKind::Temporary {
            logs.log_ends[PageGroupKind::Permanent].last_link
        } else {
            StorageItemLink::NONE
        };
        let maybe_page_group_header = if log_end.inner_next_page_offset == 0 {
            Some(self.page_group_header(logs, page_group_kind)?)
        } else {
            None
        };

        let num_header_pages = u32::from(maybe_page_group_header.is_some());
        let container = StorageItemContainer {
            sequence_number: log_end.next_sequence_number + u64::from(num_header_pages),
            storage_item,
        };
        let write_page_offset = log_end.page_group_index * self.database_parameters.page_group_size
            + log_end.inner_next_page_offset;
        let location = WriteLocation {
            page_offset: write_page_offset + num_header_pages,
            num_pages: layout.num_pages,
        };

        let session_value = self.session_value;
        let link = self
            .write_pages(write_page_offset, location, |buffer| {
                container.write_pages_to_buffer(
                    layout,
                    maybe_page_group_header.as_ref(),
                    log_end.last_link,
                    committed_link,
                    session_value,
                    buffer,
                )
            })
            .await?;

        let log_end = &mut logs.log_ends[page_group_kind];
        log_end.next_sequence_number = container.sequence_number + 1;
        log_end.last_link = link;
        log_end.inner_next_page_offset += num_header_pages + layout.num_pages;
        if maybe_page_group_header.is_some() {
            self.next_global_header_index += 1;
            if page_group_kind == PageGroupKind::Temporary {
                self.free_page_groups_in_front_of_base(logs);
            }
        }

        Ok(location)
    }

    /// Page group header for the empty page group that the `page_group_kind` log of `logs` ends in.
    /// It gets the next global header index. Fails if no global header index is left.
    fn page_group_header(
        &self,
        logs: &Logs,
        page_group_kind: PageGroupKind,
    ) -> io::Result<StorageItemContainer<StorageItemPageGroupHeader>> {
        if self.next_global_header_index == u64::MAX {
            return Err(io::Error::other(
                "No global header index is left for another page group header",
            ));
        }

        let permanent_log_start = *logs
            .permanent_page_groups
            .first()
            .expect("The permanent log always has a page group; qed");
        // Only temporary page group headers record where the temporary log starts, the base block
        // and orphaned blocks. The header goes into the page group the log ends in. So the previous
        // page group is the second to last one.
        let (temporary_log_start, maybe_base_page_offset, previous_page_group_orphaned_pages) =
            if page_group_kind == PageGroupKind::Temporary {
                (
                    logs.maybe_base_page_offset.map_or_else(
                        || {
                            logs.temporary_page_groups
                                .front()
                                .expect("The temporary log always has a page group; qed")
                                .index
                        },
                        |base_page_offset| {
                            base_page_offset / self.database_parameters.page_group_size
                        },
                    ),
                    logs.maybe_base_page_offset,
                    logs.temporary_page_groups
                        .iter()
                        .rev()
                        .nth(1)
                        .map_or(0, |temporary_page_group| {
                            temporary_page_group.num_orphaned_pages
                        }),
                )
            } else {
                (0, None, 0)
            };

        Ok(StorageItemContainer {
            sequence_number: logs.log_ends[page_group_kind].next_sequence_number,
            storage_item: StorageItemPageGroupHeader::new(
                self.database_parameters,
                page_group_kind,
                logs.shard_index,
                self.next_global_header_index,
                LogStarts {
                    permanent: permanent_log_start,
                    temporary: temporary_log_start,
                },
                maybe_base_page_offset,
                previous_page_group_orphaned_pages,
            )
            .map_err(io::Error::other)?,
        })
    }

    /// Write the pages that `write_to_buffer` puts into a buffer at `page_offset`.
    ///
    /// `write_to_buffer` returns the link of the storage item in the pages, which is returned once
    /// the write is submitted. `location` is where that storage item is, see
    /// [`Self::is_write_in_flight()`].
    ///
    /// Without write buffer entries, the write finishes before this returns.
    async fn write_pages<WriteToBuffer>(
        &mut self,
        page_offset: u32,
        location: WriteLocation,
        write_to_buffer: WriteToBuffer,
    ) -> io::Result<StorageItemLink>
    where
        WriteToBuffer: FnOnce(&mut OwnedPages) -> io::Result<StorageItemLink>,
    {
        // Without write buffer entries, a buffer is allocated on demand
        if self.write_buffer_size == 0 {
            let mut buffer = OwnedPages::EMPTY;
            let link = write_to_buffer(&mut buffer)?;
            self.next_submission_index += 1;
            let (result, _buffer) = self
                .storage_backend
                .write(buffer.into_shared(), page_offset)
                .await
                .map_err(|_cancelled| {
                    io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Storage backend write was aborted",
                    )
                })?;
            result?;

            return Ok(link);
        }

        // Wait for a free write buffer entry and take its buffer
        let mut buffer = future::poll_fn(|cx| {
            loop {
                if let Some(buffer) = self.free_write_buffers.pop() {
                    return Poll::Ready(Ok::<_, io::Error>(buffer));
                }
                ready!(self.poll_finished_writes(cx))?;
            }
        })
        .await?;
        let link = match write_to_buffer(&mut buffer) {
            Ok(link) => link,
            Err(error) => {
                self.free_write_buffers.push(buffer);
                return Err(error);
            }
        };

        let submission_index = self.next_submission_index;
        self.next_submission_index += 1;
        let receiver = self
            .storage_backend
            .write(buffer.into_shared(), page_offset);
        self.writes_in_flight.push(WriteInFlight {
            location,
            submission_index,
            receiver,
        });

        Ok(link)
    }

    /// Move the temporary page groups of `logs` in front of the page group of the base block to the
    /// back of the free page groups. They are reused once the writes submitted so far finish.
    ///
    /// Every write to them was submitted before the temporary page group header that frees them, so
    /// no write to a page group is in flight once it is reused.
    fn free_page_groups_in_front_of_base(&mut self, logs: &mut Logs) {
        let Some(base_page_offset) = logs.maybe_base_page_offset else {
            return;
        };
        let base_page_group_index = base_page_offset / self.database_parameters.page_group_size;
        let Some(num_page_groups_to_free) = logs
            .temporary_page_groups
            .iter()
            .position(|temporary_page_group| temporary_page_group.index == base_page_group_index)
        else {
            error!(
                base_page_offset,
                "Base block is not in a temporary page group of the log, this is an implementation \
                bug"
            );
            return;
        };

        let freed_at_submission_index = self.next_submission_index;
        for temporary_page_group in logs.temporary_page_groups.drain(..num_page_groups_to_free) {
            self.free_page_groups.push_back(FreePageGroup {
                freed_at_submission_index,
                index: temporary_page_group.index,
                closed_shard: None,
            });
            // Saturates far beyond any budget
            logs.num_freed_orphaned_pages = logs
                .num_freed_orphaned_pages
                .saturating_add(u64::from(temporary_page_group.num_orphaned_pages));
        }
    }

    /// Whether a write with a submission index lower than `submission_index` is in flight
    fn is_write_before_in_flight(&self, submission_index: u64) -> bool {
        self.writes_in_flight
            .iter()
            .any(|write_in_flight| write_in_flight.submission_index < submission_index)
    }
}
