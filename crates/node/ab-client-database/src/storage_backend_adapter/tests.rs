use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages};
use crate::storage_backend_adapter::page_group_header::StorageItemPageGroupHeader;
use crate::storage_backend_adapter::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_backend_adapter::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemError,
    StorageItemLink, UniqueStorageItem,
};
use crate::storage_backend_adapter::{
    PageGroupKind, StorageBackendAdapter, StorageItemHandlerArg, StorageItemHandlers, WriteLocation,
};
use crate::test_utils::{
    CHAIN_PARAMETERS, Fault, HugeStorageBackend, MemoryStorageBackend, database_options,
    genesis_block_builder, open_database, open_database_with_options, segment_header,
};
use crate::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatOptions, ClientDatabaseOptions,
    DatabaseId, PageGroupSizeError,
};
use ab_client_api::{ChainInfo, ChainInfoWrite};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::segments::SegmentHeader;
use futures::FutureExt;
use futures::executor::block_on;
use std::assert_matches;
use std::num::NonZeroU32;
use std::ops::Range;

/// Page of `container` that links to the storage item `previous_link` links to
fn page_group_header_page(
    container: &StorageItemContainer<StorageItemPageGroupHeader>,
    previous_link: StorageItemLink,
) -> OwnedPages {
    let mut page = OwnedPages::EMPTY;
    StorageBackendAdapter::<MemoryStorageBackend>::write_pages_to_buffer(
        container,
        container.layout().unwrap(),
        None,
        previous_link,
        SessionValue::random().unwrap(),
        &mut page,
        0,
    )
    .unwrap();

    page
}

/// Replace the page group header at `page_offset` with the one `modify` makes of it, keeping its
/// sequence number and link
fn modify_page_group_header<Modify>(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
    modify: Modify,
) where
    Modify: FnOnce(&mut StorageItemPageGroupHeader),
{
    let (result, page) = block_on(storage_backend.read(OwnedPages::EMPTY, 1, page_offset)).unwrap();
    result.unwrap();
    let storage_item = EncodedStorageItem::read_from_pages(&page.into_shared()).unwrap();
    let previous_link = storage_item.previous_link;
    let mut container = storage_item.decode::<StorageItemPageGroupHeader>().unwrap();
    modify(&mut container.storage_item);

    block_on(storage_backend.write(
        page_group_header_page(&container, previous_link).into_shared(),
        page_offset,
    ))
    .unwrap()
    .0
    .unwrap();
}

#[test]
fn open_rejects_page_group_size_larger_than_storage_backend() {
    // As if the page group header was corrupted or written for a different storage backend
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let num_pages = storage_backend.num_pages();
    modify_page_group_header(&storage_backend, 0, |page_group_header| {
        page_group_header.page_group_size = num_pages + 1;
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
        modify_page_group_header(&storage_backend, 0, modify);
        open_database_with_options(database_options(&storage_backend)).err()
    };
    let version = StorageBackendAdapter::<MemoryStorageBackend>::VERSION;

    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.database_version += 1;
        }),
        Some(ClientDatabaseError::UnsupportedDatabaseVersion { database_version })
            if database_version == version + 1
    );
    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.page_group_size = 1;
        }),
        Some(ClientDatabaseError::InvalidPageGroupSize {
            error: PageGroupSizeError::TooSmall { page_group_size: 1 }
        })
    );
    assert_matches!(
        open_with_first_page_group_header(|page_group_header| {
            page_group_header.page_group_kind = PageGroupKind::Temporary;
        }),
        Some(ClientDatabaseError::NonPermanentFirstPageGroup)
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
fn open_rejects_page_group_size_exceeding_buffer_capacity() {
    // Storage backend is large enough, but the page group doesn't fit into a buffer for reading it
    let first_page = page_group_header_page(
        &StorageItemContainer {
            sequence_number: 0,
            storage_item: StorageItemPageGroupHeader {
                database_id: DatabaseId::new([1; _]),
                database_version: StorageBackendAdapter::<HugeStorageBackend>::VERSION,
                page_group_kind: PageGroupKind::Permanent,
                padding: [0; _],
                page_group_size: u32::MAX,
                nonce: [0; _],
            },
        },
        StorageItemLink::NONE,
    );

    let result = block_on(ClientDatabase::<OwnedBeaconChainBlock, _>::open(
        ClientDatabaseOptions {
            block_confirmation_depth: BlockNumber::from(5),
            genesis_block_builder,
            storage_backend: HugeStorageBackend {
                first_page: first_page.into_shared(),
            },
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

#[test]
fn page_groups_with_foreign_headers_are_free() {
    // Page groups 2, 3 and 4 get a different database ID, database version and page group size
    // than the first page group, as if they were left there by another database
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let database = open_database(&storage_backend);
    // Three storage items of one page fill a temporary page group
    for local_segment_index in 0..12 {
        block_on(database.persist_segment_headers(vec![segment_header(local_segment_index)]))
            .unwrap();
    }
    drop(database);
    let foreign_page_offsets =
        [2, 3, 4].map(|page_group_index| page_group_index * page_group_size.get());
    let [
        database_id_page_offset,
        database_version_page_offset,
        page_group_size_page_offset,
    ] = foreign_page_offsets;
    modify_page_group_header(
        &storage_backend,
        database_id_page_offset,
        |page_group_header| {
            page_group_header.database_id = DatabaseId::new([1; _]);
        },
    );
    modify_page_group_header(
        &storage_backend,
        database_version_page_offset,
        |page_group_header| {
            page_group_header.database_version += 1;
        },
    );
    modify_page_group_header(
        &storage_backend,
        page_group_size_page_offset,
        |page_group_header| {
            page_group_header.page_group_size *= 2;
        },
    );

    let database = open_database(&storage_backend);

    assert_eq!(database.last_segment_header(), Some(segment_header(2)));
    {
        let state = database.inner.state.read_blocking();
        let storage_backend_adapter = state.storage_backend_adapter.read_blocking();
        assert_eq!(
            storage_backend_adapter.free_page_groups,
            foreign_page_offsets
        );
    }
}

/// Open a storage backend adapter with `write_buffer_size` write buffer entries on
/// `storage_backend` and write [`CHAIN_PARAMETERS`] if it doesn't have chain parameters yet, like
/// [`ClientDatabase::open()`] does. Returns it together with the page offsets and segment headers
/// of temporary storage items in the order they were read in.
fn open_storage_backend_adapter_with_write_buffer_size(
    storage_backend: &MemoryStorageBackend,
    write_buffer_size: usize,
) -> (
    StorageBackendAdapter<MemoryStorageBackend>,
    Vec<(u32, Vec<SegmentHeader>)>,
) {
    let mut has_chain_parameters = false;
    let mut storage_items = Vec::new();
    let mut storage_backend_adapter = block_on(StorageBackendAdapter::open(
        write_buffer_size,
        StorageItemHandlers {
            permanent: |arg: StorageItemHandlerArg<StorageItemPermanent>| {
                let StorageItemPermanent::ChainParameters(_chain_parameters) = arg.storage_item;
                has_chain_parameters = true;
                Ok(())
            },
            temporary: |arg: StorageItemHandlerArg<StorageItemTemporary>| {
                let StorageItemTemporary::SegmentHeaders(storage_item) = arg.storage_item else {
                    panic!("Only segment headers are written");
                };
                storage_items.push((arg.page_offset, storage_item.entries));
                Ok(())
            },
        },
        storage_backend.clone(),
    ))
    .unwrap();
    if !has_chain_parameters {
        block_on(storage_backend_adapter.write_chain_parameters(*CHAIN_PARAMETERS)).unwrap();
    }

    (storage_backend_adapter, storage_items)
}

/// [`open_storage_backend_adapter_with_write_buffer_size()`] without write buffer entries
fn open_storage_backend_adapter(
    storage_backend: &MemoryStorageBackend,
) -> (
    StorageBackendAdapter<MemoryStorageBackend>,
    Vec<(u32, Vec<SegmentHeader>)>,
) {
    open_storage_backend_adapter_with_write_buffer_size(storage_backend, 0)
}

/// Write a storage item with `segment_headers` and return its write location
fn write_segment_headers(
    storage_backend_adapter: &mut StorageBackendAdapter<MemoryStorageBackend>,
    segment_headers: Vec<SegmentHeader>,
) -> WriteLocation {
    block_on(
        storage_backend_adapter.write_storage_item(StorageItemTemporary::SegmentHeaders(
            StorageItemSlice {
                entries: segment_headers,
            },
        )),
    )
    .unwrap()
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
        Ok(u8::MAX)
    }

    fn read_fields(_variant: u8, _reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        panic!("Only written in tests");
    }
}

impl UniqueStorageItem for UnknownPermanentStorageItem {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Permanent;
}

#[test]
fn storage_item_that_continues_the_log_but_cannot_be_decoded_is_an_error() {
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    // Follows the chain parameters
    assert_eq!(
        block_on(storage_backend_adapter.write_storage_item(UnknownPermanentStorageItem)).unwrap(),
        WriteLocation {
            page_offset: 2,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    assert_matches!(
        open_database_with_options(database_options(&storage_backend)),
        Err(ClientDatabaseError::FailedToDecodeStorageItem {
            sequence_number: 2,
            page_offset: 2,
        })
    );
}

/// Storage backend with five page groups of 4 pages, into which storage items with segment headers
/// `local_segment_indices` were written, one segment header per storage item, and `lost_write` of
/// these writes was lost while the rest reached the pages, as if the process was killed while the
/// writes were in flight.
///
/// A storage item with a page group header in front of it is a single write, so storage items are
/// written at these page offsets (`H` is the page group header):
///
/// page group 1: H, 0 (write 0), 1 (write 1), 2 (write 2)
/// page group 2: H, 3 (write 3), 4 (write 4), 5 (write 5)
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
fn log_ends_at_write_lost_before_page_group_switch() {
    // The write of segment header 2 is lost, while the next page group with segment headers 3 and
    // 4 reaches the pages
    let storage_backend = storage_backend_with_lost_write(0..5, 2);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 1)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [8, 12, 16]);
}

#[test]
fn log_ends_at_write_lost_while_later_writes_are_in_flight() {
    // The write of segment header 2 is lost, while the next page group with segment headers 3 and
    // 4 reaches the pages, but storage items are written to the write buffer and all writes are in
    // flight at once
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
    assert_eq!(storage_backend_adapter.free_page_groups, [8, 12, 16]);
}

#[test]
fn write_dropped_while_waiting_for_a_write_buffer_entry_leaves_no_gap() {
    // The only write buffer entry is occupied by the write of segment header 0, which is held
    // back, while the write of segment header 1 is dropped
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 1);
    storage_backend.hold_writes();
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    assert!(
        storage_backend_adapter
            .write_storage_item(StorageItemTemporary::SegmentHeaders(StorageItemSlice {
                entries: vec![segment_header(1)],
            }))
            .now_or_never()
            .is_none()
    );
    storage_backend.release_writes();
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 2)]));
}

#[test]
fn log_starts_with_the_first_page_group() {
    // The write of page group 1 with its header and segment header 0 is lost, so page group 2
    // can't continue the log, even though its storage items reached the pages
    let storage_backend = storage_backend_with_lost_write(0..5, 0);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
    assert_eq!(storage_backend_adapter.free_page_groups, [4, 8, 12, 16]);
}

#[test]
fn temporary_storage_items_written_without_chain_parameters_are_not_accepted() {
    // Segment header 0 is written while the database has no chain parameters, so the header of page
    // group 1 doesn't link to chain parameters. The database is opened without chain parameters
    // after that, so it is empty. As if page group 2 was allocated before page group 1, segment
    // header 100 starts page group 2 once the chain parameters are written, with the same sequence
    // number as page group 1, but only page group 2 links to the chain parameters.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
    let mut storage_backend_adapter = block_on(StorageBackendAdapter::open(
        0,
        StorageItemHandlers {
            permanent: |_arg| Ok(()),
            temporary: |_arg| Ok(()),
        },
        storage_backend.clone(),
    ))
    .unwrap();
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
    assert_eq!(storage_backend_adapter.free_page_groups, [4, 8]);
    storage_backend_adapter.free_page_groups.swap(0, 1);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(9, 100)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [4]);
}

#[test]
fn writes_continue_at_the_end_of_the_log() {
    // The write of segment header 2 is lost, so the log ends before it, and page group 2 doesn't
    // continue the log even once a storage item is written in its place: the page group header
    // links to segment header 2, which is not the storage item written there
    let storage_backend = storage_backend_with_lost_write(0..5, 2);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
        WriteLocation {
            page_offset: 7,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (7, 100)])
    );
    assert_eq!(storage_backend_adapter.free_page_groups, [8, 12, 16]);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn storage_items_after_a_lost_one_do_not_continue_the_log_once_it_is_written_again() {
    // The write of segment header 1 is lost, while segment header 2 after it and page group 2
    // reach the pages. After reopening, segment header 1 is written again the same way, like a
    // block imported again, but with another session value, so segment header 2 links to a
    // storage item that is not in front of it. The next storage item doesn't fit into the rest of
    // page group 1 and starts a new page group, whose header links to segment header 1.
    let storage_backend = storage_backend_with_lost_write(0..5, 1);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    // Enough segment headers to take two pages
    let segment_headers = (100..)
        .map(segment_header)
        .take(OwnedPages::ALIGN as usize / size_of::<SegmentHeader>() + 1)
        .collect::<Vec<_>>();
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, segment_headers.clone()),
        WriteLocation {
            page_offset: 9,
            num_pages: 2,
        }
    );
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        [
            (5, vec![segment_header(0)]),
            (6, vec![segment_header(1)]),
            (9, segment_headers),
        ]
    );
    assert_eq!(storage_backend_adapter.free_page_groups, [12, 16]);
}

#[test]
fn page_group_after_a_lost_storage_item_does_not_continue_the_log_once_it_is_written_again() {
    // The write of segment header 2 is lost, while page group 2 with segment headers 3 and 4
    // reaches the pages. After reopening, segment header 2 is written again the same way, but with
    // another session value, so the header of page group 2 links to a storage item that is not in
    // front of it, wherever the next page group goes.
    let storage_backend = storage_backend_with_lost_write(0..5, 2);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    // As if page group 3 was allocated before page group 2
    storage_backend_adapter.free_page_groups.swap(0, 1);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
        WriteLocation {
            page_offset: 13,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (7, 2), (13, 100)])
    );
    assert_eq!(storage_backend_adapter.free_page_groups, [8, 16]);
}

#[test]
fn page_groups_are_read_in_order_of_sequence_numbers_not_page_offsets() {
    // The write of the permanent storage item after the chain parameters is lost, while the ones
    // after it reach the pages, so the permanent page group in page group 1 is free after reopening
    // and the next temporary page group takes it (`H` is the page group header):
    //
    // page group 0: H, chain parameters, lost write, permanent storage item
    // page group 1: H, segment header 3
    // page group 2: H, segment header 0, segment header 1, segment header 2
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(4 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    // The last one starts a permanent page group in page group 1
    for _ in 0..3 {
        block_on(storage_backend_adapter.write_storage_item(UnknownPermanentStorageItem)).unwrap();
    }
    for local_segment_index in 0..3 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(3)]),
        WriteLocation {
            page_offset: 5,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(9, 0), (10, 1), (11, 2), (5, 3)])
    );
}

#[test]
fn storage_item_after_the_end_of_the_log_is_not_accepted_once_the_log_reaches_it() {
    // The write of segment header 1 is lost, while the one of segment header 2 after it reaches
    // the pages, then a different storage item takes the place of segment header 1 after
    // reopening. Segment header 2 links to the lost storage item and is not accepted, even though
    // its sequence number continues the log.
    let storage_backend = storage_backend_with_lost_write(0..3, 1);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]);
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0), (6, 100)]));
}

#[test]
fn storage_items_left_in_reused_page_group_are_not_accepted() {
    // The write of page group 2 with its header and segment header 3 is lost, while segment
    // headers 4 and 5 after it reach the pages. After reopening, page group 2 is free and reused
    // for the same storage item, but with a new page group header, so segment headers 4 and 5 link
    // to a storage item that is not in front of them.
    let storage_backend = storage_backend_with_lost_write(0..6, 3);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (7, 2)])
    );
    assert_eq!(storage_backend_adapter.free_page_groups, [8, 12, 16]);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(3)]),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(5, 0), (6, 1), (7, 2), (9, 3)])
    );
}

#[test]
fn storage_items_from_before_forced_formatting_are_not_accepted() {
    // The storage item after the chain parameters would be an error if it was read
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    block_on(storage_backend_adapter.write_storage_item(UnknownPermanentStorageItem)).unwrap();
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
    let container = StorageItemContainer {
        sequence_number: 5,
        storage_item: StorageItemTemporary::SegmentHeaders(StorageItemSlice {
            entries: vec![segment_header(1)],
        }),
    };
    let mut page = OwnedPages::EMPTY;
    StorageBackendAdapter::<MemoryStorageBackend>::write_pages_to_buffer(
        &container,
        container.layout().unwrap(),
        None,
        storage_backend_adapter.page_groups[PageGroupKind::Temporary].last_link,
        storage_backend_adapter.session_value,
        &mut page,
        0,
    )
    .unwrap();
    drop(storage_backend_adapter);
    block_on(storage_backend.write(page.into_shared(), 6))
        .unwrap()
        .0
        .unwrap();

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(5, 0)]));
}
