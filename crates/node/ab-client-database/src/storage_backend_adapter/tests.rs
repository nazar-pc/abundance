use crate::page_group::PageGroupKind;
use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{
    DatabaseId, DatabaseParameters, StorageItemPageGroupHeader,
};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::commit::StorageItemTemporaryCommit;
use crate::page_group::temporary::page_group_header::StorageItemTemporaryPageGroupHeader;
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages};
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::log_stream::LogStream;
use crate::storage_backend_adapter::{
    DATABASE_VERSION, StorageBackendAdapter, WriteLocation, read_database_parameters,
};
use crate::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemError,
    StorageItemLayout, StorageItemLink,
};
use crate::test_utils::{
    CHAIN_PARAMETERS, Fault, HugeStorageBackend, MemoryStorageBackend, database_options,
    genesis_block_builder, open_database, open_database_with_options, segment_header,
};
use crate::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatOptions, ClientDatabaseOptions,
    PageGroupSizeError,
};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::segments::SegmentHeader;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use futures::executor::block_on;
use std::collections::VecDeque;
use std::num::{NonZeroU8, NonZeroU32, NonZeroU64};
use std::ops::Range;
use std::pin::pin;
use std::task::{Context, Waker};
use std::{assert_matches, io};
use triomphe::Arc;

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
    container
        .write_pages_to_buffer(
            StorageItemLayout::new(&container.storage_item).unwrap(),
            None::<&StorageItemContainer<SI>>,
            previous_link,
            SessionValue::random().unwrap(),
            &mut pages,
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

/// Temporary page group header at `page_offset` with the link to the storage item in front of it,
/// `None` if it is not one
fn read_temporary_page_group_header(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
) -> Option<(
    StorageItemContainer<StorageItemTemporaryPageGroupHeader>,
    StorageItemLink,
)> {
    let (result, page) = block_on(storage_backend.read(OwnedPages::EMPTY, 1, page_offset)).unwrap();
    result.unwrap();
    let storage_item = EncodedStorageItem::read_from_pages(&page.into_shared()).unwrap();
    let previous_link = storage_item.previous_link;
    let StorageItemContainer {
        sequence_number,
        storage_item: StorageItemTemporary::PageGroupHeader(page_group_header),
    } = storage_item.decode().ok()?
    else {
        return None;
    };

    Some((
        StorageItemContainer {
            sequence_number,
            storage_item: page_group_header,
        },
        previous_link,
    ))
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

/// Replace the page group header of `page_group_kind` at `page_offset` with the one `modify` makes
/// of it, keeping the link to the storage item in front of it and what a temporary page group
/// header records
fn modify_page_group_header<Modify>(
    storage_backend: &MemoryStorageBackend,
    page_offset: u32,
    page_group_kind: PageGroupKind,
    modify: Modify,
) where
    Modify: FnOnce(&mut StorageItemContainer<StorageItemPageGroupHeader>),
{
    match page_group_kind {
        PageGroupKind::Permanent => {
            let (mut container, previous_link) =
                read_page_group_header(storage_backend, page_offset);
            modify(&mut container);
            write_storage_item_at(
                storage_backend,
                page_offset,
                container.sequence_number,
                StorageItemPermanent::PageGroupHeader(container.storage_item),
                previous_link,
            );
        }
        PageGroupKind::Temporary => {
            let (temporary_container, previous_link) =
                read_temporary_page_group_header(storage_backend, page_offset).unwrap();
            let mut temporary_page_group_header = temporary_container.storage_item;
            let mut container = StorageItemContainer {
                sequence_number: temporary_container.sequence_number,
                storage_item: temporary_page_group_header.page_group_header,
            };
            modify(&mut container);
            temporary_page_group_header.page_group_header = container.storage_item;
            write_storage_item_at(
                storage_backend,
                page_offset,
                container.sequence_number,
                StorageItemTemporary::PageGroupHeader(temporary_page_group_header),
                previous_link,
            );
        }
    }
}

#[test]
fn open_rejects_page_group_size_larger_than_storage_backend() {
    // As if the page group header was corrupted or written for a different storage backend
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(2 * page_group_size.get(), page_group_size);
    let num_pages = storage_backend.num_pages();
    modify_page_group_header(&storage_backend, 0, PageGroupKind::Permanent, |container| {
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
        modify_page_group_header(&storage_backend, 0, PageGroupKind::Permanent, |container| {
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
            modify_page_group_header(storage_backend, 0, PageGroupKind::Permanent, |container| {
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
            StorageItemTemporary::PageGroupHeader(StorageItemTemporaryPageGroupHeader::new(
                temporary_header,
                StorageItemLink::NONE,
                None,
            )),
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
            shard_confirmation_depth: BlockNumber::ONE,
            retarget_interval: BlockNumber::ONE,
            entropy_injection_interval: BlockNumber::ONE,
            entropy_injection_lookback_depth: NonZeroU8::MIN,
            shard_rotation_interval: BlockNumber::ONE,
            shard_rotation_delay: BlockNumber::ONE,
            retained_segments: NonZeroU64::MIN,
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
                ReplayedStorageItem::Start => {
                    has_chain_parameters = false;
                    storage_items.clear();
                }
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
            let (container, _previous_link) = read_temporary_page_group_header(
                &storage_backend_adapter.storage_backend,
                storage_backend_adapter.database_parameters.page_group_size,
            )
            .unwrap();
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
fn next_page_group_entry_that_names_a_page_group_of_the_logs_ends_the_log_in_front_of_it() {
    // A next page group entry of the temporary log names page group 0 of the permanent log or page
    // group 1 of its own. The page group header there doesn't continue the log, so the log ends in
    // front of the next page group entry, and the next storage item is written in its place.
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

        let (mut storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(storage_items, [], "Page group {page_group_index}");
        assert_eq!(
            reusable_free_page_groups(&storage_backend_adapter),
            [2],
            "Page group {page_group_index}"
        );
        write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
        drop(storage_backend_adapter);

        let (_storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(6, 0)]),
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
    assert!(reusable_free_page_groups(&storage_backend_adapter).is_empty());
}

#[test]
fn page_group_header_that_does_not_continue_the_log_or_is_foreign_ends_the_log() {
    // The header of page group 2, which the log continues in, gets a different sequence number,
    // database ID, database version, page group size or page group kind, as if it was left there
    // by another database. The page group header still links to the next page group entry, but
    // page group 2 doesn't enter the log, which ends in front of the next page group entry. Page
    // group 2 is free and goes first, so writing continues with a new next page group entry that
    // names it and a new page group header there.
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
            read_temporary_page_group_header(&storage_backend, page_offset).unwrap();
        modify_page_group_header(
            &storage_backend,
            page_offset,
            PageGroupKind::Temporary,
            modify,
        );

        let (mut storage_backend_adapter, storage_items) =
            open_storage_backend_adapter(&storage_backend);
        assert_eq!(
            storage_items,
            single_segment_headers(&[(6, 0)]),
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

        // A new header was written, which only differs in its nonce
        let (container, _previous_link) =
            read_temporary_page_group_header(&storage_backend, page_offset).unwrap();
        assert_eq!(
            container.sequence_number, expected_container.sequence_number,
            "Modification {index}"
        );
        let mut temporary_page_group_header = container.storage_item;
        temporary_page_group_header.page_group_header.nonce =
            expected_container.storage_item.page_group_header.nonce;
        assert_eq!(
            temporary_page_group_header, expected_container.storage_item,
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
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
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
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
}

#[test]
fn log_starts_with_its_first_page_group() {
    // The write of page group 1 with its header and the commit of the chain parameters is lost, so
    // page group 2 can't continue the log, even though its storage items reached the pages. Page
    // groups 2 and 3 are reused after page group 4, in the order of the sequence numbers of their
    // temporary page group headers.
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
            reusable_free_page_groups(&storage_backend_adapter),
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
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [2, 4]);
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
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [4]);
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
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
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

/// Write a block storage item with empty contents, which the storage backend adapter doesn't
/// decode, and return its write location
fn write_block(
    storage_backend_adapter: &mut StorageBackendAdapter<MemoryStorageBackend>,
) -> WriteLocation {
    block_on(
        storage_backend_adapter.write_storage_item(StorageItemTemporary::Block(
            StorageItemTemporaryBlock {
                header: SharedAlignedBuffer::EMPTY,
                body: SharedAlignedBuffer::EMPTY,
                mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
                system_contract_states: [].into_iter().collect(),
            },
        )),
    )
    .unwrap()
}

/// Indices of free page groups of `storage_backend_adapter` that can be reused now
fn reusable_free_page_groups(
    storage_backend_adapter: &StorageBackendAdapter<MemoryStorageBackend>,
) -> VecDeque<u32> {
    storage_backend_adapter
        .free_page_groups
        .iter()
        .filter(|&&(freed_at_submission_index, _page_group_index)| {
            !storage_backend_adapter.is_write_before_in_flight(freed_at_submission_index)
        })
        .map(|&(_freed_at_submission_index, page_group_index)| page_group_index)
        .collect()
}

/// Indices of free page groups of `storage_backend_adapter` that wait for writes in flight
fn waiting_free_page_groups(
    storage_backend_adapter: &StorageBackendAdapter<MemoryStorageBackend>,
) -> VecDeque<u32> {
    storage_backend_adapter
        .free_page_groups
        .iter()
        .filter(|&&(freed_at_submission_index, _page_group_index)| {
            storage_backend_adapter.is_write_before_in_flight(freed_at_submission_index)
        })
        .map(|&(_freed_at_submission_index, page_group_index)| page_group_index)
        .collect()
}

/// Write segment headers 0 to 4, block `W`, segment header 5, block `Y` and segment header 6 into
/// a storage backend with 9 page groups of 5 pages, making `Y` the base block once it is written.
/// With `lost_write`, the write at that index (counted from segment header 0) is lost while later
/// ones reach the pages. Writes are (`H` is the page group header, `C` is the commit of the chain
/// parameters, `N` is the next page group entry, `sN` is segment header `N`, the number in
/// parentheses is the index of the write):
///
/// page group 1: H, C, s0 (0), s1 (1), N (2)
/// page group 2: H, s2 (3), s3 (4), s4 (5), N (6)
/// page group 3: H, W (7), s5 (8), Y (9), N (10)
/// page group 4: H (records `Y` as the base block, frees page groups 1 and 2), s6 (11)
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
    for local_segment_index in 0..5 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    write_block(&mut storage_backend_adapter);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(5)]);
    let y_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter.set_base(y_location.page_offset);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(6)]);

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
    let storage_backend_adapter = block_on(StorageBackendAdapter::open(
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
    // page group 6: with the sequence number of the one of page group 3, which the temporary log
    //               starts after, so it is left over from a log cut off by a crash and reused like
    //               page groups that were never used
    // page group 8: with a sequence number between the ones of page groups 1 and 2, so it is
    //               reused between them
    let (storage_backend, _free_page_groups) = write_with_base(None);
    let database_parameters = block_on(read_database_parameters(&storage_backend)).unwrap();
    let (page_group_1_header, _previous_link) =
        read_temporary_page_group_header(&storage_backend, 5).unwrap();
    let (page_group_3_header, _previous_link) =
        read_temporary_page_group_header(&storage_backend, 15).unwrap();
    for (page_group_index, database_id, sequence_number) in [
        (5, DatabaseId::new([1; _]), 1),
        (
            6,
            database_parameters.database_id,
            page_group_3_header.sequence_number,
        ),
        (
            8,
            database_parameters.database_id,
            page_group_1_header.sequence_number + 1,
        ),
    ] {
        write_storage_item_at(
            &storage_backend,
            page_group_index * 5,
            sequence_number,
            StorageItemTemporary::PageGroupHeader(StorageItemTemporaryPageGroupHeader::new(
                StorageItemPageGroupHeader::new(
                    DatabaseParameters {
                        database_id,
                        ..database_parameters
                    },
                    PageGroupKind::Temporary,
                )
                .unwrap(),
                StorageItemLink::NONE,
                None,
            )),
            StorageItemLink::NONE,
        );
    }

    let (_page_offsets, free_page_groups, _num_tries) =
        replay_temporary_page_offsets(&storage_backend);
    assert_eq!(free_page_groups, [5, 6, 7, 1, 8, 2]);
}

#[test]
fn page_groups_are_freed_once_a_temporary_page_group_header_records_the_base_block() {
    // Writes in a storage backend with 6 page groups of 4 pages (`H` is the page group header, `C`
    // is the commit of the chain parameters, `N` is the next page group entry, `P` is a permanent
    // storage item without a commit, `sN` is segment header `N`):
    //
    // page group 0: H, chain parameters, P, N
    // page group 1: H, C, s0, N
    // page group 2: H, Y, s1, N
    // page group 3: H, P
    // page group 4: H (records `Y` as the base block), s2
    //
    // `Y` becomes the base block once it is written. Page group 1 in front of it is not freed then,
    // nor with the permanent page group header of page group 3, only with the temporary page group
    // header of page group 4.
    let page_group_size = NonZeroU32::new(4).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(6 * page_group_size.get(), page_group_size);
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter(&storage_backend);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    let y_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter.set_base(y_location.page_offset);
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [3, 4, 5]
    );
    for _ in 0..2 {
        block_on(
            storage_backend_adapter
                .write_entry(StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS)),
        )
        .unwrap();
    }
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [4, 5]);
    for local_segment_index in 1..=2 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    assert_eq!(reusable_free_page_groups(&storage_backend_adapter), [5, 1]);
}

#[test]
fn freed_page_groups_become_reusable_in_order_once_writes_in_front_of_them_finished() {
    // Writes in a storage backend with 5 page groups of 3 pages (`H` is the page group header, `C`
    // is the commit of the chain parameters, `N` is the next page group entry, `sN` is segment
    // header `N`, the number in parentheses is the index of the write):
    //
    // page group 1: H, C, N (0)
    // page group 2: H, s0 (1, held), N (2)
    // page group 3: H, Y (3), N (4)
    // page group 4: H (records `Y` as the base block, frees page groups 1 and 2), s1 (5), N (6)
    // page group 1: H, s2 (7), N (8)
    // page group 2: H, s3 (9)
    //
    // Page groups 1 and 2 become reusable only once the held write in front of the temporary page
    // group header that freed them finished, in the order they were freed. No other page group is
    // free, so writing segment header 2 waits for that.
    let page_group_size = NonZeroU32::new(3).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    // More write buffer entries than writes, so no write has to finish before the next one
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 16);
    storage_backend.fail_write(1, Fault::Hold);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    let y_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter.set_base(y_location.page_offset);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    assert!(reusable_free_page_groups(&storage_backend_adapter).is_empty());
    assert_eq!(waiting_free_page_groups(&storage_backend_adapter), [1, 2]);

    {
        let mut write = pin!(storage_backend_adapter.write_storage_item(
            StorageItemTemporary::SegmentHeaders(StorageItemSlice {
                entries: vec![segment_header(2)],
            })
        ));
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
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(3)]);

    let (page_offsets, _free_page_groups, _num_tries) =
        replay_temporary_page_offsets(&storage_backend);
    assert_eq!(page_offsets, [10, 13, 4, 7]);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn page_group_freed_in_front_of_a_lost_write_is_not_reused() {
    // Writes in a storage backend with 5 page groups of 5 pages (`H` is the page group header, `C`
    // is the commit of the chain parameters, `N` is the next page group entry, `sN` is segment
    // header `N`, the number in parentheses is the index of the write):
    //
    // page group 1: H, C, Y0 (0), s0 (1), N (2)
    // page group 2: H (records `Y0` as the base block), s1 (3), Y1 (4), s2 (5, held), N (6)
    // page group 3: H (records `Y1` as the base block, frees page group 1), s3 (7), s4 (8), s5 (9),
    //               N (10)
    // page group 4: H, s6 (11), s7 (12), s8 (13), then N (14) for s9 waits
    //
    // Page group 4 is free from the start, so the log moves on to it without waiting. Page group 1
    // waits for s2 to finish, so the log waits for s2 before it reuses page group 1. s2 is then
    // lost, so the temporary log doesn't reach the temporary page group header of page group 3 and
    // starts at `Y0` in page group 1, as recorded in the temporary page group header of page group
    // 2.
    let page_group_size = NonZeroU32::new(5).unwrap();
    let storage_backend =
        MemoryStorageBackend::with_size(5 * page_group_size.get(), page_group_size);
    // More write buffer entries than writes, so no write has to finish before the next one
    let (mut storage_backend_adapter, _storage_items) =
        open_storage_backend_adapter_with_write_buffer_size(&storage_backend, 16);
    storage_backend.fail_write(5, Fault::Hold);
    let y0_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter.set_base(y0_location.page_offset);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(0)]);
    write_segment_headers(&mut storage_backend_adapter, vec![segment_header(1)]);
    let y1_location = write_block(&mut storage_backend_adapter);
    storage_backend_adapter.set_base(y1_location.page_offset);
    for local_segment_index in 2..=5 {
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
            storage_backend_adapter.write_storage_item(StorageItemTemporary::SegmentHeaders(
                StorageItemSlice {
                    entries: vec![segment_header(6)],
                }
            ))
        )
        .poll(&mut context)
        .is_ready()
    );
    assert_eq!(
        storage_backend_adapter.log_ends[PageGroupKind::Temporary].page_group_index,
        4
    );
    for local_segment_index in 7..=8 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    assert!(
        pin!(
            storage_backend_adapter.write_storage_item(StorageItemTemporary::SegmentHeaders(
                StorageItemSlice {
                    entries: vec![segment_header(9)],
                }
            ))
        )
        .poll(&mut context)
        .is_pending()
    );
    storage_backend.fail_held_writes();
    drop(storage_backend_adapter);

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (vec![7, 8, 11, 12], VecDeque::from([3, 4]), 3)
    );
}

#[test]
fn newest_temporary_page_group_header_the_log_does_not_reach_is_skipped() {
    // The write of segment header 5 is lost, so the log doesn't reach the temporary page group
    // header of page group 4. The one of page group 3 is the next one, it records no base block,
    // so the log starts in the first temporary page group. Page group 4 is left over from a log cut
    // off by a crash.
    let (storage_backend, _free_page_groups) = write_with_base(Some(8));

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (
            vec![7, 8, 11, 12, 13, 16],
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
    let mut storage_backend_adapter = block_on(StorageBackendAdapter::open(
        0,
        |_storage_item| Ok(()),
        storage_backend.clone(),
    ))
    .unwrap();
    for local_segment_index in 7..=9 {
        write_segment_headers(
            &mut storage_backend_adapter,
            vec![segment_header(local_segment_index)],
        );
    }
    drop(storage_backend_adapter);
    let (page_group_5_header, _previous_link) =
        read_temporary_page_group_header(&storage_backend, 25).unwrap();
    write_storage_item_at(
        &storage_backend,
        25,
        page_group_5_header.sequence_number + 1,
        StorageItemTemporary::PageGroupHeader(page_group_5_header.storage_item),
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
    // group 5 gets a temporary page group header with the sequence number of the one of page group
    // 4 that records a base block in page group 4. So page group 4 was reused since, and the
    // temporary log can't start there. The temporary page group header of page group 5 is skipped
    // without replaying anything, only the ones of page groups 4 and 3 are tried.
    let (storage_backend, _free_page_groups) = write_with_base(Some(8));
    let (page_group_4_header, _previous_link) =
        read_temporary_page_group_header(&storage_backend, 20).unwrap();
    write_storage_item_at(
        &storage_backend,
        25,
        page_group_4_header.sequence_number,
        StorageItemTemporary::PageGroupHeader(StorageItemTemporaryPageGroupHeader::new(
            page_group_4_header.storage_item.page_group_header,
            StorageItemLink::NONE,
            Some(21),
        )),
        StorageItemLink::NONE,
    );

    assert_eq!(
        replay_temporary_page_offsets(&storage_backend),
        (
            vec![7, 8, 11, 12, 13, 16],
            VecDeque::from([4, 5, 6, 7, 8]),
            2
        )
    );
}

#[test]
fn database_whose_temporary_log_can_not_start_anywhere_starts_empty() {
    // The write of segment header 5 is lost and the temporary page group header of page group 1 is
    // corrupted, as if page group 1 was reused before the writes in front of the temporary page
    // group header that freed it reached the disk. No temporary page group header is where the log
    // can start, so both logs start empty, the chain parameters are written again, and the
    // sequence numbers of the temporary log continue above all temporary page group headers, whose
    // page groups then go to free page groups in the order of their sequence numbers. Storage items
    // left after the end of the new log don't continue it.
    let (storage_backend, _free_page_groups) = write_with_base(Some(8));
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
        (vec![7], VecDeque::from([5, 6, 7, 8, 2, 3, 4]), 1)
    );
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
    let num_writes = storage_backend.writes().len();
    let result = block_on(storage_backend_adapter.write_storage_item(
        StorageItemTemporary::SegmentHeaders(StorageItemSlice {
            entries: vec![segment_header(3)],
        }),
    ));
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(storage_backend.writes().len(), num_writes);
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
    let database_parameters = block_on(read_database_parameters(storage_backend)).unwrap();
    let mut permanent_log_stream = block_on(LogStream::<_, StorageItemPermanent>::new(
        storage_backend,
        database_parameters,
        PageGroupKind::Permanent.first_page_group_index(),
        0,
    ))
    .unwrap();
    let mut permanent_links = Vec::new();
    while let Some((_arg, link)) = block_on(permanent_log_stream.next()).unwrap() {
        permanent_links.push(link);
    }
    let (first_page_group_header, _previous_link) = read_temporary_page_group_header(
        storage_backend,
        PageGroupKind::Temporary.first_page_group_index() * database_parameters.page_group_size,
    )
    .unwrap();
    let mut temporary_log_stream = block_on(LogStream::<_, StorageItemTemporary>::new(
        storage_backend,
        database_parameters,
        PageGroupKind::Temporary.first_page_group_index(),
        first_page_group_header.sequence_number,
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
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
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
    assert_eq!(
        reusable_free_page_groups(&storage_backend_adapter),
        [2, 3, 4]
    );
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
    drop(storage_backend_adapter);

    assert_eq!(permanent_page_offsets(&storage_backend), [1, 2, 9]);
}
