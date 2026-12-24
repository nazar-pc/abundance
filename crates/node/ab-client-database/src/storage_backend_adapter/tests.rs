use crate::page_group::PageGroupKind;
use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{
    DatabaseId, DatabaseParameters, LogStarts, StorageItemPageGroupHeader,
};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages};
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::log_stream::LogStream;
use crate::storage_backend_adapter::{
    DATABASE_VERSION, StorageBackendAdapter, WriteLocation, read_database_parameters,
    read_storage_item_at, replay_closed_logs,
};
use crate::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemError,
    StorageItemLayout, StorageItemLink,
};
use crate::test_utils::{
    AdapterWithLogs, CHAIN_PARAMETERS, Fault, MIN_PAGE_GROUP_SIZE, MemoryStorageBackend,
    database_options, database_parameters, genesis_block_builder, open_database,
    open_database_with_closed_shards, open_database_with_options, segment_header,
    temporary_segment_headers,
};
use crate::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatOptions, ClientDatabaseOptions,
    PageGroupSizeError,
};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::segments::{HistorySize, SegmentHeader};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use futures::executor::block_on;
use std::collections::{BTreeMap, VecDeque};
use std::num::{NonZeroU8, NonZeroU32, NonZeroU64};
use std::ops::Range;
use std::pin::pin;
use std::task::{Context, Waker};
use std::{assert_matches, io};
use triomphe::Arc;

/// Pages of `storage_item` with `sequence_number` that links to the storage item `previous_link`
/// links to, with `committed_link`
fn storage_item_pages<SI>(
    sequence_number: u64,
    storage_item: SI,
    previous_link: StorageItemLink,
    committed_link: StorageItemLink,
) -> OwnedPages
where
    SI: StorageItem,
{
    let container = StorageItemContainer {
        sequence_number,
        storage_item,
    };
    let mut pages = OwnedPages::EMPTY;
    container
        .write_pages_to_buffer(
            StorageItemLayout::new(&container.storage_item).unwrap(),
            None::<&StorageItemContainer<SI>>,
            previous_link,
            committed_link,
            SessionValue::random().unwrap(),
            &mut pages,
        )
        .unwrap();

    pages
}

/// Write `storage_item` with `sequence_number` that links to the storage item `previous_link` links
/// to, with `committed_link`, at `page_offset`, bypassing the storage backend adapter, and return
/// the link to it
fn write_storage_item_at<SI>(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
    sequence_number: u64,
    storage_item: SI,
    previous_link: StorageItemLink,
    committed_link: StorageItemLink,
) -> StorageItemLink
where
    SI: StorageItem,
{
    let pages = storage_item_pages(sequence_number, storage_item, previous_link, committed_link)
        .into_shared();
    let link = EncodedStorageItem::read_from_pages(&pages).unwrap().link;
    block_on(storage_backend.write(pages, page_offset))
        .unwrap()
        .0
        .unwrap();

    link
}

/// Page group header at `page_offset` with the link to the storage item in front of it
fn read_page_group_header(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
) -> (
    StorageItemContainer<StorageItemPageGroupHeader>,
    StorageItemLink,
) {
    let (result, page) = block_on(storage_backend.read(OwnedPages::EMPTY, 1, page_offset)).unwrap();
    result.unwrap();
    let storage_item = EncodedStorageItem::read_from_pages(&page.into_shared()).unwrap();
    let previous_link = storage_item.previous_link;

    (storage_item.decode().unwrap(), previous_link)
}

/// Replace the page group header at `page_offset` with the one `modify` makes of it, keeping the
/// link to the storage item in front of it
fn modify_page_group_header<Modify>(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
    modify: Modify,
) where
    Modify: FnOnce(&mut StorageItemContainer<StorageItemPageGroupHeader>),
{
    let (mut container, previous_link) = read_page_group_header(storage_backend, page_offset);
    modify(&mut container);
    write_storage_item_at(
        storage_backend,
        page_offset,
        container.sequence_number,
        container.storage_item,
        previous_link,
        StorageItemLink::NONE,
    );
}

#[test]
fn open_rejects_page_group_size_larger_than_storage_backend() {
    // As if the page group header was corrupted or written for a different storage backend
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let num_pages = storage_backend.num_pages();
    modify_page_group_header(&storage_backend, 0, |container| {
        container.storage_item.page_group_size = num_pages + 1;
    });

    let result = open_database_with_options(database_options(&storage_backend));
    let Err(ClientDatabaseError::InvalidPageGroupSize {
        error:
            PageGroupSizeError::TooLarge {
                page_group_size,
                num_pages: error_num_pages,
            },
    }) = result
    else {
        panic!("Unexpected result: {:?}", result.err());
    };
    assert_eq!(
        (page_group_size, error_num_pages),
        (num_pages + 1, num_pages)
    );
}

#[test]
fn open_rejects_invalid_first_page_group_header() {
    let open_with_first_page_group_header = |modify: fn(&mut StorageItemPageGroupHeader)| {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
        modify_page_group_header(&storage_backend, 0, |container| {
            modify(&mut container.storage_item);
        });
        open_database_with_options(database_options(&storage_backend)).err()
    };

    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.database_version += 1;
        }),
        Some(ClientDatabaseError::UnsupportedDatabaseVersion { database_version })
            if database_version == DATABASE_VERSION + 1
    );
    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.page_group_size = 2;
        }),
        Some(ClientDatabaseError::InvalidPageGroupSize {
            error: PageGroupSizeError::TooSmall { page_group_size: 2 }
        })
    );
    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.page_group_kind = PageGroupKind::Temporary;
        }),
        Some(ClientDatabaseError::NonPermanentFirstPageGroup)
    );
    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.shard_index = ShardIndex::new(1).unwrap();
        }),
        Some(ClientDatabaseError::NonBeaconChainFirstPageGroup { shard_index })
            if shard_index == ShardIndex::new(1).unwrap()
    );
}

#[test]
fn open_rejects_unformatted_storage() {
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    block_on(storage_backend.write(OwnedPages::zeroed(OwnedPages::ALIGN).into_shared(), 0))
        .unwrap()
        .0
        .unwrap();

    assert_matches!(
        open_database_with_options(database_options(&storage_backend)),
        Err(ClientDatabaseError::Unformatted)
    );
}

#[test]
fn first_page_group_header_that_does_not_start_a_log_is_not_a_formatted_database() {
    // Formatting never writes such headers
    let modifications: [fn(&MemoryStorageBackend); _] = [
        // Sequence number 1
        |storage_backend| {
            modify_page_group_header(storage_backend, 0, |container| {
                container.sequence_number = 1;
            });
        },
        // Link to a storage item in front of it, which is the header itself
        |storage_backend| {
            let (container, previous_link) = read_page_group_header(storage_backend, 0);
            let link = write_storage_item_at(
                storage_backend,
                0,
                0,
                container.storage_item,
                previous_link,
                StorageItemLink::NONE,
            );
            write_storage_item_at(
                storage_backend,
                0,
                0,
                container.storage_item,
                link,
                StorageItemLink::NONE,
            );
        },
    ];
    for (index, modify) in modifications.into_iter().enumerate() {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
        modify(&storage_backend);

        assert_matches!(
            open_database_with_options(database_options(&storage_backend)),
            Err(ClientDatabaseError::Unformatted),
            "Modification {index}"
        );
        block_on(ClientDatabase::<OwnedBeaconChainBlock, _>::format(
            &storage_backend,
            ClientDatabaseFormatOptions {
                page_group_size,
                force: false,
            },
        ))
        .unwrap();
    }
}

#[test]
fn chain_parameters_that_do_not_link_to_the_first_page_group_header_are_not_accepted() {
    // The chain parameters at page 1 link either to the header in front of them or to nothing, and
    // the storage item after the header of the first temporary page group commits them
    for links_to_header in [true, false] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
        let (container, previous_link) = read_page_group_header(&storage_backend, 0);
        let header_link = write_storage_item_at(
            &storage_backend,
            0,
            0,
            container.storage_item,
            previous_link,
            StorageItemLink::NONE,
        );
        let chain_parameters_link = write_storage_item_at(
            &storage_backend,
            1,
            1,
            StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS),
            if links_to_header {
                header_link
            } else {
                StorageItemLink::NONE
            },
            StorageItemLink::NONE,
        );
        let mut temporary_header = container.storage_item;
        temporary_header.page_group_kind = PageGroupKind::Temporary;
        temporary_header.global_header_index = 1;
        temporary_header.temporary_log_start = 1;
        let temporary_header_link = write_storage_item_at(
            &storage_backend,
            page_group_size.get(),
            0,
            temporary_header,
            StorageItemLink::NONE,
            StorageItemLink::NONE,
        );
        write_storage_item_at(
            &storage_backend,
            page_group_size.get() + 1,
            1,
            StorageItemTemporary::Segments(StorageItemTemporarySegments::default()),
            temporary_header_link,
            chain_parameters_link,
        );

        let expected_page_offsets: &[u32] = if links_to_header { &[1] } else { &[] };
        assert_eq!(
            permanent_page_offsets(&storage_backend),
            expected_page_offsets,
            "Links to header: {links_to_header}"
        );
    }
}

#[test]
fn open_rejects_page_group_size_exceeding_buffer_capacity() {
    // Storage backend is large enough, but the page group doesn't fit into a buffer for reading it
    let storage_backend = MemoryStorageBackend::new_unformatted(u32::MAX);
    write_storage_item_at(
        &storage_backend,
        0,
        0,
        StorageItemPageGroupHeader::new(
            DatabaseParameters {
                database_id: DatabaseId::new([1; _]),
                database_version: DATABASE_VERSION,
                page_group_size: u32::MAX,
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
        )
        .unwrap(),
        StorageItemLink::NONE,
        StorageItemLink::NONE,
    );

    let result = block_on(ClientDatabase::<OwnedBeaconChainBlock, _>::open(
        ClientDatabaseOptions {
            block_confirmation_depth: BlockNumber::from(5),
            shard_confirmation_depth: BlockNumber::ONE,
            retarget_interval: BlockNumber::ONE,
            entropy_injection_interval: BlockNumber::ONE,
            entropy_injection_lookback_depth: NonZeroU8::MIN,
            shard_rotation_interval: BlockNumber::ONE,
            shard_rotation_delay: BlockNumber::ONE,
            retained_segments: NonZeroU64::MIN,
            max_block_size: 0,
            upper_bound_history_size: HistorySize::ONE,
            upper_bound_global_history_size: HistorySize::ONE,
            orphaned_blocks_budget: 0,
            genesis_block_builder,
            storage_backend,
            ..
        },
    ));
    assert_matches!(
        result.err(),
        Some(ClientDatabaseError::InvalidPageGroupSize {
            error: PageGroupSizeError::ExceedsBufferCapacity {
                page_group_size: u32::MAX
            }
        })
    );
}

/// Open a storage backend adapter with `write_buffer_size` write buffer entries on
/// `storage_backend` and write [`CHAIN_PARAMETERS`] if it doesn't have chain parameters yet, like
/// [`ClientDatabase::open()`] does. Returns it together with the page offsets and segment headers
/// of temporary storage items in the order they were read in.
fn open_storage_backend_adapter_with_write_buffer_size(
    storage_backend: &MemoryStorageBackend,
    write_buffer_size: usize,
) -> (AdapterWithLogs, Vec<(u32, Vec<SegmentHeader>)>) {
    let mut has_chain_parameters = false;
    let mut storage_items = Vec::new();
    let (adapter, logs) = block_on(StorageBackendAdapter::open(
        database_parameters(storage_backend),
        write_buffer_size,
        |storage_item| {
            match storage_item {
                ReplayedStorageItem::Start => {
                    has_chain_parameters = false;
                    storage_items.clear();
                }
                ReplayedStorageItem::Permanent(arg) => {
                    assert_matches!(arg.storage_item, StorageItemPermanent::ChainParameters(_));
                    has_chain_parameters = true;
                }
                ReplayedStorageItem::Temporary(arg) => {
                    let StorageItemTemporary::Segments(storage_item) = arg.storage_item else {
                        panic!("Only segment headers are written");
                    };
                    storage_items.push((arg.page_offset, storage_item.segment_headers));
                }
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();
    let mut storage_backend_adapter = AdapterWithLogs { adapter, logs };
    if !has_chain_parameters {
        block_on(storage_backend_adapter.write_permanent_storage_item(
            StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS),
        ))
        .unwrap();
    }

    (storage_backend_adapter, storage_items)
}

/// [`open_storage_backend_adapter_with_write_buffer_size()`] without write buffer entries
fn open_storage_backend_adapter(
    storage_backend: &MemoryStorageBackend,
) -> (AdapterWithLogs, Vec<(u32, Vec<SegmentHeader>)>) {
    open_storage_backend_adapter_with_write_buffer_size(storage_backend, 0)
}

/// Page offsets of permanent storage items in the database on `storage_backend`, which are all
/// chain parameters in these tests
fn permanent_page_offsets(storage_backend: &MemoryStorageBackend) -> Vec<u32> {
    let mut page_offsets = Vec::new();
    block_on(StorageBackendAdapter::open(
        database_parameters(storage_backend),
        0,
        |storage_item| {
            match storage_item {
                ReplayedStorageItem::Start => page_offsets.clear(),
                ReplayedStorageItem::Permanent(arg) => {
                    page_offsets.push(arg.page_offset);
                }
                ReplayedStorageItem::Temporary(_arg) => {}
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();

    page_offsets
}

/// Write a storage item with `segment_headers` and return its write location
fn write_segment_headers(
    storage_backend_adapter: &mut AdapterWithLogs,
    segment_headers: Vec<SegmentHeader>,
) -> WriteLocation {
    block_on(
        storage_backend_adapter
            .write_temporary_storage_item(temporary_segment_headers(segment_headers)),
    )
    .unwrap()
}

/// Write a storage item of one page of `page_group_kind`: chain parameters or a segment header
fn write_one_page_storage_item(
    storage_backend_adapter: &mut AdapterWithLogs,
    page_group_kind: PageGroupKind,
) -> WriteLocation {
    match page_group_kind {
        PageGroupKind::Permanent => block_on(storage_backend_adapter.write_permanent_storage_item(
            StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS),
        ))
        .unwrap(),
        PageGroupKind::Temporary => {
            write_segment_headers(storage_backend_adapter, vec![segment_header(0)])
        }
    }
}

/// Write `storage_item` right after the last storage item of the log of `page_group_kind`,
/// bypassing `storage_backend_adapter`, whose active page group must have space for it. A temporary
/// storage item gets the link to the last permanent storage item. Returns its sequence number, page
/// offset and the link to it.
fn write_storage_item_after_log_end<SI>(
    storage_backend_adapter: &AdapterWithLogs,
    page_group_kind: PageGroupKind,
    storage_item: SI,
) -> (u64, u32, StorageItemLink)
where
    SI: StorageItem,
{
    let log_end = storage_backend_adapter.logs.log_ends[page_group_kind];
    let page_offset = log_end.page_group_index
        * storage_backend_adapter
            .adapter
            .database_parameters
            .page_group_size
        + log_end.inner_next_page_offset;
    let committed_link = if page_group_kind == PageGroupKind::Temporary {
        storage_backend_adapter.logs.log_ends[PageGroupKind::Permanent].last_link
    } else {
        StorageItemLink::NONE
    };
    let link = write_storage_item_at(
        &storage_backend_adapter.adapter.storage_backend,
        page_offset,
        log_end.next_sequence_number,
        storage_item,
        log_end.last_link,
        committed_link,
    );

    (log_end.next_sequence_number, page_offset, link)
}

/// [`write_storage_item_after_log_end()`] for a permanent storage item of one page, which
/// `storage_backend_adapter` then commits with an empty temporary storage item
fn write_committed_permanent_storage_item_after_log_end<SI>(
    storage_backend_adapter: &mut AdapterWithLogs,
    storage_item: SI,
) -> (u64, u32, StorageItemLink)
where
    SI: StorageItem,
{
    let (sequence_number, page_offset, link) = write_storage_item_after_log_end(
        storage_backend_adapter,
        PageGroupKind::Permanent,
        storage_item,
    );
    // The permanent log continues after it, as if `storage_backend_adapter` wrote it
    let log_end = &mut storage_backend_adapter.logs.log_ends[PageGroupKind::Permanent];
    log_end.next_sequence_number += 1;
    log_end.last_link = link;
    log_end.inner_next_page_offset += 1;
    block_on(
        storage_backend_adapter.write_temporary_storage_item(StorageItemTemporary::Segments(
            StorageItemTemporarySegments::default(),
        )),
    )
    .unwrap();

    (sequence_number, page_offset, link)
}

/// Permanent storage item that [`StorageItemPermanent`] doesn't have, as if it was written by a
/// different version of the code
///
/// [`StorageItemPermanent`]: crate::page_group::permanent::StorageItemPermanent
#[derive(Debug)]
struct UnknownPermanentStorageItem;

impl StorageItem for UnknownPermanentStorageItem {
    fn write_fields<Writer>(&self, _writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        // Not a variant of permanent storage items
        Ok(u8::MAX / 2)
    }

    fn read_fields(_variant: u8, _reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        panic!("Only written in tests");
    }
}

#[test]
fn storage_item_that_continues_the_log_but_cannot_be_decoded_is_an_error() {
    let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    // Follows the chain parameters
    assert_matches!(
        write_committed_permanent_storage_item_after_log_end(
            &mut storage_backend_adapter,
            UnknownPermanentStorageItem
        ),
        (2, 2, _)
    );
    drop(storage_backend_adapter);

    assert_matches!(
        open_database_with_options(database_options(&storage_backend)),
        Err(ClientDatabaseError::InvalidLogEntry {
            sequence_number: 2,
            page_offset: 2,
        })
    );
}

#[test]
#[cfg_attr(miri, ignore = "Replay errors are safe code, too slow under Miri")]
fn invalid_storage_items_that_continue_the_log_are_an_error() {
    // Each of them writes an invalid storage item right after the log end, bypassing the storage
    // backend adapter
    let write_invalid_storage_items: [fn(&mut AdapterWithLogs); _] = [
        // Next page group entry that names a page group beyond the storage backend
        |storage_backend_adapter| {
            write_storage_item_after_log_end(
                storage_backend_adapter,
                PageGroupKind::Temporary,
                StorageItemNextPageGroup {
                    page_group_index: storage_backend_adapter.adapter.storage_backend.num_pages()
                        / storage_backend_adapter
                            .adapter
                            .database_parameters
                            .page_group_size,
                },
            );
        },
        // Page group header in the middle of a page group
        |storage_backend_adapter| {
            let (container, _previous_link) = read_page_group_header(
                &storage_backend_adapter.adapter.storage_backend,
                storage_backend_adapter
                    .adapter
                    .database_parameters
                    .page_group_size,
            );
            write_storage_item_after_log_end(
                storage_backend_adapter,
                PageGroupKind::Temporary,
                container.storage_item,
            );
        },
        // Storage item in the last page of a page group, which is left for a next page group
        // entry. Page group 1 starts with its header and segment header 0, segment headers after
        // the last full page fill it up to the last page.
        |storage_backend_adapter| {
            let last_page_local_segment_index = u64::from(MIN_PAGE_GROUP_SIZE.get()) - 2;
            for last_local_segment_index in 1..last_page_local_segment_index {
                write_segment_headers(
                    storage_backend_adapter,
                    (0..=last_local_segment_index).map(segment_header).collect(),
                );
            }
            write_storage_item_after_log_end(
                storage_backend_adapter,
                PageGroupKind::Temporary,
                temporary_segment_headers(
                    (0..=last_page_local_segment_index)
                        .map(segment_header)
                        .collect(),
                ),
            );
        },
    ];
    for (index, write_invalid_storage_item) in write_invalid_storage_items.into_iter().enumerate() {
        let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        // Starts the temporary log
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        write_invalid_storage_item(&mut storage_backend_adapter);
        let log_end = storage_backend_adapter.logs.log_ends[PageGroupKind::Temporary];
        drop(storage_backend_adapter);

        let result = open_database_with_options(database_options(&storage_backend));
        assert_matches!(
            result.err(),
            Some(ClientDatabaseError::InvalidLogEntry {
                sequence_number,
                page_offset,
            }) if sequence_number == log_end.next_sequence_number
                && page_offset
                    == log_end.page_group_index * MIN_PAGE_GROUP_SIZE.get()
                        + log_end.inner_next_page_offset,
            "Storage item {index}"
        );
    }
}

#[test]
fn page_group_that_does_not_start_with_a_header_is_an_error() {
    // The next page group entry of page group 1 names page group 2, which starts with a segment
    // header that continues the log
    let page_group_size = MIN_PAGE_GROUP_SIZE;
    let storage_backend = MemoryStorageBackend::with_min_size(page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    let permanent_log_end_link =
        storage_backend_adapter.logs.log_ends[PageGroupKind::Permanent].last_link;
    let (sequence_number, _page_offset, next_page_group_link) = write_storage_item_after_log_end(
        &storage_backend_adapter,
        PageGroupKind::Temporary,
        StorageItemNextPageGroup {
            page_group_index: 2,
        },
    );
    drop(storage_backend_adapter);
    write_storage_item_at(
        &storage_backend,
        2 * page_group_size.get(),
        sequence_number + 1,
        temporary_segment_headers(vec![segment_header(1)]),
        next_page_group_link,
        permanent_log_end_link,
    );

    let result = open_database_with_options(database_options(&storage_backend));
    assert_matches!(
        result.err(),
        Some(ClientDatabaseError::InvalidLogEntry {
            sequence_number: error_sequence_number,
            page_offset: error_page_offset,
        }) if error_sequence_number == sequence_number + 1
            && error_page_offset == 2 * page_group_size.get()
    );
}

#[test]
fn next_page_group_entry_that_names_a_page_group_of_the_logs_ends_the_log_in_front_of_it() {
    // A next page group entry of the temporary log after segment header 0 names page group 0 of
    // the permanent log or page group 1 of its own. The page group header there doesn't continue
    // the log, so the log ends in front of the next page group entry, and the next storage item is
    // written in its place.
    let page_group_size = NonZeroU32::new(4).unwrap();
    for page_group_index in [0, 1] {
        let storage_backend =
            MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        write_storage_item_after_log_end(
            &storage_backend_adapter,
            PageGroupKind::Temporary,
            StorageItemNextPageGroup { page_group_index },
        );
        drop(storage_backend_adapter);

        let (mut storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(5, 0)]),
            "Page group {page_group_index}"
        );
        assert_eq!(
            reusable_free_page_groups(&storage_backend_adapter),
            [2],
            "Page group {page_group_index}"
        );
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
        drop(storage_backend_adapter);

        let (_storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(5, 0), (6, 1)]),
            "Page group {page_group_index}"
        );
        assert_eq!(
            permanent_page_offsets(&storage_backend),
            [1],
            "Page group {page_group_index}"
        );
    }
}

#[test]
fn page_groups_of_three_pages_hold_storage_items_of_one_page() {
    // Every page group of three pages holds a page group header, a storage item of one page and a
    // next page group entry
    let page_group_size = NonZeroU32::new(3).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(4 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for local_segment_index in 0..3 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(4, 0), (7, 1), (10, 2)])
    );
    assert!(reusable_free_page_groups(&storage_backend_adapter).is_empty());
}

#[test]
fn page_group_header_that_does_not_continue_the_log_or_is_foreign_ends_the_log() {
    // The header of page group 2, which the log continues in, gets a different sequence number,
    // database ID, database version, page group size, shard index or page group kind, as if it was
    // left there by another database or shard. The other shard has no temporary page group header,
    // so its page groups are plain free. The page group header still links to the next page group
    // entry, but page group 2 doesn't enter the log, which ends in front of the next page group
    // entry. Page group 2 is free and goes first, so writing continues with a new next page group
    // entry that names it and a new page group header there.
    let modifications: [fn(&mut StorageItemContainer<StorageItemPageGroupHeader>); _] = [
        |container| {
            container.sequence_number += 1;
        },
        |container| {
            container.storage_item.database_id = DatabaseId::new([1; _]);
        },
        |container| {
            container.storage_item.database_version += 1;
        },
        |container| {
            container.storage_item.page_group_size *= 2;
        },
        |container| {
            container.storage_item.shard_index = ShardIndex::new(1).unwrap();
            container.storage_item.page_group_kind = PageGroupKind::Permanent;
        },
        |container| {
            container.storage_item.page_group_kind = PageGroupKind::Permanent;
        },
    ];
    for (index, modify) in modifications.into_iter().enumerate() {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        for local_segment_index in 0..3 {
            write_segment_headers(
                &mut storage_backend_adapter,
                vec![segment_header(local_segment_index)],
            );
        }
        drop(storage_backend_adapter);
        let page_offset = 2 * page_group_size.get();
        let (expected_container, _previous_link) =
            read_page_group_header(&storage_backend, page_offset);
        modify_page_group_header(&storage_backend, page_offset, modify);

        let (mut storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(5, 0), (6, 1)]),
            "Modification {index}"
        );
        assert_eq!(
            reusable_free_page_groups(&storage_backend_adapter),
            [2, 3, 4],
            "Modification {index}"
        );
        assert_eq!(
            write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
            WriteLocation {
                page_offset: 9,
                num_pages: 1,
            },
            "Modification {index}"
        );
        drop(storage_backend_adapter);

        // A new header was written, which only differs in its nonce and global header index
        let (mut container, _previous_link) = read_page_group_header(&storage_backend, page_offset);
        container.storage_item.nonce = expected_container.storage_item.nonce;
        container.storage_item.global_header_index =
            expected_container.storage_item.global_header_index;
        assert_eq!(
            (container.sequence_number, container.storage_item),
            (
                expected_container.sequence_number,
                expected_container.storage_item
            ),
            "Modification {index}"
        );
    }
}

/// Storage backend with five page groups of 4 pages, into which storage items with segment headers
/// `local_segment_indices` were written, one segment header per storage item, and `lost_write` of
/// these writes was lost while the rest reached the pages, as if the process was killed while the
/// writes were in flight.
///
/// A storage item with a page group header in front of it is a single write, so storage items are
/// written at these page offsets (`H` is the page group header, `N` is the next page group entry):
///
/// page group 1: H, 0 (write 0), 1 (write 1), N (write 2)
/// page group 2: H, 2 (write 3), 3 (write 4), N (write 5)
/// page group 3: H, 4 (write 6), 5 (write 7), N (write 8)
fn storage_backend_with_lost_write(
    local_segment_indices: Range<u64>,
    lost_write: usize,
) -> MemoryStorageBackend {
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    storage_backend.fail_write(lost_write, Fault::Tear { num_pages: 0 });
    for local_segment_index in local_segment_indices {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }

    storage_backend
}

/// Page offsets and segment headers of storage items with a single segment header each, like the
/// ones returned by [`open_storage_backend_adapter()`]
fn single_segment_headers(storage_items: &[(u32, u64)]) -> Vec<(u32, Vec<SegmentHeader>)> {
    storage_items
        .iter()
        .map(|&(page_offset, local_segment_index)| {
            (page_offset, vec![segment_header(local_segment_index)])
        })
        .collect()
}

#[test]
fn log_ends_at_lost_next_page_group_entry() {
    // The write of the next page group entry of page group 1 is lost, while page group 2 with
    // segment headers 2 and 3 reaches the pages
    let storage_backend = storage_backend_with_lost_write(0..5, 2);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 1)]));
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
}

#[test]
fn log_ends_at_write_lost_while_later_writes_are_in_flight() {
    // The write of the next page group entry of page group 1 is lost, while page group 2 with
    // segment headers 2 and 3 reaches the pages, but storage items are written to the write buffer
    // and all writes are in flight at once
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    // More write buffer entries than writes, so no write has to finish before the next one
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 16);
    storage_backend.hold_writes();
    storage_backend.fail_write(2, Fault::Tear { num_pages: 0 });
    for local_segment_index in 0..5 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    storage_backend.release_writes();
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 1)]));
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
}

#[test]
fn log_starts_with_its_first_page_group() {
    // The write of page group 1 with its header and segment header 0 is lost, so page group 2 can't
    // continue the log, even though its storage items reached the pages. Page
    // groups 2 and 3 are reused after page group 4, in the order of the global header indices of
    // their temporary page group headers.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for local_segment_index in 0..5 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [4, 2, 3]
    );
}

#[test]
fn temporary_storage_item_in_front_of_the_chain_parameters_is_an_error() {
    // Segment header 0 is written without chain parameters, which the database never does
    let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
    let (adapter, logs) = block_on(StorageBackendAdapter::open(
        database_parameters(&storage_backend),
        0,
        |_storage_item| Ok(()),
        storage_backend.clone(),
    ))
    .unwrap();
    let mut storage_backend_adapter = AdapterWithLogs { adapter, logs };
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    drop(storage_backend_adapter);

    // After the header of page group 1
    assert_matches!(
        open_database_with_options(database_options(&storage_backend)),
        Err(ClientDatabaseError::TemporaryStorageItemBeforeChainParameters { page_offset })
            if page_offset == MIN_PAGE_GROUP_SIZE.get() + 1
    );
}

#[test]
fn writes_continue_at_the_end_of_the_log() {
    // The write of segment header 3 is lost, so the log ends before it, and the next page group
    // entry after it doesn't continue the log even once a storage item is written in its place,
    // since it links to segment header 3, which is not the storage item written there
    let storage_backend = storage_backend_with_lost_write(0..5, 4);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
        WriteLocation {
            page_offset: 10,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (9, 2), (10, 100)])
    );
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [3, 4]);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn stale_entry_right_after_the_end_of_the_log_is_overwritten() {
    // In the log of each page group kind, the write of storage item `A` is lost, while the "next
    // page group" entry `N` after it and page group 2 reach the pages. `A` is written again after
    // reopening, so after reopening again `N` is right after the end of the log, linking to the
    // lost `A`. The next storage item `C` doesn't fit, so a new next page group entry is written
    // in place of `N` rather than after it, and page group 2 is reused (`H` is the page group
    // header, `B` is the storage item after `N`):
    //
    // first page group: H, X, A, N
    // page group 2:     H, B (left from before the first reopening), then H, C
    //
    // In the permanent log, `X` is the chain parameters, in the temporary log a segment header
    // written first. A segment header is written after each permanent storage item to commit it.
    for page_group_kind in [PageGroupKind::Permanent, PageGroupKind::Temporary] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
        let page_offsets = || match page_group_kind {
            PageGroupKind::Permanent => permanent_page_offsets(&storage_backend),
            PageGroupKind::Temporary => open_storage_backend_adapter(&storage_backend)
                .1
                .into_iter()
                .map(|(page_offset, _segment_headers)| page_offset)
                .collect(),
        };
        let write = |storage_backend_adapter: &mut AdapterWithLogs| {
            let location = write_one_page_storage_item(storage_backend_adapter, page_group_kind);
            if page_group_kind == PageGroupKind::Permanent {
                write_one_page_storage_item(storage_backend_adapter, PageGroupKind::Temporary);
            }
            location
        };
        // The temporary log starts in page group 1, which is the first free page group
        let first_page_group_index = match page_group_kind {
            PageGroupKind::Permanent => 0,
            PageGroupKind::Temporary => 1,
        };
        let a_page_offset = first_page_group_index * page_group_size.get() + 2;
        let page_offset_in_front = first_page_group_index * page_group_size.get() + 1;

        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Temporary);
        storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
        for _ in 0..2 {
            write(&mut storage_backend_adapter);
        }
        drop(storage_backend_adapter);

        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write(&mut storage_backend_adapter);
        drop(storage_backend_adapter);
        assert_eq!(
            page_offsets(),
            [page_offset_in_front, a_page_offset],
            "{page_group_kind:?}"
        );

        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            reusable_free_page_groups(&storage_backend_adapter),
            [2, 3, 4],
            "{page_group_kind:?}"
        );
        assert_eq!(
            write(&mut storage_backend_adapter),
            WriteLocation {
                page_offset: 9,
                num_pages: 1,
            },
            "{page_group_kind:?}"
        );
        drop(storage_backend_adapter);

        assert_eq!(
            page_offsets(),
            [page_offset_in_front, a_page_offset, 9],
            "{page_group_kind:?}"
        );
    }
}

#[test]
fn page_group_whose_header_was_not_written_again_does_not_continue_the_log() {
    // The write of segment header 1 is lost, while the next page group entry `N1` after it and
    // page group 2 with segment headers 2 and 3 reach the pages. After reopening, segment headers
    // 1 and 2 are written again, with a new next page group entry `N2` that names page group 2
    // again, but the write of page group 2 with its new header is lost. The old header of page
    // group 2 has the next sequence number, but links to `N1` rather than `N2`, so neither it nor
    // the storage items after it are accepted.
    let storage_backend = storage_backend_with_lost_write(0..4, 1);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    storage_backend.fail_write(2, Fault::Tear { num_pages: 0 });
    for local_segment_index in 1..=2 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 1)]));
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (9, 100)])
    );
}

#[test]
fn log_follows_next_page_group_entries_rather_than_page_offsets() {
    // Only the header of page group 3 reaches the pages from the write of segment header 2, which
    // would commit chain parameters `B`, so they are not committed and page group 2, which the
    // permanent log moved to for them, is free after reopening. The temporary log continues in
    // page group 3 and takes page group 2 after that (`H` is the page group header, `N` is the next
    // page group entry):
    //
    // page group 0: H, chain parameters, chain parameters `A`, N
    // page group 1: H, segment header 0, segment header 1, N
    // page group 2: H, chain parameters `B` (not committed), then H, segment header 4
    // page group 3: H, segment header 2, segment header 3, N
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    // Writes are `A`, page group 1 with segment header 0, segment header 1, then a next page group
    // entry and page group 2 with `B`, and a next page group entry and page group 3 with segment
    // header 2
    storage_backend.fail_write(6, Fault::Tear { num_pages: 1 });
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    for local_segment_index in 0..=1 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [2, 4]);
    for local_segment_index in 2..=4 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (13, 2), (14, 3), (9, 4)])
    );
    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2]);
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [4]);
}

#[test]
fn storage_items_left_in_reused_page_group_are_not_accepted() {
    // The write of page group 2 with its header and segment header 2 is lost, while segment header
    // 3 and the next page group entry after it reach the pages. After reopening, page group 2
    // is reused for the same storage item, but with a new page group header, so segment header 3
    // links to a storage item that is not in front of it.
    let storage_backend = storage_backend_with_lost_write(0..5, 3);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 1)]));
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (9, 2)])
    );
}

/// Write a block storage item with empty contents, which the storage backend adapter doesn't
/// decode, and return its write location
fn write_block(storage_backend_adapter: &mut AdapterWithLogs) -> WriteLocation {
    block_on(
        storage_backend_adapter.write_temporary_storage_item(StorageItemTemporary::Block(
            StorageItemTemporaryBlock {
                best_number: BlockNumber::ZERO,
                header: SharedAlignedBuffer::EMPTY,
                body: SharedAlignedBuffer::EMPTY,
                mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
                new_shard_segments_bits: Vec::new(),
                system_contract_states: [].into_iter().collect(),
            },
        )),
    )
    .unwrap()
}

/// Indices of free page groups of `storage_backend_adapter` that can be reused now
fn reusable_free_page_groups(storage_backend_adapter: &AdapterWithLogs) -> VecDeque<u32> {
    storage_backend_adapter
        .adapter
        .free_page_groups
        .iter()
        .filter(|free_page_group| {
            !storage_backend_adapter
                .adapter
                .is_write_before_in_flight(free_page_group.freed_at_submission_index)
        })
        .map(|free_page_group| free_page_group.index)
        .collect()
}

/// Indices of free page groups of `storage_backend_adapter` that wait for writes in flight
fn waiting_free_page_groups(storage_backend_adapter: &AdapterWithLogs) -> VecDeque<u32> {
    storage_backend_adapter
        .adapter
        .free_page_groups
        .iter()
        .filter(|free_page_group| {
            storage_backend_adapter
                .adapter
                .is_write_before_in_flight(free_page_group.freed_at_submission_index)
        })
        .map(|free_page_group| free_page_group.index)
        .collect()
}

/// Write segment headers 0 to 5, block `W`, segment header 6, block `Y` and segment header 7 into
/// a storage backend with 9 page groups of 5 pages, making `Y` the base block once it is written.
/// With `lost_write`, the write at that index (counted from segment header 0) is lost while later
/// ones reach the pages. Writes are (`H` is the page group header, `N` is the next page group
/// entry, `sN` is segment header `N`, the number in parentheses is the index of the write):
///
/// page group 1: H, s0 (0), s1 (1), s2 (2), N (3)
/// page group 2: H, s3 (4), s4 (5), s5 (6), N (7)
/// page group 3: H, W (8), s6 (9), Y (10), N (11)
/// page group 4: H (records `Y` as the base block, frees page groups 1 and 2), s7 (12)
///
/// Returns the storage backend and free page groups.
fn write_with_base(lost_write: Option<usize>) -> (MemoryStorageBackend, VecDeque<u32>) {
    let page_group_size = NonZeroU32::new(5).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(9 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    if let Some(lost_write) = lost_write {
        storage_backend.fail_write(lost_write, Fault::Tear { num_pages: 0 });
    }
    for local_segment_index in 0..6 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    write_block(&mut storage_backend_adapter);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(6)]);
    let y_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter
        .logs
        .set_base(y_location.page_offset);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(7)]);

    (
        storage_backend,
        reusable_free_page_groups(&storage_backend_adapter),
    )
}

/// Open a storage backend adapter on `storage_backend` and return page offsets of temporary
/// storage items in the order they are replayed in, free page groups and the number of temporary
/// page group headers the temporary log was tried to start at
fn replay_temporary_page_offsets(
    storage_backend: &MemoryStorageBackend,
) -> (Vec<u32>, VecDeque<u32>, usize) {
    let mut page_offsets = Vec::new();
    let mut num_tries = 0;
    let (adapter, logs) = block_on(StorageBackendAdapter::open(
        database_parameters(storage_backend),
        0,
        |storage_item| {
            match storage_item {
                ReplayedStorageItem::Start => {
                    num_tries += 1;
                    page_offsets.clear();
                }
                ReplayedStorageItem::Permanent(_arg) => {}
                ReplayedStorageItem::Temporary(arg) => {
                    page_offsets.push(arg.page_offset);
                }
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();
    let storage_backend_adapter = AdapterWithLogs { adapter, logs };

    (
        page_offsets,
        reusable_free_page_groups(&storage_backend_adapter),
        num_tries,
    )
}

#[test]
fn page_groups_in_front_of_the_base_block_are_freed() {
    // Page groups 1 and 2 are freed after the page groups that were never used, `W` in front of `Y`
    // is skipped
    let (storage_backend, free_page_groups) = write_with_base(None);
    assert_eq!(free_page_groups, [5, 6, 7, 8, 1, 2]);

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (vec![17, 18, 21], VecDeque::from([5, 6, 7, 8, 1, 2]), 1)
    );
}

#[test]
fn freed_page_groups_are_reused_oldest_first() {
    // Free page groups get these temporary page group headers, and the ones freed longest ago are
    // reused first:
    //
    // page group 5: of another database, reused like page groups that were never used
    // page group 6: with the global header index of the one of page group 3, which the temporary
    //               log starts after, so it is left over from a log cut off by a crash and reused
    //               like page groups that were never used
    // page group 8: with the global header index of the one of page group 1, so it is reused
    //               between page groups 1 and 2
    let (storage_backend, _free_page_groups) = write_with_base(None);
    let database_parameters = block_on(read_database_parameters(&storage_backend)).unwrap();
    let (page_group_1_header, _previous_link) = read_page_group_header(&storage_backend, 5);
    let (page_group_3_header, _previous_link) = read_page_group_header(&storage_backend, 15);
    for (page_group_index, database_id, global_header_index) in [
        (5, DatabaseId::new([1; _]), 1),
        (
            6,
            database_parameters.database_id,
            page_group_3_header.storage_item.global_header_index,
        ),
        (
            8,
            database_parameters.database_id,
            page_group_1_header.storage_item.global_header_index,
        ),
    ] {
        write_storage_item_at(
            &storage_backend,
            page_group_index * 5,
            0,
            StorageItemPageGroupHeader::new(
                DatabaseParameters {
                    database_id,
                    ..database_parameters
                },
                PageGroupKind::Temporary,
                ShardIndex::BEACON_CHAIN,
                global_header_index,
                LogStarts {
                    permanent: 0,
                    temporary: page_group_index,
                },
                None,
                0,
            )
            .unwrap(),
            StorageItemLink::NONE,
            StorageItemLink::NONE,
        );
    }

    let (_page_offsets, free_page_groups, _num_tries) =
        replay_temporary_page_offsets(&storage_backend);
    assert_eq!(free_page_groups, [5, 6, 7, 1, 8, 2]);
}

#[test]
fn page_groups_are_freed_once_a_temporary_page_group_header_records_the_base_block() {
    // Writes in a storage backend with 6 page groups of 4 pages (`H` is the page group header, `N`
    // is the next page group entry, `P` is chain parameters written again, `sN` is segment header
    // `N`):
    //
    // page group 0: H, chain parameters, P, N
    // page group 1: H, s0, s1, N
    // page group 2: H, Y, s2, N
    // page group 3: H, P
    // page group 4: H (records `Y` as the base block), s3
    //
    // `Y` becomes the base block once it is written. Page group 1 in front of it is not freed then,
    // nor with the permanent page group header of page group 3, only with the temporary page group
    // header of page group 4.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(6 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for local_segment_index in 0..=1 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    let y_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter
        .logs
        .set_base(y_location.page_offset);
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [3, 4, 5]
    );
    for _ in 0..2 {
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    }
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [4, 5]);
    for local_segment_index in 2..=3 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [5, 1]);
}

#[test]
fn freed_page_groups_become_reusable_in_order_once_writes_in_front_of_them_finished() {
    // Writes in a storage backend with 5 page groups of 3 pages (`H` is the page group header, `N`
    // is the next page group entry, `sN` is segment header `N`, the number in parentheses is the
    // index of the write):
    //
    // page group 1: H, s0 (0), N (1)
    // page group 2: H, s1 (2, held), N (3)
    // page group 3: H, Y (4), N (5)
    // page group 4: H (records `Y` as the base block, frees page groups 1 and 2), s2 (6), N (7)
    // page group 1: H, s3 (8), N (9)
    // page group 2: H, s4 (10)
    //
    // Page groups 1 and 2 become reusable only once the held write in front of the temporary page
    // group header that freed them finished, in the order they were freed. No other page group is
    // free, so writing segment header 3 waits for that.
    let page_group_size = NonZeroU32::new(3).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    // More write buffer entries than writes, so no write has to finish before the next one
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 16);
    storage_backend.fail_write(2, Fault::Hold);
    for local_segment_index in 0..=1 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    let y_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter
        .logs
        .set_base(y_location.page_offset);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    assert!(reusable_free_page_groups(&storage_backend_adapter).is_empty());
    assert_eq!(waiting_free_page_groups(&storage_backend_adapter), [1, 2]);

    {
        let mut write = pin!(
            storage_backend_adapter
                .write_temporary_storage_item(temporary_segment_headers(vec![segment_header(3)]))
        );
        assert!(
            write
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
        storage_backend.release_writes();
        block_on(write).unwrap();
    }
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [2]);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(4)]);

    let (page_offsets, _free_page_groups, _num_tries) =
        replay_temporary_page_offsets(&storage_backend);
    assert_eq!(page_offsets, [10, 13, 4, 7]);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn page_group_freed_in_front_of_a_lost_write_is_not_reused() {
    // Writes in a storage backend with 5 page groups of 5 pages (`H` is the page group header, `N`
    // is the next page group entry, `sN` is segment header `N`, the number in parentheses is the
    // index of the write):
    //
    // page group 1: H, s0 (0), Y0 (1), s1 (2), N (3)
    // page group 2: H (records `Y0` as the base block), s2 (4), Y1 (5), s3 (6, held), N (7)
    // page group 3: H (records `Y1` as the base block, frees page group 1), s4 (8), s5 (9), s6
    // (10),               N (11)
    // page group 4: H, s7 (12), s8 (13), s9 (14), then N (15) for s10 waits
    //
    // Page group 4 is free from the start, so the log moves on to it without waiting. Page group 1
    // waits for s3 to finish, so the log waits for s3 before it reuses page group 1. s3 is then
    // lost, so the temporary log doesn't reach the temporary page group header of page group 3 and
    // starts at `Y0` in page group 1, as recorded in the temporary page group header of page group
    // 2. s0 in front of `Y0` is replayed too, only blocks in front of the base block are skipped.
    let page_group_size = NonZeroU32::new(5).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    // More write buffer entries than writes, so no write has to finish before the next one
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 16);
    storage_backend.fail_write(6, Fault::Hold);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    let y0_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter
        .logs
        .set_base(y0_location.page_offset);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    let y1_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter
        .logs
        .set_base(y1_location.page_offset);
    for local_segment_index in 3..=6 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [4]);
    assert_eq!(waiting_free_page_groups(&storage_backend_adapter), [1]);

    let mut context = Context::from_waker(Waker::noop());
    assert!(
        pin!(
            storage_backend_adapter
                .write_temporary_storage_item(temporary_segment_headers(vec![segment_header(7)]))
        )
        .poll(&mut context)
        .is_ready()
    );
    assert_eq!(
        storage_backend_adapter.logs.log_ends[PageGroupKind::Temporary].page_group_index,
        4
    );
    for local_segment_index in 8..=9 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    assert!(
        pin!(
            storage_backend_adapter
                .write_temporary_storage_item(temporary_segment_headers(vec![segment_header(10)]))
        )
        .poll(&mut context)
        .is_pending()
    );
    storage_backend.fail_held_writes();
    drop(storage_backend_adapter);

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (vec![6, 7, 8, 11, 12], VecDeque::from([3, 4]), 3)
    );
}

#[test]
fn newest_temporary_page_group_header_the_log_does_not_reach_is_skipped() {
    // The write of segment header 6 is lost, so the log doesn't reach the temporary page group
    // header of page group 4. The one of page group 3 is the next one, it records no base block,
    // so the log starts in the first temporary page group. Page group 4 is left over from a log cut
    // off by a crash.
    let (storage_backend, _free_page_groups) = write_with_base(Some(9));

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (
            vec![6, 7, 8, 11, 12, 13, 16],
            VecDeque::from([4, 5, 6, 7, 8]),
            2
        )
    );
}

#[test]
fn newest_temporary_page_group_header_that_does_not_continue_the_log_is_skipped() {
    // Segment headers 7 to 9 are written after reopening, so the log continues in page group 5
    // after a next page group entry at page offset 24. The temporary page group header of page
    // group 5 is then replaced with a newer one that doesn't link to that next page group entry,
    // as if it was left over from a log cut off by a crash. The log doesn't accept it and ends in
    // front of the next page group entry, so page group 5 is not on the log, and the temporary log
    // starts at the next temporary page group header, the one of page group 4.
    let (storage_backend, _free_page_groups) = write_with_base(None);
    let (adapter, logs) = block_on(StorageBackendAdapter::open(
        database_parameters(&storage_backend),
        0,
        |_storage_item| Ok(()),
        storage_backend.clone(),
    ))
    .unwrap();
    let mut storage_backend_adapter = AdapterWithLogs { adapter, logs };
    for local_segment_index in 7..=9 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);
    let (page_group_5_header, _previous_link) = read_page_group_header(&storage_backend, 25);
    write_storage_item_at(
        &storage_backend,
        25,
        page_group_5_header.sequence_number + 1,
        page_group_5_header.storage_item,
        StorageItemLink::NONE,
        StorageItemLink::NONE,
    );

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (
            vec![17, 18, 21, 22, 23],
            VecDeque::from([5, 6, 7, 8, 1, 2]),
            2
        )
    );
}

#[test]
fn temporary_page_group_header_whose_start_page_group_was_reused_is_skipped_without_replaying() {
    // Like in `newest_temporary_page_group_header_the_log_does_not_reach_is_skipped()`, but page
    // group 5 gets a temporary page group header that records a base block in page group 4. It has
    // the global header index of the header of page group 4. So page group 4 looks reused, and the
    // temporary log can't start there. The temporary page group header of page group 5 is skipped
    // without replaying anything, only the ones of page groups 4 and 3 are tried.
    let (storage_backend, _free_page_groups) = write_with_base(Some(9));
    let (page_group_4_header, _previous_link) = read_page_group_header(&storage_backend, 20);
    write_storage_item_at(
        &storage_backend,
        25,
        page_group_4_header.sequence_number,
        StorageItemPageGroupHeader::new(
            page_group_4_header.storage_item.database_parameters(),
            PageGroupKind::Temporary,
            ShardIndex::BEACON_CHAIN,
            page_group_4_header.storage_item.global_header_index,
            LogStarts {
                permanent: 0,
                temporary: 4,
            },
            Some(21),
            0,
        )
        .unwrap(),
        StorageItemLink::NONE,
        StorageItemLink::NONE,
    );

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (
            vec![6, 7, 8, 11, 12, 13, 16],
            VecDeque::from([4, 5, 6, 7, 8]),
            2
        )
    );
}

#[test]
fn temporary_page_group_header_whose_base_block_is_not_where_the_temporary_log_starts_is_skipped() {
    // The temporary page group header of page group 4 records the base block in page group 3, but
    // is changed to record that the temporary log starts in page group 2. It is skipped without
    // replaying anything. The one of page group 3 records no base block and that the temporary log
    // starts in page group 1, which wasn't reused since it was freed, so the log starts there. It
    // continues to the changed header of page group 4, but segment header 7 doesn't link to that
    // one.
    let (storage_backend, _free_page_groups) = write_with_base(None);
    modify_page_group_header(&storage_backend, 20, |container| {
        container.storage_item.temporary_log_start = 2;
    });

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (
            vec![6, 7, 8, 11, 12, 13, 16, 17, 18],
            VecDeque::from([5, 6, 7, 8]),
            1
        )
    );
}

#[test]
fn temporary_page_group_header_older_than_the_permanent_log_start_is_skipped() {
    // The page group header of page group 0, where the permanent log starts, gets a higher global
    // header index than any temporary page group header, as if page group 0 was reused since they
    // were written. No temporary page group header is where the log can start, so both logs start
    // empty. The temporary log starts in page group 5, the first free page group, which has no
    // page group header.
    let (storage_backend, _free_page_groups) = write_with_base(None);
    modify_page_group_header(&storage_backend, 0, |container| {
        container.storage_item.global_header_index = 100;
    });

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (vec![], VecDeque::from([6, 7, 8, 1, 2, 3, 4]), 1)
    );
}

#[test]
fn temporary_page_group_header_whose_log_start_holds_the_other_page_group_kind_is_skipped() {
    // The temporary page group header of page group 1 records that the temporary log starts in
    // permanent page group 0, or that the permanent log starts in temporary page group 1. Either
    // way, the page group header there is of the other page group kind, so the temporary page
    // group header is skipped without replaying anything, and both logs start empty. The temporary
    // log starts in page group 2, the first free page group, which has no page group header.
    let modifications: [fn(&mut StorageItemContainer<StorageItemPageGroupHeader>); 2] = [
        |container| container.storage_item.temporary_log_start = 0,
        |container| container.storage_item.permanent_log_start = 1,
    ];
    for modify in modifications {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(4 * page_group_size.get(), page_group_size);
        let mut storage_backend_adapter = open_storage_backend_adapter(&storage_backend).0;
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        drop(storage_backend_adapter);
        assert_eq!(
            replay_temporary_page_offsets(&storage_backend),
            (vec![5], VecDeque::from([2, 3]), 1)
        );

        modify_page_group_header(&storage_backend, page_group_size.get(), modify);

        assert_eq!(
            replay_temporary_page_offsets(&storage_backend),
            (vec![], VecDeque::from([3, 1]), 1)
        );
    }
}

#[test]
fn global_header_index_continues_after_page_group_headers_of_all_shards() {
    // Page group 3 gets a temporary page group header of another shard with a global header index
    // above the ones of the database. Page group 3 holds closed logs of that shard, which are free
    // after page group 2, which was never used. The page group header written next gets the global
    // header index after it.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(4 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    drop(storage_backend_adapter);
    write_storage_item_at(
        &storage_backend,
        3 * page_group_size.get(),
        0,
        StorageItemPageGroupHeader::new(
            database_parameters(&storage_backend),
            PageGroupKind::Temporary,
            ShardIndex::new(1).unwrap(),
            10,
            LogStarts {
                permanent: 2,
                temporary: 3,
            },
            None,
            0,
        )
        .unwrap(),
        StorageItemLink::NONE,
        StorageItemLink::NONE,
    );

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [2, 3]);
    for local_segment_index in 1..=2 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (container, _previous_link) =
        read_page_group_header(&storage_backend, 2 * page_group_size.get());
    assert_eq!(container.storage_item.global_header_index, 11);
}

/// Write a page group header into page group `page_group_index`, bypassing the storage backend
/// adapter. The header is of `shard_index` and `page_group_kind`, has `global_header_index` and
/// records `log_starts`.
fn write_page_group_header(
    storage_backend: &MemoryStorageBackend,
    page_group_index: u32,
    shard_index: u32,
    page_group_kind: PageGroupKind,
    global_header_index: u64,
    log_starts: LogStarts,
) {
    let database_parameters = database_parameters(storage_backend);
    write_storage_item_at(
        storage_backend,
        page_group_index * database_parameters.page_group_size,
        0,
        StorageItemPageGroupHeader::new(
            database_parameters,
            page_group_kind,
            ShardIndex::new(shard_index).unwrap(),
            global_header_index,
            log_starts,
            None,
            0,
        )
        .unwrap(),
        StorageItemLink::NONE,
        StorageItemLink::NONE,
    );
}

/// Indices of free page groups of `storage_backend_adapter` with the shards whose closed logs they
/// are on
fn free_page_groups_with_closed_shards(
    storage_backend_adapter: &AdapterWithLogs,
) -> Vec<(u32, Option<u32>)> {
    storage_backend_adapter
        .adapter
        .free_page_groups
        .iter()
        .map(|free_page_group| {
            (
                free_page_group.index,
                free_page_group.closed_shard.map(u32::from),
            )
        })
        .collect()
}

/// Write page group headers of other shards into a storage backend with 12 page groups of 4 pages,
/// where the beacon chain has page groups 0 and 1 with global header indices 0 and 1 (`Pn`/`Tn` is
/// a permanent/temporary page group header with global header index `n`, `Tn(t, p)` records that
/// the temporary and the permanent log start in page groups `t` and `p`):
///
/// page group 2: shard 1, P2, stale
/// page group 3: shard 1, T3(3, 2), stale
/// page group 4: shard 1, P4, where the permanent log starts
/// page group 5: shard 1, T5(5, 4), where the temporary log starts
/// page group 6: shard 1, T9(5, 4), the newest temporary page group header
/// page group 7: shard 2, P6
/// page group 8: shard 2, T7(8, 7)
/// page group 9: shard 3, P8, no temporary page group header
/// page group 10: phantom shard 1024, T10(10, 9)
/// page group 11: no page group header
fn storage_backend_with_closed_shards() -> MemoryStorageBackend {
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(12 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    drop(storage_backend_adapter);
    let page_group_headers = [
        (2, 1, PageGroupKind::Permanent, 2, (0, 2)),
        (3, 1, PageGroupKind::Temporary, 3, (3, 2)),
        (4, 1, PageGroupKind::Permanent, 4, (0, 4)),
        (5, 1, PageGroupKind::Temporary, 5, (5, 4)),
        (6, 1, PageGroupKind::Temporary, 9, (5, 4)),
        (7, 2, PageGroupKind::Permanent, 6, (0, 7)),
        (8, 2, PageGroupKind::Temporary, 7, (8, 7)),
        (9, 3, PageGroupKind::Permanent, 8, (0, 9)),
        (10, 1024, PageGroupKind::Temporary, 10, (10, 9)),
    ];
    for (
        page_group_index,
        shard_index,
        page_group_kind,
        global_header_index,
        (temporary, permanent),
    ) in page_group_headers
    {
        write_page_group_header(
            &storage_backend,
            page_group_index,
            shard_index,
            page_group_kind,
            global_header_index,
            LogStarts {
                permanent,
                temporary,
            },
        );
    }

    storage_backend
}

#[test]
fn closed_logs_of_other_shards_go_to_the_back_of_free_page_groups() {
    // Page groups of shard 2 go before the ones of shard 1, whose newest page group header is
    // newer. Within a shard, temporary page groups go first, then permanent page groups, newest
    // first within each kind. Stale page groups of shard 1 are plain free, like the ones of shard 3
    // without a temporary page group header, of the phantom shard and without a page group
    // header. The page group header written next continues after all of them.
    let storage_backend = storage_backend_with_closed_shards();

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    assert_eq!(
        free_page_groups_with_closed_shards(&storage_backend_adapter),
        [
            (2, None),
            (3, None),
            (9, None),
            (10, None),
            (11, None),
            (8, Some(2)),
            (7, Some(2)),
            (6, Some(1)),
            (5, Some(1)),
            (4, Some(1)),
        ]
    );
    assert_eq!(
        storage_backend_adapter.adapter.closed_shards(),
        [ShardIndex::new(1).unwrap(), ShardIndex::new(2).unwrap()]
    );
    assert_eq!(storage_backend_adapter.adapter.next_global_header_index, 11);
}

#[test]
fn no_page_group_of_a_closed_shard_is_stale_where_its_log_can_not_start() {
    // Like in `closed_logs_of_other_shards_go_to_the_back_of_free_page_groups()`, but the newest
    // temporary page group header of shard 1 records that the permanent log starts in page group
    // 11 or 3. Page group 11 has no page group header, and page group 3 has a temporary one. So no
    // permanent page group of shard 1 is stale, and page group 2 is on its closed logs too.
    for permanent_log_start in [11, 3] {
        let storage_backend = storage_backend_with_closed_shards();
        write_page_group_header(
            &storage_backend,
            6,
            1,
            PageGroupKind::Temporary,
            9,
            LogStarts {
                permanent: permanent_log_start,
                temporary: 5,
            },
        );

        let (storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            free_page_groups_with_closed_shards(&storage_backend_adapter),
            [
                (3, None),
                (9, None),
                (10, None),
                (11, None),
                (8, Some(2)),
                (7, Some(2)),
                (6, Some(1)),
                (5, Some(1)),
                (4, Some(1)),
                (2, Some(1)),
            ],
            "Permanent log start {permanent_log_start}"
        );
    }
}

#[test]
fn page_groups_where_older_temporary_page_group_headers_of_a_closed_shard_start_are_kept() {
    // Shard 1 has page group headers in page groups 2 to 6 of a storage backend with 8 page groups
    // of 4 pages, where the beacon chain has page groups 0 and 1 (see
    // `storage_backend_with_closed_shards()` for the notation):
    //
    // page group 2: P2, where the permanent log starts
    // page group 3: T3(3, 2)
    // page group 4: T4(3, 2)
    // page group 5: T5(t, 2)
    // page group 6: T6(5, 2), the newest temporary page group header, which moved the base block
    //
    // T5 and T6 are kept. With `t` = 4, T5 records that the temporary log starts in page group 4,
    // so page group 4 is kept too. T4 is not followed, so page group 3 is stale. The temporary log
    // can't start in page group 6, whose page group header is newer than T5, or in page group 2,
    // which is permanent. So with `t` = 6 or 2, T5 keeps nothing more, and page group 4 is stale
    // too.
    let free_page_groups_with_kept_page_group_4 = vec![
        (3, None),
        (7, None),
        (6, Some(1)),
        (5, Some(1)),
        (4, Some(1)),
        (2, Some(1)),
    ];
    let free_page_groups_with_stale_page_group_4 = vec![
        (3, None),
        (4, None),
        (7, None),
        (6, Some(1)),
        (5, Some(1)),
        (2, Some(1)),
    ];
    for (temporary_log_start, free_page_groups) in [
        (4, free_page_groups_with_kept_page_group_4),
        (6, free_page_groups_with_stale_page_group_4.clone()),
        (2, free_page_groups_with_stale_page_group_4),
    ] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(8 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        drop(storage_backend_adapter);
        let page_group_headers = [
            (2, PageGroupKind::Permanent, 2, (0, 2)),
            (3, PageGroupKind::Temporary, 3, (3, 2)),
            (4, PageGroupKind::Temporary, 4, (3, 2)),
            (5, PageGroupKind::Temporary, 5, (temporary_log_start, 2)),
            (6, PageGroupKind::Temporary, 6, (5, 2)),
        ];
        for (page_group_index, page_group_kind, global_header_index, (temporary, permanent)) in
            page_group_headers
        {
            write_page_group_header(
                &storage_backend,
                page_group_index,
                1,
                page_group_kind,
                global_header_index,
                LogStarts {
                    permanent,
                    temporary,
                },
            );
        }

        let (storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            free_page_groups_with_closed_shards(&storage_backend_adapter),
            free_page_groups,
            "Temporary log start {temporary_log_start}"
        );
    }
}

#[test]
fn database_is_opened_with_closed_shards_written_most_recently_first() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    drop(database);
    // Shard 2 has the newest page group header
    for (page_group_index, shard_index, global_header_index) in [(10, 2, 20), (12, 1, 10)] {
        write_page_group_header(
            &storage_backend,
            page_group_index,
            shard_index,
            PageGroupKind::Temporary,
            global_header_index,
            LogStarts {
                permanent: page_group_index + 1,
                temporary: page_group_index,
            },
        );
    }

    let (_database, closed_shards) =
        open_database_with_closed_shards(database_options(&storage_backend)).unwrap();
    assert_eq!(
        closed_shards,
        [ShardIndex::new(2).unwrap(), ShardIndex::new(1).unwrap()]
    );
}

#[test]
fn closed_logs_are_reused_last_and_replay_only_enters_page_groups_taken_for_them() {
    // Shard 1 starts its logs in page groups 2 and 3 of a storage backend with 10 page groups of 4
    // pages and writes segment headers 0 to 4 (`H` is the page group header, `N` is the next page
    // group entry, `sN` is segment header `N`):
    //
    // page group 2: H
    // page group 3: H, s0, s1, N
    // page group 4: H, s2, s3, N
    // page group 5: H, s4
    //
    // Once its logs are closed, its page groups follow page groups 6 to 9, temporary page groups
    // newest first, then the permanent one. The beacon chain writes until it reuses page group 5,
    // and its writes are held, so page group 5 still holds the page group header of the shard.
    // Replay of the page groups taken for the shard ends in front of page group 5 anyway.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(10 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 32);
    let shard_index = ShardIndex::new(1).unwrap();
    let adapter = &mut storage_backend_adapter.adapter;
    let mut shard_logs = block_on(adapter.start_logs(shard_index)).unwrap();
    for local_segment_index in 0..5 {
        block_on(adapter.write_temporary_storage_item(
            &mut shard_logs,
            temporary_segment_headers(vec![segment_header(local_segment_index)]),
        ))
        .unwrap();
    }
    block_on(adapter.finish_writes()).unwrap();
    adapter.free_closed_logs(shard_index, shard_logs.page_group_indices());
    assert_eq!(
        free_page_groups_with_closed_shards(&storage_backend_adapter),
        [
            (6, None),
            (7, None),
            (8, None),
            (9, None),
            (5, Some(1)),
            (4, Some(1)),
            (3, Some(1)),
            (2, Some(1)),
        ]
    );

    // Page groups 1 and 6 to 9 hold two segment headers each, the eleventh one goes into page
    // group 5
    storage_backend.hold_writes();
    for local_segment_index in 0..11 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    let adapter = &mut storage_backend_adapter.adapter;
    let taken_page_groups = block_on(adapter.take_closed_page_groups(shard_index)).unwrap();
    assert_eq!(taken_page_groups, [4, 3, 2]);
    assert!(adapter.closed_shards().is_empty());

    let mut page_offsets = Vec::new();
    let logs = block_on(replay_closed_logs(
        &storage_backend,
        database_parameters(&storage_backend),
        shard_index,
        &taken_page_groups,
        |storage_item| {
            match storage_item {
                ReplayedStorageItem::Start => page_offsets.clear(),
                ReplayedStorageItem::Permanent(_arg) => {}
                ReplayedStorageItem::Temporary(arg) => page_offsets.push(arg.page_offset),
            }
            Ok(())
        },
    ))
    .unwrap()
    .unwrap();
    assert_eq!(page_offsets, [13, 14, 17, 18]);
    assert_eq!(logs.page_group_indices().collect::<Vec<_>>(), [4, 3, 2]);
    storage_backend.release_writes();
}

#[test]
fn database_whose_temporary_log_can_not_start_anywhere_starts_empty() {
    // The write of segment header 6 is lost and the temporary page group header of page group 1 is
    // corrupted, as if page group 1 was reused before the writes in front of the temporary page
    // group header that freed it reached the disk. No temporary page group header is where the log
    // can start, so both logs start empty and the chain parameters are written again. The temporary
    // log starts in page group 1, which has no page group header and is the first free page group.
    // Page groups with temporary page group headers go to free page groups in the order of their
    // global header indices. Storage items left after the end of the new log don't continue it.
    let (storage_backend, _free_page_groups) = write_with_base(Some(9));
    storage_backend.flip_byte(5, 0);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [5, 6, 7, 8, 2, 3, 4]
    );
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]);
    drop(storage_backend_adapter);

    assert_eq!(permanent_page_offsets(&storage_backend), [1]);
    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (vec![6], VecDeque::from([5, 6, 7, 8, 2, 3, 4]), 1)
    );
}

#[test]
fn empty_database_without_a_free_page_group_for_the_temporary_log_is_not_opened() {
    // The storage backend only has the first page group, which the permanent log starts with, so
    // the temporary log of the empty database has no page group to start in
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend = MemoryStorageBackend::with_size(page_group_size.get(), page_group_size);

    assert_matches!(
        block_on(StorageBackendAdapter::open(
            database_parameters(&storage_backend),
            0,
            |_storage_item| Ok(()),
            storage_backend.clone(),
        )),
        Err(ClientDatabaseError::StorageBackendTooSmall {
            num_pages: 4,
            min_num_pages: 8,
            num_permanent_page_groups: 1,
            num_temporary_page_groups: 1,
        })
    );
}

#[test]
fn writes_are_refused_once_there_is_no_free_page_group() {
    // Page groups 1 and 2 hold four storage items of one page, the fifth one needs a next page
    // group entry, which isn't written without a free page group to name
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for local_segment_index in 0..4 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    let num_writes = storage_backend.writes().len();
    let result = block_on(
        storage_backend_adapter
            .write_temporary_storage_item(temporary_segment_headers(vec![segment_header(4)])),
    );
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(storage_backend.writes().len(), num_writes);
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (9, 2), (10, 3)])
    );
}

#[test]
fn storage_items_from_before_forced_formatting_are_not_accepted() {
    // The storage item after the chain parameters would be an error if it was read
    let page_group_size = MIN_PAGE_GROUP_SIZE;
    let storage_backend = MemoryStorageBackend::with_min_size(page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_committed_permanent_storage_item_after_log_end(
        &mut storage_backend_adapter,
        UnknownPermanentStorageItem,
    );
    drop(storage_backend_adapter);

    block_on(ClientDatabase::<OwnedBeaconChainBlock, _>::format(
        &storage_backend,
        ClientDatabaseFormatOptions {
            page_group_size,
            force: true,
        },
    ))
    .unwrap();

    open_database(&storage_backend);
}

#[test]
fn storage_item_that_links_to_the_last_one_out_of_sequence_ends_the_log() {
    // Segment header 1 links to segment header 0 in front of it, but skips sequence numbers
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    let log_ends = storage_backend_adapter.logs.log_ends;
    drop(storage_backend_adapter);
    write_storage_item_at(
        &storage_backend,
        6,
        log_ends[PageGroupKind::Temporary].next_sequence_number + 1,
        temporary_segment_headers(vec![segment_header(1)]),
        log_ends[PageGroupKind::Temporary].last_link,
        log_ends[PageGroupKind::Permanent].last_link,
    );

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
}

/// Links of permanent storage items in the log of the database on `storage_backend`, whether they
/// are committed or not, and committed links of storage items of its temporary log
fn read_logs(
    storage_backend: &MemoryStorageBackend,
) -> (Vec<StorageItemLink>, Vec<StorageItemLink>) {
    let database_parameters = block_on(read_database_parameters(storage_backend)).unwrap();
    // The logs may enter every page group with a page group header
    let page_group_size = database_parameters.page_group_size;
    let mut buffer = OwnedPages::EMPTY;
    let page_group_headers = (0..storage_backend.num_pages() / page_group_size)
        .filter_map(|page_group_index| {
            block_on(read_storage_item_at(
                storage_backend,
                &mut buffer,
                page_group_index * page_group_size,
            ))
            .unwrap()
            .map(|container| (page_group_index, container))
        })
        .collect::<BTreeMap<_, _>>();
    let mut permanent_log_stream = block_on(LogStream::<_, StorageItemPermanent>::new(
        storage_backend,
        database_parameters,
        ShardIndex::BEACON_CHAIN,
        &page_group_headers,
        0,
    ))
    .unwrap()
    .unwrap();
    let mut permanent_links = Vec::new();
    while block_on(permanent_log_stream.next()).unwrap().is_some() {
        permanent_links.push(permanent_log_stream.log_end().last_link);
    }
    // The temporary log starts in page group 1, which is the first free page group
    let mut temporary_log_stream = block_on(LogStream::<_, StorageItemTemporary>::new(
        storage_backend,
        database_parameters,
        ShardIndex::BEACON_CHAIN,
        &page_group_headers,
        1,
    ))
    .unwrap()
    .unwrap();
    let mut committed_links = Vec::new();
    while let Some((_arg, committed_link)) = block_on(temporary_log_stream.next()).unwrap() {
        committed_links.push(committed_link);
    }

    (permanent_links, committed_links)
}

#[test]
fn temporary_storage_items_record_the_last_permanent_storage_item() {
    // Storage items are written in this order: the chain parameters `C`, temporary storage item
    // `T0`, permanent storage item `P1`, `T1`, `P2`, `P3`, `T2`
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for page_group_kind in [
        PageGroupKind::Temporary,
        PageGroupKind::Permanent,
        PageGroupKind::Temporary,
        PageGroupKind::Permanent,
        PageGroupKind::Permanent,
        PageGroupKind::Temporary,
    ] {
        write_one_page_storage_item(&mut storage_backend_adapter, page_group_kind);
    }
    drop(storage_backend_adapter);

    let (permanent_links, committed_links) = read_logs(&storage_backend);
    assert_eq!(permanent_links.len(), 4);
    assert_eq!(
        committed_links,
        [permanent_links[0], permanent_links[1], permanent_links[3]]
    );
}

#[test]
fn permanent_storage_items_are_committed_by_the_next_temporary_storage_item() {
    // The chain parameters and chain parameters `P` after them are only replayed once a temporary
    // storage item is written after them
    for is_committed in [false, true] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
        if is_committed {
            write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Temporary);
        }
        drop(storage_backend_adapter);

        let expected_page_offsets: &[u32] = if is_committed { &[1, 2] } else { &[] };
        assert_eq!(
            permanent_page_offsets(&storage_backend),
            expected_page_offsets,
            "Committed: {is_committed}"
        );
    }
}

#[test]
fn temporary_storage_item_that_links_to_a_lost_permanent_storage_item_ends_both_logs() {
    // The write of chain parameters `P` is lost, while segment header 1 after it reaches the pages,
    // so it is not accepted (`H` is the page group header, `N` is the next page group entry):
    //
    // page group 1: H, segment header 0, segment header 1 (links to `P`), N
    //
    // Segment headers 2 to 49 take two pages and don't fit in place of segment header 1, so a next
    // page group entry is written there and page group 2 is reused.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    assert_eq!(permanent_page_offsets(&storage_backend), [1]);
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
    let segment_headers = (2..=49).map(segment_header).collect::<Vec<_>>();
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, segment_headers.clone()),
        WriteLocation {
            page_offset: 9,
            num_pages: 2,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        [(5, vec![segment_header(0)]), (9, segment_headers)]
    );
}

#[test]
fn temporary_storage_item_that_links_to_another_permanent_storage_item_ends_both_logs() {
    // The write of segment header 1 is lost, so chain parameters `A` in front of it are not
    // committed, and chain parameters `B` are written in their place after reopening. The write of
    // `B` is lost, while segment header 2 after it reaches the pages. The permanent log has `A`
    // where segment header 2 expects `B`, so both logs end in front of segment header 2 without
    // replaying `A`. Chain parameters `D` are written in place of `A` after reopening again.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    drop(storage_backend_adapter);
    assert_eq!(permanent_page_offsets(&storage_backend), [1]);

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 2,
            num_pages: 1,
        }
    );
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    assert_eq!(permanent_page_offsets(&storage_backend), [1]);
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 2,
            num_pages: 1,
        }
    );
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(3)]);
    drop(storage_backend_adapter);

    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2]);
    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 3)]));
}

#[test]
fn temporary_storage_item_that_links_into_a_lost_page_group_ends_both_logs() {
    // Chain parameters `A` follow the first chain parameters. The write of page group 2 with its
    // header and chain parameters `B` is lost, while segment header 1 after them reaches the
    // pages. The permanent log doesn't reach `B`, so both logs end in front of segment header 1,
    // and page group 2 is free (`H` is the page group header, `N` is the next page group entry):
    //
    // page group 0: H, first chain parameters, A, N
    // page group 1: H, segment header 0, segment header 1 (links to `B`)
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    // Page group 2 is written after the permanent next page group entry
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    drop(storage_backend_adapter);

    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2, 9]);
}
