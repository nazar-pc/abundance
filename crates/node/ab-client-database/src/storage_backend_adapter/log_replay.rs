//! Replay of both logs from where they start, in the order their storage items were written

use crate::ClientDatabaseError;
use crate::page_group::PageGroupKind;
use crate::page_group::page_group_header::{DatabaseParameters, StorageItemPageGroupHeader};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::log_stream::{LogEnd, LogStream, StorageItemHandlerArg};
use crate::storage_item::{StorageItemContainer, StorageItemLink};
use ab_core_primitives::shard::ShardIndex;
use std::cmp;
use std::collections::BTreeMap;
use tracing::{debug, error};

/// Permanent or temporary storage item replayed by [`replay_logs()`]
#[derive(Debug)]
pub(crate) enum ReplayedStorageItem {
    /// Replay starts over, everything replayed before is discarded
    Start,
    Permanent(StorageItemHandlerArg<StorageItemPermanent>),
    Temporary(StorageItemHandlerArg<StorageItemTemporary>),
}

/// Logs replayed by [`replay_logs()`]
pub(super) struct ReplayedLogs {
    pub(super) permanent_log_end: LogEnd,
    /// Indices of page groups of the permanent log
    pub(super) permanent_page_groups: Vec<u32>,
    pub(super) temporary_log_end: LogEnd,
    /// Indices of page groups of the temporary log, from the one it starts in
    pub(super) temporary_page_groups: Vec<u32>,
    /// Page offset of the base block, `None` without one
    pub(super) maybe_base_page_offset: Option<u32>,
}

impl ReplayedLogs {
    /// Logs of the beacon chain that start empty.
    ///
    /// The permanent log starts after the page group header of the first page group, which defines
    /// the database. The temporary log starts in `temporary_page_group_index`. `page_group_headers`
    /// are page group headers of the beacon chain by page group index.
    pub(super) async fn empty<StorageBackend>(
        storage_backend: &StorageBackend,
        database_parameters: DatabaseParameters,
        page_group_headers: &BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
        temporary_page_group_index: u32,
    ) -> Result<Self, ClientDatabaseError>
    where
        StorageBackend: ClientDatabaseStorageBackend,
    {
        let (permanent_log_end, permanent_page_groups) = LogStream::<_, StorageItemPermanent>::new(
            storage_backend,
            database_parameters,
            ShardIndex::BEACON_CHAIN,
            page_group_headers,
            0,
        )
        .await?
        .expect("`read_database_parameters()` checked the first page group header; qed")
        .finish();

        Ok(Self {
            permanent_log_end,
            permanent_page_groups,
            temporary_log_end: LogEnd {
                next_sequence_number: 0,
                last_link: StorageItemLink::NONE,
                page_group_index: temporary_page_group_index,
                inner_next_page_offset: 0,
            },
            temporary_page_groups: vec![temporary_page_group_index],
            maybe_base_page_offset: None,
        })
    }
}

/// Skip permanent storage items of `permanent_log_stream` up to the one `committed_link` links to,
/// none if the log is already there.
///
/// Returns whether the log reaches that storage item.
async fn skip_permanent_log_up_to<StorageBackend>(
    permanent_log_stream: &mut LogStream<'_, StorageBackend, StorageItemPermanent>,
    committed_link: StorageItemLink,
) -> Result<bool, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    while permanent_log_stream.log_end().last_link != committed_link {
        if permanent_log_stream.next().await?.is_none() {
            return Ok(false);
        }
    }

    Ok(true)
}

/// Whether the log of `page_group_kind` can still start in page group `page_group_index`.
///
/// The temporary page group header of `tried_page_group_index` records where the log starts. Page
/// group `page_group_index` must still hold a page group header of `page_group_kind` with a lower
/// global header index than the tried one. Otherwise it was reused after the tried header was
/// written. The temporary log can also start in the tried page group itself.
pub(super) fn is_log_start(
    page_group_headers: &BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
    tried_page_group_index: u32,
    page_group_index: u32,
    page_group_kind: PageGroupKind,
) -> bool {
    let Some(tried_page_group_header) = page_group_headers.get(&tried_page_group_index) else {
        return false;
    };

    page_group_headers
        .get(&page_group_index)
        .is_some_and(|container| {
            container.storage_item.page_group_kind == page_group_kind
                && (page_group_index == tried_page_group_index
                    || container.storage_item.global_header_index
                        < tried_page_group_header.storage_item.global_header_index)
        })
}

/// Replay both logs of `shard_index` from the page groups that the temporary page group header of
/// `tried_page_group_index` records (see the crate documentation).
///
/// Returns `None` if the logs can't start there, or if the temporary log doesn't reach the tried
/// page group. `page_group_headers` are page group headers of the shard by page group index. Replay
/// only enters these page groups. The storage item handler gets [`ReplayedStorageItem::Start`]
/// before anything is replayed.
pub(super) async fn replay_logs<StorageBackend, StorageItemHandler>(
    storage_backend: &StorageBackend,
    database_parameters: DatabaseParameters,
    shard_index: ShardIndex,
    page_group_headers: &BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
    tried_page_group_index: u32,
    storage_item_handler: &mut StorageItemHandler,
) -> Result<Option<ReplayedLogs>, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
{
    let page_group_size = database_parameters.page_group_size;

    let Some(tried_page_group_header) = page_group_headers
        .get(&tried_page_group_index)
        .map(|container| container.storage_item)
    else {
        return Ok(None);
    };
    let maybe_base_page_offset = tried_page_group_header.base_page_offset();
    let temporary_log_start = tried_page_group_header.temporary_log_start;
    let permanent_log_start = tried_page_group_header.permanent_log_start;

    if let Some(base_page_offset) = maybe_base_page_offset
        && base_page_offset / page_group_size != temporary_log_start
    {
        debug!(
            tried_page_group_index,
            base_page_offset,
            temporary_log_start,
            "Base block is not in the page group the temporary log starts in"
        );
        return Ok(None);
    }

    let is_temporary_log_start = is_log_start(
        page_group_headers,
        tried_page_group_index,
        temporary_log_start,
        PageGroupKind::Temporary,
    );
    let is_permanent_log_start = is_log_start(
        page_group_headers,
        tried_page_group_index,
        permanent_log_start,
        PageGroupKind::Permanent,
    );
    if !(is_temporary_log_start && is_permanent_log_start) {
        debug!(
            tried_page_group_index,
            temporary_log_start,
            permanent_log_start,
            "Page group the temporary or the permanent log would start in was reused"
        );
        return Ok(None);
    }

    let permanent_log_stream_fut = LogStream::<_, StorageItemPermanent>::new(
        storage_backend,
        database_parameters,
        shard_index,
        page_group_headers,
        permanent_log_start,
    );
    let Some(mut permanent_log_stream) = permanent_log_stream_fut.await? else {
        return Ok(None);
    };

    // Reads ahead of `permanent_log_stream`, so permanent storage items are replayed only once the
    // permanent log reaches the one a temporary storage item links to. This reads the permanent log
    // twice and holds one more page group buffer.
    let permanent_log_probe_fut = LogStream::<_, StorageItemPermanent>::new(
        storage_backend,
        database_parameters,
        shard_index,
        page_group_headers,
        permanent_log_start,
    );
    let Some(mut permanent_log_probe) = permanent_log_probe_fut.await? else {
        return Ok(None);
    };

    let temporary_log_stream_fut = LogStream::<_, StorageItemTemporary>::new(
        storage_backend,
        database_parameters,
        shard_index,
        page_group_headers,
        temporary_log_start,
    );
    let Some(mut temporary_log_stream) = temporary_log_stream_fut.await? else {
        return Ok(None);
    };

    storage_item_handler(ReplayedStorageItem::Start)?;

    let skipped_page_offsets = maybe_base_page_offset.map_or(0..0, |base_page_offset| {
        base_page_offset / page_group_size * page_group_size..base_page_offset
    });
    // Every temporary storage item is replayed after the permanent storage items it commits. Blocks
    // in front of the base block are skipped.
    loop {
        let temporary_log_end = temporary_log_stream.log_end();
        let Some((arg, committed_link)) = temporary_log_stream.next().await? else {
            break;
        };

        if !skip_permanent_log_up_to(&mut permanent_log_probe, committed_link).await? {
            // The permanent log doesn't reach the permanent storage item the temporary storage item
            // links to, like when that one was lost in a crash while the temporary storage item
            // reached the disk. `permanent_log_stream` hasn't read past the last committed one.
            temporary_log_stream.end_at(temporary_log_end);
            break;
        }
        while permanent_log_stream.log_end().last_link != committed_link {
            let (permanent_arg, _committed_link) = permanent_log_stream.next().await?.expect(
                "Reads the same storage items as the probe, which reached the linked one; qed",
            );
            storage_item_handler(ReplayedStorageItem::Permanent(permanent_arg))?;
        }

        if matches!(arg.storage_item, StorageItemTemporary::Block(_))
            && skipped_page_offsets.contains(&arg.page_offset)
        {
            continue;
        }
        storage_item_handler(ReplayedStorageItem::Temporary(arg))?;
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
        maybe_base_page_offset,
    }))
}

/// Replay both logs of `shard_index` from the newest temporary page group header of
/// `page_group_headers` they can start at.
///
/// Temporary page group headers are tried with [`replay_logs()`], newest first by global header
/// index. The first one the temporary log reaches is accepted. If none is, the storage item handler
/// gets [`ReplayedStorageItem::Start`] and `None` is returned. The logs then start empty. An error
/// is logged if there were temporary page group headers.
pub(super) async fn replay_newest_logs<StorageBackend, StorageItemHandler>(
    storage_backend: &StorageBackend,
    database_parameters: DatabaseParameters,
    shard_index: ShardIndex,
    page_group_headers: &BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
    storage_item_handler: &mut StorageItemHandler,
) -> Result<Option<ReplayedLogs>, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    StorageItemHandler: FnMut(ReplayedStorageItem) -> Result<(), ClientDatabaseError>,
{
    let mut newest_first = page_group_headers
        .iter()
        .filter(|(_page_group_index, page_group_header)| {
            page_group_header.storage_item.page_group_kind == PageGroupKind::Temporary
        })
        .map(|(&page_group_index, page_group_header)| {
            (
                page_group_header.storage_item.global_header_index,
                page_group_index,
            )
        })
        .collect::<Vec<_>>();
    newest_first.sort_unstable_by_key(|&(global_header_index, page_group_index)| {
        cmp::Reverse((global_header_index, page_group_index))
    });

    for &(_global_header_index, page_group_index) in &newest_first {
        if let Some(replayed_logs) = replay_logs(
            storage_backend,
            database_parameters,
            shard_index,
            page_group_headers,
            page_group_index,
            storage_item_handler,
        )
        .await?
        {
            return Ok(Some(replayed_logs));
        }
    }

    if !newest_first.is_empty() {
        error!(
            %shard_index,
            "Temporary log can't start at any temporary page group header, the logs start empty"
        );
    }
    storage_item_handler(ReplayedStorageItem::Start)?;

    Ok(None)
}
