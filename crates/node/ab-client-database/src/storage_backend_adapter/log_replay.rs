//! Replay of both logs from where they start, in the order their storage items were written

use crate::ClientDatabaseError;
use crate::page_group::PageGroupKind;
use crate::page_group::page_group_header::DatabaseParameters;
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::page_group_header::StorageItemTemporaryPageGroupHeader;
use crate::page_group::temporary::{StorageItemTemporary, StorageItemTemporaryEntry};
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::log_stream::{LogEnd, LogStream, StorageItemHandlerArg};
use crate::storage_item::{StorageItemContainer, StorageItemLink};
use std::collections::BTreeMap;
use tracing::debug;

/// Permanent or temporary storage item replayed by [`StorageBackendAdapter::open()`]
///
/// [`StorageBackendAdapter::open()`]: super::StorageBackendAdapter::open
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
    /// Indices of page groups of the temporary log
    pub(super) temporary_page_groups: Vec<u32>,
    /// Sequence number the temporary log starts at
    pub(super) start_sequence_number: u64,
    /// Page offset of the base block, `None` without one
    pub(super) maybe_base_page_offset: Option<u32>,
}

impl ReplayedLogs {
    /// Logs that start empty, the temporary log at `next_sequence_number`
    pub(super) async fn empty<StorageBackend>(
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

/// Replay both logs from the base block recorded in the temporary page group header of
/// `tried_page_group_index` (see the crate documentation), `None` unless the temporary log reaches
/// that page group.
///
/// `temporary_page_group_headers` are temporary page group headers of the database by page group
/// index. The storage item handler gets [`ReplayedStorageItem::Start`] before anything is replayed.
pub(super) async fn replay_logs<StorageBackend, StorageItemHandler>(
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
    // Reads ahead of `permanent_log_stream`, so permanent storage items are replayed only once the
    // permanent log reaches the one a temporary storage item links to. This reads the permanent log
    // twice and holds one more page group buffer.
    let mut permanent_log_probe = LogStream::<_, StorageItemPermanent>::new(
        storage_backend,
        database_parameters,
        PageGroupKind::Permanent.first_page_group_index(),
        0,
    )
    .await?;
    let mut temporary_log_stream = LogStream::<_, StorageItemTemporaryEntry>::new(
        storage_backend,
        database_parameters,
        start_page_group_index,
        start_page_group_header.sequence_number,
    )
    .await?;
    let skipped_page_offsets = maybe_base_page_offset.map_or(0..0, |base_page_offset| {
        base_page_offset / page_group_size * page_group_size..base_page_offset
    });
    // Every temporary storage item is replayed after the permanent storage items it commits. Blocks
    // in front of the base block are skipped.
    loop {
        let temporary_log_end = temporary_log_stream.log_end();
        let Some((arg, _link)) = temporary_log_stream.next().await? else {
            break;
        };
        let StorageItemHandlerArg {
            storage_item:
                StorageItemTemporaryEntry {
                    committed_link,
                    storage_item,
                },
            page_offset,
            num_pages,
        } = arg;

        if !skip_permanent_log_up_to(&mut permanent_log_probe, committed_link).await? {
            // The permanent log doesn't reach the permanent storage item the temporary storage item
            // links to, like when that one was lost in a crash while the temporary storage item
            // reached the disk. `permanent_log_stream` hasn't read past the last committed one.
            temporary_log_stream.end_at(temporary_log_end);
            break;
        }
        while permanent_log_stream.log_end().last_link != committed_link {
            let (permanent_arg, _link) = permanent_log_stream.next().await?.expect(
                "Reads the same storage items as the probe, which reached the linked one; qed",
            );
            storage_item_handler(ReplayedStorageItem::Permanent(permanent_arg))?;
        }

        if matches!(storage_item, StorageItemTemporary::Block(_))
            && skipped_page_offsets.contains(&page_offset)
        {
            continue;
        }
        storage_item_handler(ReplayedStorageItem::Temporary(StorageItemHandlerArg {
            storage_item,
            page_offset,
            num_pages,
        }))?;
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
    }))
}
