use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::commit::StorageItemTemporaryCommit;
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages};
use crate::storage_backend_adapter::log::LogStream;
use crate::storage_backend_adapter::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_backend_adapter::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemError,
    StorageItemLayout, StorageItemLink,
};
use crate::storage_backend_adapter::{
    DATABASE_VERSION, PageGroupKind, ReplayedStorageItem, StorageBackendAdapter, WriteLocation,
};
use crate::test_utils::{
    CHAIN_PARAMETERS, Fault, HugeStorageBackend, MemoryStorageBackend, database_options,
    genesis_block_builder, open_database, open_database_with_options, segment_header,
};
use crate::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatOptions, ClientDatabaseOptions,
    DatabaseId, PageGroupSizeError,
};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::segments::SegmentHeader;
use futures::FutureExt;
use futures::executor::block_on;
use std::num::NonZeroU32;
use std::ops::Range;
use std::{assert_matches, io};

/// Pages of `storage_item` with `sequence_number` that links to the storage item `previous_link`
/// links to
fn storage_item_pages<SI>(
    sequence_number: u64,
    storage_item: SI,
    previous_link: StorageItemLink,
) -> OwnedPages
where
    SI: StorageItem,
{
    let container = StorageItemContainer {
        sequence_number,
        storage_item,
    };
    let mut pages = OwnedPages::EMPTY;
    StorageBackendAdapter::<MemoryStorageBackend>::write_pages_to_buffer(
        &container,
        StorageItemLayout::new(&container.storage_item).unwrap(),
        None,
        previous_link,
        SessionValue::random().unwrap(),
        &mut pages,
        0,
    )
    .unwrap();

    pages
}

/// Write `storage_item` with `sequence_number` that links to the storage item `previous_link` links
/// to at `page_offset`, bypassing the storage backend adapter, and return the link to it
fn write_storage_item_at<SI>(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
    sequence_number: u64,
    storage_item: SI,
    previous_link: StorageItemLink,
) -> StorageItemLink
where
    SI: StorageItem,
{
    let pages = storage_item_pages(sequence_number, storage_item, previous_link).into_shared();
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
    let StorageItemContainer {
        sequence_number,
        storage_item: StorageItemPermanent::PageGroupHeader(page_group_header),
    } = storage_item.decode().unwrap()
    else {
        panic!("Not a page group header");
    };

    (
        StorageItemContainer {
            sequence_number,
            storage_item: page_group_header,
        },
        previous_link,
    )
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

    // Page group headers are the same in page groups of both kinds
    write_storage_item_at(
        storage_backend,
        page_offset,
        container.sequence_number,
        StorageItemPermanent::PageGroupHeader(container.storage_item),
        previous_link,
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
            let page_group_header = StorageItemPermanent::PageGroupHeader(container.storage_item);
            let link =
                write_storage_item_at(storage_backend, 0, 0, page_group_header, previous_link);
            let page_group_header = StorageItemPermanent::PageGroupHeader(container.storage_item);
            write_storage_item_at(storage_backend, 0, 0, page_group_header, link);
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
    // their commit follows the header of the first temporary page group
    for links_to_header in [true, false] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
        let (container, previous_link) = read_page_group_header(&storage_backend, 0);
        let header_link = write_storage_item_at(
            &storage_backend,
            0,
            0,
            StorageItemPermanent::PageGroupHeader(container.storage_item),
            previous_link,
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
        );
        let mut temporary_header = container.storage_item;
        temporary_header.page_group_kind = PageGroupKind::Temporary;
        let temporary_header_link = write_storage_item_at(
            &storage_backend,
            page_group_size.get(),
            0,
            StorageItemTemporary::PageGroupHeader(temporary_header),
            StorageItemLink::NONE,
        );
        write_storage_item_at(
            &storage_backend,
            page_group_size.get() + 1,
            1,
            StorageItemTemporary::Commit(StorageItemTemporaryCommit {
                link: chain_parameters_link,
            }),
            temporary_header_link,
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
    let first_page = storage_item_pages(
        0,
        StorageItemPermanent::PageGroupHeader(StorageItemPageGroupHeader {
            database_id: DatabaseId::new([1; _]),
            database_version: DATABASE_VERSION,
            page_group_kind: PageGroupKind::Permanent,
            padding: [0; _],
            page_group_size: u32::MAX,
            nonce: [0; _],
        }),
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
        |storage_item| {
            match storage_item {
                ReplayedStorageItem::Permanent(arg) => {
                    assert_matches!(arg.storage_item, StorageItemPermanent::ChainParameters(_));
                    has_chain_parameters = true;
                }
                ReplayedStorageItem::Temporary(arg) => {
                    let StorageItemTemporary::SegmentHeaders(storage_item) = arg.storage_item
                    else {
                        panic!("Only segment headers are written");
                    };
                    storage_items.push((arg.page_offset, storage_item.entries));
                }
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();
    if !has_chain_parameters {
        block_on(
            storage_backend_adapter
                .write_storage_item(StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS)),
        )
        .unwrap();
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

/// Page offsets of permanent storage items in the database on `storage_backend`, which are all
/// chain parameters in these tests
fn permanent_page_offsets(storage_backend: &MemoryStorageBackend) -> Vec<u32> {
    let mut page_offsets = Vec::new();
    block_on(StorageBackendAdapter::open(
        0,
        |storage_item| {
            if let ReplayedStorageItem::Permanent(arg) = storage_item {
                page_offsets.push(arg.page_offset);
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

/// Write a storage item of one page of `page_group_kind`: chain parameters or a segment header
fn write_one_page_storage_item(
    storage_backend_adapter: &mut StorageBackendAdapter<MemoryStorageBackend>,
    page_group_kind: PageGroupKind,
) -> WriteLocation {
    match page_group_kind {
        PageGroupKind::Permanent => block_on(
            storage_backend_adapter
                .write_storage_item(StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS)),
        )
        .unwrap(),
        PageGroupKind::Temporary => {
            write_segment_headers(storage_backend_adapter, vec![segment_header(0)])
        }
    }
}

/// Write `storage_item` right after the last storage item of the log of `page_group_kind`,
/// bypassing `storage_backend_adapter`, whose active page group must have space for it. A
/// permanent storage item is committed through `storage_backend_adapter`. Returns its sequence
/// number, page offset and the link to it.
fn write_storage_item_after_log_end<SI>(
    storage_backend_adapter: &mut StorageBackendAdapter<MemoryStorageBackend>,
    page_group_kind: PageGroupKind,
    storage_item: SI,
) -> (u64, u32, StorageItemLink)
where
    SI: StorageItem,
{
    let log_end = storage_backend_adapter.log_ends[page_group_kind];
    let page_offset = log_end.page_group_index
        * storage_backend_adapter.database_parameters.page_group_size
        + log_end.inner_next_page_offset;
    let link = write_storage_item_at(
        &storage_backend_adapter.storage_backend,
        page_offset,
        log_end.next_sequence_number,
        storage_item,
        log_end.last_link,
    );
    if page_group_kind == PageGroupKind::Permanent {
        block_on(
            storage_backend_adapter.write_entry(StorageItemTemporary::Commit(
                StorageItemTemporaryCommit { link },
            )),
        )
        .unwrap();
    }

    (log_end.next_sequence_number, page_offset, link)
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
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    // Follows the chain parameters
    assert_matches!(
        write_storage_item_after_log_end(
            &mut storage_backend_adapter,
            PageGroupKind::Permanent,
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
fn invalid_storage_items_that_continue_the_log_are_an_error() {
    let invalid_storage_items: [fn(
        &mut StorageBackendAdapter<MemoryStorageBackend>,
    ) -> StorageItemTemporary; _] = [
        // Next page group entry that names a page group beyond the storage backend
        |_storage_backend_adapter| {
            StorageItemTemporary::NextPageGroup(StorageItemNextPageGroup {
                page_group_index: 5,
            })
        },
        // Page group header in the middle of a page group
        |storage_backend_adapter| {
            let (container, _previous_link) = read_page_group_header(
                &storage_backend_adapter.storage_backend,
                storage_backend_adapter.database_parameters.page_group_size,
            );
            StorageItemTemporary::PageGroupHeader(container.storage_item)
        },
        // Storage item in the last page of a page group, which is left for a next page group entry
        |storage_backend_adapter| {
            write_segment_headers(storage_backend_adapter, vec![segment_header(0)]);
            StorageItemTemporary::SegmentHeaders(StorageItemSlice {
                entries: vec![segment_header(1)],
            })
        },
    ];
    let page_group_size = NonZeroU32::new(4).unwrap();
    for (index, invalid_storage_item) in invalid_storage_items.into_iter().enumerate() {
        let storage_backend =
            MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        let invalid_storage_item = invalid_storage_item(&mut storage_backend_adapter);
        let (sequence_number, page_offset, _link) = write_storage_item_after_log_end(
            &mut storage_backend_adapter,
            PageGroupKind::Temporary,
            invalid_storage_item,
        );
        drop(storage_backend_adapter);

        let result = open_database_with_options(database_options(&storage_backend));
        assert_matches!(
            result.err(),
            Some(ClientDatabaseError::InvalidLogEntry {
                sequence_number: error_sequence_number,
                page_offset: error_page_offset,
            }) if error_sequence_number == sequence_number && error_page_offset == page_offset,
            "Storage item {index}"
        );
    }
}

#[test]
fn page_group_that_does_not_start_with_a_header_is_an_error() {
    // The next page group entry of page group 1 names page group 2, which starts with a segment
    // header that continues the log
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    let (sequence_number, _page_offset, next_page_group_link) = write_storage_item_after_log_end(
        &mut storage_backend_adapter,
        PageGroupKind::Temporary,
        StorageItemTemporary::NextPageGroup(StorageItemNextPageGroup {
            page_group_index: 2,
        }),
    );
    drop(storage_backend_adapter);
    write_storage_item_at(
        &storage_backend,
        2 * page_group_size.get(),
        sequence_number + 1,
        StorageItemTemporary::SegmentHeaders(StorageItemSlice {
            entries: vec![segment_header(1)],
        }),
        next_page_group_link,
    );

    let result = open_database_with_options(database_options(&storage_backend));
    assert_matches!(
        result.err(),
        Some(ClientDatabaseError::InvalidLogEntry {
            sequence_number: error_sequence_number,
            page_offset: 8,
        }) if error_sequence_number == sequence_number + 1
    );
}

#[test]
fn page_group_in_the_logs_more_than_once_is_an_error() {
    // A next page group entry of the temporary log names page group 0 of the permanent log or page
    // group 1 of its own. The header there doesn't continue the log, but the page group is listed
    // twice.
    let page_group_size = NonZeroU32::new(4).unwrap();
    for page_group_index in [0, 1] {
        let storage_backend =
            MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write_storage_item_after_log_end(
            &mut storage_backend_adapter,
            PageGroupKind::Temporary,
            StorageItemTemporary::NextPageGroup(StorageItemNextPageGroup { page_group_index }),
        );
        drop(storage_backend_adapter);

        let result = open_database_with_options(database_options(&storage_backend));
        assert_matches!(
            result.err(),
            Some(ClientDatabaseError::PageGroupUsedMoreThanOnce {
                page_group_index: error_page_group_index,
            }) if error_page_group_index == page_group_index,
            "Page group {page_group_index}"
        );
    }
}

#[test]
fn page_groups_of_three_pages_hold_storage_items_of_one_page() {
    // Every page group of three pages holds a page group header, a storage item of one page and a
    // next page group entry. Page group 1 holds the commit of the chain parameters.
    let page_group_size = NonZeroU32::new(3).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(4 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for local_segment_index in 0..2 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(7, 0), (10, 1)]));
    assert!(storage_backend_adapter.free_page_groups.is_empty());
}

#[test]
fn page_group_header_that_does_not_continue_the_log_or_is_foreign_ends_the_log() {
    // The header of page group 2, which the log continues in, gets a different sequence number,
    // database ID, database version, page group size or page group kind, as if it was left there
    // by another database. The header still links to the next page group entry, the log ends
    // there and writing continues in page group 2 with a new header.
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
            single_segment_headers(&[(6, 0)]),
            "Modification {index}"
        );
        assert_eq!(
            storage_backend_adapter.free_page_groups,
            [3, 4],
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

        // A new header was written, which only differs in its nonce
        let (container, _previous_link) = read_page_group_header(&storage_backend, page_offset);
        assert_eq!(
            container.sequence_number, expected_container.sequence_number,
            "Modification {index}"
        );
        assert_eq!(
            StorageItemPageGroupHeader {
                nonce: expected_container.storage_item.nonce,
                ..container.storage_item
            },
            expected_container.storage_item,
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
/// written at these page offsets (`H` is the page group header, `C` is the commit of the chain
/// parameters, `N` is the next page group entry):
///
/// page group 1: H, C, 0 (write 0), N (write 1)
/// page group 2: H, 1 (write 2), 2 (write 3), N (write 4)
/// page group 3: H, 3 (write 5), 4 (write 6), N (write 7)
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
    // segment headers 1 and 2 reaches the pages
    let storage_backend = storage_backend_with_lost_write(0..5, 1);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 3, 4]);
}

#[test]
fn log_ends_at_write_lost_while_later_writes_are_in_flight() {
    // The write of the next page group entry of page group 1 is lost, while page group 2 with
    // segment headers 1 and 2 reaches the pages, but storage items are written to the write buffer
    // and all writes are in flight at once
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    // More write buffer entries than writes, so no write has to finish before the next one
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 16);
    storage_backend.hold_writes();
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    for local_segment_index in 0..5 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    storage_backend.release_writes();
    drop(storage_backend_adapter);

    let (storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 3, 4]);
}

#[test]
fn write_dropped_while_waiting_for_a_write_buffer_entry_leaves_no_gap() {
    // The only write buffer entry is occupied by the write of segment header 0, which is held
    // back, while the write of segment header 1 is dropped
    let page_group_size = NonZeroU32::new(5).unwrap();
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
    assert_eq!(storage_items, single_segment_headers(&[(7, 0), (8, 2)]));
}

#[test]
fn write_dropped_after_next_page_group_entry_continues_in_the_next_page_group() {
    // The next page group entry of page group 1 is submitted, but held back, and the write of
    // segment header 1 is dropped before it is submitted into page group 2: either while waiting
    // for the entry to be written without write buffer entries, or while waiting for the only
    // write buffer entry, which the entry occupies. The next storage item is written into page
    // group 2 with its header in front.
    for write_buffer_size in [0, 1] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter_with_write_buffer_size(
                &storage_backend,
                write_buffer_size,
            );
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        storage_backend.hold_writes();
        assert!(
            storage_backend_adapter
                .write_storage_item(StorageItemTemporary::SegmentHeaders(StorageItemSlice {
                    entries: vec![segment_header(1)],
                }))
                .now_or_never()
                .is_none(),
            "Write buffer size {write_buffer_size}"
        );
        storage_backend.release_writes();
        assert_eq!(
            write_segment_headers(&mut storage_backend_adapter, vec![segment_header(2)]),
            WriteLocation {
                page_offset: 9,
                num_pages: 1,
            },
            "Write buffer size {write_buffer_size}"
        );
        drop(storage_backend_adapter);

        let (storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(6, 0), (9, 2)]),
            "Write buffer size {write_buffer_size}"
        );
        assert_eq!(
            storage_backend_adapter.free_page_groups,
            [3, 4],
            "Write buffer size {write_buffer_size}"
        );
    }
}

#[test]
fn log_starts_with_its_first_page_group() {
    // The write of page group 1 with its header and the commit of the chain parameters is lost, so
    // page group 2 can't continue the log, even though its storage items reached the pages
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
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 3, 4]);
}

#[test]
fn temporary_storage_item_in_front_of_the_chain_parameters_is_an_error() {
    // Segment header 0 is written without chain parameters, which the database never does
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
    let mut storage_backend_adapter = block_on(StorageBackendAdapter::open(
        0,
        |_storage_item| Ok(()),
        storage_backend.clone(),
    ))
    .unwrap();
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    drop(storage_backend_adapter);

    assert_matches!(
        open_database_with_options(database_options(&storage_backend)),
        Err(ClientDatabaseError::TemporaryStorageItemBeforeChainParameters { page_offset: 5 })
    );
}

#[test]
fn writes_continue_at_the_end_of_the_log() {
    // The write of segment header 2 is lost, so the log ends before it, and the next page group
    // entry after it doesn't continue the log even once a storage item is written in its place,
    // since it links to segment header 2, which is not the storage item written there
    let storage_backend = storage_backend_with_lost_write(0..5, 3);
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
        single_segment_headers(&[(6, 0), (9, 1), (10, 100)])
    );
    assert_eq!(storage_backend_adapter.free_page_groups, [3, 4]);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn stale_entry_right_after_the_end_of_the_log_is_overwritten() {
    // In the log of each page group kind, the write of storage item `A` is lost, while the "next
    // page group" entry `N` after it and page group 2 reach the pages. `A` is written again after
    // reopening, so after reopening again `N` is right after the end of the log, linking to the
    // lost `A`. The next storage item `C` doesn't fit, so a new next page group entry is written
    // in place of `N` rather than after it, and page group 2 is reused (`H` is the page group
    // header, `X` is the chain parameters, `B` is the storage item after `N`):
    //
    // first page group: H, X, A, N
    // page group 2:     H, B (left from before the first reopening), then H, C
    //
    // In the temporary log, `X` is the commit of the chain parameters.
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
        let a_page_offset = page_group_kind.first_page_group_index() * page_group_size.get() + 2;
        // The chain parameters are in front of `A` in the permanent log
        let page_offsets_in_front = match page_group_kind {
            PageGroupKind::Permanent => vec![1],
            PageGroupKind::Temporary => vec![],
        };

        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
        for _ in 0..2 {
            write_one_page_storage_item(&mut storage_backend_adapter, page_group_kind);
        }
        drop(storage_backend_adapter);

        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        write_one_page_storage_item(&mut storage_backend_adapter, page_group_kind);
        drop(storage_backend_adapter);
        assert_eq!(
            page_offsets(),
            [page_offsets_in_front.as_slice(), &[a_page_offset]].concat(),
            "{page_group_kind:?}"
        );

        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_backend_adapter.free_page_groups,
            [2, 3, 4],
            "{page_group_kind:?}"
        );
        assert_eq!(
            write_one_page_storage_item(&mut storage_backend_adapter, page_group_kind),
            WriteLocation {
                page_offset: 9,
                num_pages: 1,
            },
            "{page_group_kind:?}"
        );
        drop(storage_backend_adapter);

        assert_eq!(
            page_offsets(),
            [page_offsets_in_front.as_slice(), &[a_page_offset, 9]].concat(),
            "{page_group_kind:?}"
        );
    }
}

#[test]
fn page_group_whose_header_was_not_written_again_does_not_continue_the_log() {
    // The write of segment header 0 is lost, while the next page group entry `N1` after it and
    // page group 2 with segment headers 1 and 2 reach the pages. After reopening, segment headers
    // 0 and 1 are written again, with a new next page group entry `N2` that names page group 2
    // again, but the write of page group 2 with its new header is lost. The old header of page
    // group 2 has the next sequence number, but links to `N1` rather than `N2`, so neither it nor
    // the storage items after it are accepted.
    let storage_backend = storage_backend_with_lost_write(0..4, 0);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
    storage_backend.fail_write(2, Fault::Tear { num_pages: 0 });
    for local_segment_index in 0..=1 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [3, 4]);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(100)]),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0), (9, 100)]));
}

#[test]
fn log_follows_next_page_group_entries_rather_than_page_offsets() {
    // Only the header of page group 3 reaches the pages from the write of the commit of the second
    // chain parameters, so they are not committed and page group 2, which the permanent log moved
    // to for them, is free after reopening. The temporary log continues in page group 3 and takes
    // page group 2 after that (`H` is the page group header, `C` is the commit of chain parameters,
    // `N` is the next page group entry):
    //
    // page group 0: H, chain parameters, chain parameters, N
    // page group 1: H, C, C, N
    // page group 2: H, chain parameters (not committed), then H, segment header 2
    // page group 3: H, segment header 0, segment header 1, N
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    // Writes are the first chain parameters, their commit, then a next page group entry and page
    // group 2 with the second chain parameters, and a next page group entry and page group 3 with
    // their commit
    storage_backend.fail_write(5, Fault::Tear { num_pages: 1 });
    for _ in 0..2 {
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    }
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 4]);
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
        single_segment_headers(&[(13, 0), (14, 1), (9, 2)])
    );
    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2]);
    assert_eq!(storage_backend_adapter.free_page_groups, [4]);
}

#[test]
fn storage_items_left_in_reused_page_group_are_not_accepted() {
    // The write of page group 2 with its header and segment header 1 is lost, while segment header
    // 2 and the next page group entry after it reach the pages. After reopening, page group 2
    // is reused for the same storage item, but with a new page group header, so segment header 2
    // links to a storage item that is not in front of it.
    let storage_backend = storage_backend_with_lost_write(0..5, 2);
    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [3, 4]);
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0), (9, 1)]));
}

#[test]
fn writes_are_refused_once_there_is_no_free_page_group() {
    // Page groups 1 and 2 hold the commit of the chain parameters and three storage items of one
    // page, the fourth one needs a next page group entry, which isn't written without a free page
    // group to name
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(3 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    for local_segment_index in 0..3 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    let num_writes = storage_backend.write_num_pages().len();
    let result = block_on(storage_backend_adapter.write_storage_item(
        StorageItemTemporary::SegmentHeaders(StorageItemSlice {
            entries: vec![segment_header(3)],
        }),
    ));
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(storage_backend.write_num_pages().len(), num_writes);
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(
        storage_items,
        single_segment_headers(&[(6, 0), (9, 1), (10, 2)])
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
    write_storage_item_after_log_end(
        &mut storage_backend_adapter,
        PageGroupKind::Permanent,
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
    // Segment header 0 links to the commit of the chain parameters in front of it, but skips
    // sequence numbers
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let (storage_backend_adapter, _storage_items) = open_storage_backend_adapter(&storage_backend);
    let previous_link = storage_backend_adapter.log_ends[PageGroupKind::Temporary].last_link;
    drop(storage_backend_adapter);
    write_storage_item_at(
        &storage_backend,
        6,
        5,
        StorageItemTemporary::SegmentHeaders(StorageItemSlice {
            entries: vec![segment_header(0)],
        }),
        previous_link,
    );

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
}

/// Links of permanent storage items in the log of the database on `storage_backend`, whether they
/// are committed or not, and storage items of its temporary log: the link of a commit or `None`
/// for anything else
fn read_logs(
    storage_backend: &MemoryStorageBackend,
) -> (Vec<StorageItemLink>, Vec<Option<StorageItemLink>>) {
    let mut permanent_log_stream =
        block_on(LogStream::<_, StorageItemPermanent>::new(storage_backend)).unwrap();
    let mut permanent_links = Vec::new();
    while let Some((_arg, link)) = block_on(permanent_log_stream.next()).unwrap() {
        permanent_links.push(link);
    }
    let mut temporary_log_stream = block_on(LogStream::<_, StorageItemTemporary>::new(
        &permanent_log_stream,
    ))
    .unwrap();
    let mut temporary_storage_items = Vec::new();
    while let Some((arg, _link)) = block_on(temporary_log_stream.next()).unwrap() {
        temporary_storage_items.push(
            if let StorageItemTemporary::Commit(commit) = arg.storage_item {
                Some(commit.link)
            } else {
                None
            },
        );
    }

    (permanent_links, temporary_storage_items)
}

#[test]
fn write_dropped_after_permanent_next_page_group_entry_leaves_nothing_to_commit() {
    // The permanent next page group entry in front of chain parameters `B` is submitted, but held
    // back, and the write of `B` is dropped before it is submitted into page group 2: either while
    // waiting for the entry to be written without write buffer entries, or while waiting for the
    // only write buffer entry, which the entry occupies. Nothing is committed after chain
    // parameters `A`, and the temporary log continues in page group 3, since the permanent log took
    // page group 2 (`H` is the page group header, `C` is a commit, `N` is the next page group
    // entry):
    //
    // page group 0: H, first chain parameters, A, N
    // page group 1: H, C (first chain parameters), C (A), N
    // page group 3: H, segment header 0
    for write_buffer_size in [0, 1] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter_with_write_buffer_size(
                &storage_backend,
                write_buffer_size,
            );
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
        storage_backend.hold_writes();
        assert!(
            storage_backend_adapter
                .write_storage_item(StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS))
                .now_or_never()
                .is_none(),
            "Write buffer size {write_buffer_size}"
        );
        storage_backend.release_writes();
        assert_eq!(
            write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]),
            WriteLocation {
                page_offset: 13,
                num_pages: 1,
            },
            "Write buffer size {write_buffer_size}"
        );
        drop(storage_backend_adapter);

        let (storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(13, 0)]),
            "Write buffer size {write_buffer_size}"
        );
        assert_eq!(
            storage_backend_adapter.free_page_groups,
            [2, 4],
            "Write buffer size {write_buffer_size}"
        );
        assert_eq!(
            permanent_page_offsets(&storage_backend),
            [1, 2],
            "Write buffer size {write_buffer_size}"
        );
    }
}

#[test]
fn every_permanent_storage_item_is_followed_by_its_commit() {
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Temporary);
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    drop(storage_backend_adapter);

    let (permanent_links, temporary_storage_items) = read_logs(&storage_backend);
    assert_eq!(permanent_links.len(), 3);
    assert_eq!(
        temporary_storage_items,
        [
            Some(permanent_links[0]),
            Some(permanent_links[1]),
            None,
            Some(permanent_links[2])
        ]
    );
}

#[test]
fn commit_of_a_lost_permanent_storage_item_ends_the_temporary_log() {
    // The write of chain parameters `P` is lost, while their commit and segment header 0 after it
    // reach the pages, so neither of them is accepted (`H` is the page group header, `C` is a
    // commit, `N` is the next page group entry):
    //
    // page group 1: H, C (first chain parameters), C (P), N
    // page group 2: H, segment header 0
    //
    // Segment headers 1 to 48 take two pages and don't fit in place of the commit of `P`, so a
    // next page group entry is written there and page group 2 is reused.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, []);
    assert_eq!(permanent_page_offsets(&storage_backend), [1]);
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 3, 4]);
    let segment_headers = (1..=48).map(segment_header).collect::<Vec<_>>();
    assert_eq!(
        write_segment_headers(&mut storage_backend_adapter, segment_headers.clone()),
        WriteLocation {
            page_offset: 9,
            num_pages: 2,
        }
    );
    drop(storage_backend_adapter);

    let (_storage_backend_adapter, storage_items) = open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, [(9, segment_headers)]);
}

#[test]
fn commit_of_another_permanent_storage_item_ends_both_logs() {
    // The commit of chain parameters `A` is lost, so `A` is not committed and chain parameters `B`
    // are written in their place after reopening, between segment headers 0 and 1. The write of
    // `B` is lost, while their commit in page group 2 and segment header 1 reach the pages. The
    // commit takes `A`, which is not the permanent storage item it links to, so both logs end in
    // front of them and page group 2 is free. Chain parameters `D` are written in place of `A`
    // after reopening again.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    drop(storage_backend_adapter);
    assert_eq!(permanent_page_offsets(&storage_backend), [1]);

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 2,
            num_pages: 1,
        }
    );
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_items, single_segment_headers(&[(6, 0)]));
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 3, 4]);
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 2,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2]);
}

#[test]
fn commit_of_a_permanent_storage_item_in_a_lost_page_group_ends_both_logs() {
    // Chain parameters `A` follow the first chain parameters. The write of page group 2 with its
    // header and chain parameters `B` is lost, while the commit of `B` in page group 3 reaches the
    // pages. The commit takes nothing, so both logs end in front of it, and page groups 2 and 3 are
    // free (`H` is the page group header, `C` is a commit, `N` is the next page group entry):
    //
    // page group 0: H, first chain parameters, A, N
    // page group 1: H, C (first chain parameters), C (A), N
    // page group 3: H, C (B)
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent);
    // Page group 2 is written after the permanent next page group entry
    storage_backend.fail_write(1, Fault::Tear { num_pages: 0 });
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    assert_eq!(storage_backend_adapter.free_page_groups, [2, 3, 4]);
    assert_eq!(
        write_one_page_storage_item(&mut storage_backend_adapter, PageGroupKind::Permanent),
        WriteLocation {
            page_offset: 9,
            num_pages: 1,
        }
    );
    drop(storage_backend_adapter);

    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2, 9]);
}

#[test]
fn commit_left_pending_by_a_dropped_future_is_written_first() {
    // The write of chain parameters is held back, and the future that writes them is dropped before
    // their commit is submitted: either while waiting for the chain parameters to be written
    // without write buffer entries, or while waiting for the only write buffer entry, which the
    // chain parameters occupy. The commit is written before segment header 0, which goes into page
    // group 2.
    for write_buffer_size in [0, 1] {
        let page_group_size = NonZeroU32::new(4).unwrap();
        let storage_backend =
            MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
        let (mut storage_backend_adapter, _storage_items) =
            open_storage_backend_adapter_with_write_buffer_size(
                &storage_backend,
                write_buffer_size,
            );
        storage_backend.hold_writes();
        assert!(
            storage_backend_adapter
                .write_storage_item(StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS))
                .now_or_never()
                .is_none(),
            "Write buffer size {write_buffer_size}"
        );
        storage_backend.release_writes();
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        drop(storage_backend_adapter);

        let (_storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(9, 0)]),
            "Write buffer size {write_buffer_size}"
        );
        assert_eq!(
            permanent_page_offsets(&storage_backend),
            [1, 2],
            "Write buffer size {write_buffer_size}"
        );
    }
}
