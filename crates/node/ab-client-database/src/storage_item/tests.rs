use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{
    DatabaseId, DatabaseParameters, LogStarts, StorageItemPageGroupHeader,
};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::{PageGroupKind, StorageItemVariant};
use crate::storage_backend::{OwnedPages, SharedPages};
use crate::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemError,
    StorageItemLayout, StorageItemLink, StorageItemPrefix,
};
use crate::test_utils::{segment_header, storage_item_with_fields, super_segment_header};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_client_api::ContractSlotState;
use ab_core_primitives::address::Address;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentHeader};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use cast_as::CastFrom;
use std::assert_matches;
use std::mem::offset_of;
use triomphe::Arc;

#[test]
fn read_of_truncated_storage_item_needs_more_bytes() {
    // Enough segment headers to not fit into the first page
    let num_segment_headers = usize::cast_from(OwnedPages::ALIGN) / size_of::<SegmentHeader>() + 1;
    let container = StorageItemContainer {
        sequence_number: 0,
        storage_item: StorageItemTemporary::Segments(StorageItemTemporarySegments {
            segment_headers: (0..)
                .map(segment_header)
                .take(num_segment_headers)
                .collect(),
            ..Default::default()
        }),
    };
    let layout = StorageItemLayout::new(&container.storage_item).unwrap();
    let mut pages = OwnedPages::EMPTY;
    container
        .write_pages_to_buffer(
            layout,
            None::<&StorageItemContainer<StorageItemTemporary>>,
            StorageItemLink::NONE,
            StorageItemLink::NONE,
            SessionValue([0; _]),
            &mut pages,
        )
        .unwrap();
    let storage_item_bytes_in_first_page =
        usize::cast_from(OwnedPages::ALIGN) - size_of::<StorageItemPrefix>();

    let (first_page, _rest) = pages.into_shared().split_at(OwnedPages::ALIGN).unwrap();
    let result = StorageItemContainer::<StorageItemTemporary>::read_from_pages(&first_page);
    let Err(StorageItemError::NeedMoreBytes(missing_bytes)) = result else {
        panic!("Unexpected result: {result:?}");
    };
    assert_eq!(
        missing_bytes,
        usize::cast_from(layout.storage_item_size) - storage_item_bytes_in_first_page
    );
}

#[test]
fn write_zeroes_padding_and_writes_session_value() {
    let container = StorageItemContainer {
        sequence_number: 0,
        storage_item: StorageItemTemporary::Segments(StorageItemTemporarySegments {
            segment_headers: vec![segment_header(0)],
            ..Default::default()
        }),
    };
    let layout = StorageItemLayout::new(&container.storage_item).unwrap();
    // A page with garbage in it, so that bytes that are not written can be detected
    let mut page = OwnedPages::from_bytes(&[u8::MAX; usize::cast_from(OwnedPages::ALIGN)]);
    page.truncate(0);

    let session_value = SessionValue([1, 2, 3]);
    container
        .write_to_pages(
            layout,
            StorageItemLink::NONE,
            StorageItemLink::NONE,
            session_value,
            &mut page,
        )
        .unwrap();

    let bytes = page.as_slice();
    assert_eq!(bytes.len(), usize::cast_from(OwnedPages::ALIGN));
    let (prefix, _storage_item_bytes) = StorageItemPrefix::from_bytes(bytes).unwrap();
    assert_eq!(prefix.descriptor.session_value, session_value);
    let padding_after_storage_item =
        &bytes[size_of::<StorageItemPrefix>() + usize::cast_from(layout.storage_item_size)..];
    assert!(!padding_after_storage_item.is_empty());
    assert!(padding_after_storage_item.iter().all(|&byte| byte == 0));
}

/// Read `bytes` as a temporary storage item
fn read_from_bytes(
    bytes: &[u8],
) -> Result<(StorageItemContainer<StorageItemTemporary>, u32), StorageItemError> {
    StorageItemContainer::read_from_pages(&SharedPages::from_bytes(bytes))
}

#[test]
fn read_of_corrupted_storage_item_fails() {
    let container = StorageItemContainer {
        sequence_number: 1,
        storage_item: StorageItemTemporary::Segments(StorageItemTemporarySegments {
            segment_headers: vec![segment_header(0)],
            ..Default::default()
        }),
    };
    let layout = StorageItemLayout::new(&container.storage_item).unwrap();
    let mut pages = OwnedPages::EMPTY;
    container
        .write_to_pages(
            layout,
            StorageItemLink::NONE,
            StorageItemLink::NONE,
            SessionValue([0; _]),
            &mut pages,
        )
        .unwrap();
    let bytes = pages.as_slice();
    let read_with_flipped_byte = |offset: usize| {
        let mut bytes = bytes.to_vec();
        bytes[offset] ^= u8::MAX;
        read_from_bytes(&bytes)
    };

    // The descriptor checksum covers the whole prefix
    for offset in [
        offset_of!(StorageItemPrefix, descriptor.sequence_number),
        offset_of!(StorageItemPrefix, descriptor.storage_item_size),
        offset_of!(StorageItemPrefix, descriptor.variant),
        offset_of!(StorageItemPrefix, descriptor.session_value),
        offset_of!(StorageItemPrefix, descriptor.storage_item_checksum),
        offset_of!(StorageItemPrefix, descriptor.previous_link),
        offset_of!(StorageItemPrefix, descriptor.committed_link),
        offset_of!(StorageItemPrefix, descriptor_checksum),
        size_of::<StorageItemPrefix>() - 1,
    ] {
        assert_matches!(
            read_with_flipped_byte(offset),
            Err(StorageItemError::DescriptorChecksumMismatch { expected, actual })
                if expected != actual,
            "{offset}"
        );
    }

    // The storage item checksum covers the storage item up to its last byte
    let storage_item_end =
        size_of::<StorageItemPrefix>() + usize::cast_from(layout.storage_item_size);
    let result = read_with_flipped_byte(storage_item_end - 1);
    let Err(StorageItemError::StorageItemChecksumMismatch { expected, actual }) = result else {
        panic!("Unexpected result: {result:?}");
    };
    assert_ne!(expected, actual);
    let (prefix, _storage_item_bytes) = StorageItemPrefix::from_bytes(bytes).unwrap();
    assert_eq!(actual, prefix.descriptor.storage_item_checksum);

    // Padding after the storage item is not read
    let (read_container, num_pages) = read_with_flipped_byte(storage_item_end).unwrap();
    assert_eq!(read_container.sequence_number, 1);
    assert_eq!(num_pages, 1);
}

#[test]
fn storage_item_written_with_another_session_value_has_another_link() {
    let container = StorageItemContainer {
        sequence_number: 1,
        storage_item: StorageItemTemporary::Segments(StorageItemTemporarySegments {
            segment_headers: vec![segment_header(0)],
            ..Default::default()
        }),
    };
    let layout = StorageItemLayout::new(&container.storage_item).unwrap();
    let write = |session_value| {
        let mut pages = OwnedPages::EMPTY;
        let link = container
            .write_to_pages(
                layout,
                StorageItemLink::NONE,
                StorageItemLink::NONE,
                session_value,
                &mut pages,
            )
            .unwrap();
        let storage_item = EncodedStorageItem::read_from_pages(&pages.into_shared()).unwrap();
        assert_eq!(storage_item.link, link);
        link
    };

    assert_eq!(write(SessionValue([1; _])), write(SessionValue([1; _])));
    assert_ne!(write(SessionValue([1; _])), write(SessionValue([2; _])));
}

/// Pages of a storage item that were written at different times, as when the same storage item
/// is written again at the same location after a restart, and only some of its pages reach the disk
#[test]
fn read_of_torn_storage_item_fails() {
    // Enough segment headers to not fit into the first page
    let num_segment_headers = usize::cast_from(OwnedPages::ALIGN) / size_of::<SegmentHeader>() + 1;
    let write = |first_segment_index| {
        let container = StorageItemContainer {
            sequence_number: 1,
            storage_item: StorageItemTemporary::Segments(StorageItemTemporarySegments {
                segment_headers: (first_segment_index..)
                    .map(segment_header)
                    .take(num_segment_headers)
                    .collect(),
                ..Default::default()
            }),
        };
        let mut pages = OwnedPages::EMPTY;
        container
            .write_to_pages(
                StorageItemLayout::new(&container.storage_item).unwrap(),
                StorageItemLink::NONE,
                StorageItemLink::NONE,
                SessionValue([0; _]),
                &mut pages,
            )
            .unwrap();
        pages.as_slice().to_vec()
    };
    let old_bytes = write(0);
    let new_bytes = write(1);
    let page_size = usize::cast_from(OwnedPages::ALIGN);
    assert_eq!(new_bytes.len(), 2 * page_size);

    for (first_page, second_page) in [(&old_bytes, &new_bytes), (&new_bytes, &old_bytes)] {
        let torn_bytes = [&first_page[..page_size], &second_page[page_size..]].concat();
        assert_matches!(
            read_from_bytes(&torn_bytes),
            Err(StorageItemError::StorageItemChecksumMismatch {
                expected: _,
                actual: _
            })
        );
    }
}

#[test]
fn read_of_unknown_storage_item_variant_fails() {
    let storage_item = storage_item_with_fields(&[]);
    // No storage item has this variant
    let not_a_variant = u8::MAX - 1;
    assert_matches!(
        StorageItemVariant::try_from(not_a_variant),
        Err(StorageItemError::UnknownStorageItemVariant(unknown_variant))
            if unknown_variant == not_a_variant
    );

    // Each kind rejects variants of other kinds
    for variant in [
        u8::from(StorageItemVariant::ChainParameters),
        u8::from(StorageItemVariant::NextPageGroup),
        not_a_variant,
    ] {
        let mut reader = FieldsReader::new(&storage_item).unwrap();
        assert_matches!(
            StorageItemPageGroupHeader::read_fields(variant, &mut reader),
            Err(StorageItemError::UnknownStorageItemVariant(unknown_variant))
                if unknown_variant == variant
        );
    }
    for variant in [
        u8::from(StorageItemVariant::PageGroupHeader),
        u8::from(StorageItemVariant::Block),
        not_a_variant,
    ] {
        let mut reader = FieldsReader::new(&storage_item).unwrap();
        assert_matches!(
            StorageItemNextPageGroup::read_fields(variant, &mut reader),
            Err(StorageItemError::UnknownStorageItemVariant(unknown_variant))
                if unknown_variant == variant
        );
    }
    for variant in [
        u8::from(StorageItemVariant::PageGroupHeader),
        u8::from(StorageItemVariant::SuperSegmentHeaders),
        u8::from(StorageItemVariant::NextPageGroup),
        not_a_variant,
    ] {
        let mut reader = FieldsReader::new(&storage_item).unwrap();
        assert_matches!(
            StorageItemTemporary::read_fields(variant, &mut reader),
            Err(StorageItemError::UnknownStorageItemVariant(unknown_variant))
                if unknown_variant == variant
        );
    }
    for variant in [
        u8::from(StorageItemVariant::PageGroupHeader),
        u8::from(StorageItemVariant::Block),
        u8::from(StorageItemVariant::NextPageGroup),
        not_a_variant,
    ] {
        let mut reader = FieldsReader::new(&storage_item).unwrap();
        assert_matches!(
            StorageItemPermanent::read_fields(variant, &mut reader),
            Err(StorageItemError::UnknownStorageItemVariant(unknown_variant))
                if unknown_variant == variant
        );
    }
}

#[test]
fn read_of_invalid_page_group_header_fails() {
    let read = |bytes: &[u8]| {
        let storage_item = storage_item_with_fields(&[bytes]);
        StorageItemPageGroupHeader::read_fields(
            u8::from(StorageItemVariant::PageGroupHeader),
            &mut FieldsReader::new(&storage_item).unwrap(),
        )
    };
    let size = usize::cast_from(StorageItemPageGroupHeader::SIZE);
    let mut bytes = vec![0; size];
    assert_matches!(read(&bytes), Ok(_));

    assert_matches!(
        read(&bytes[..size - 1]),
        Err(StorageItemError::InvalidDataLength { data_type: _, expected, actual })
            if expected == size && actual == size - 1
    );

    // Page group kinds are 0 and 1
    bytes[offset_of!(StorageItemPageGroupHeader, page_group_kind)] = 2;
    assert_matches!(read(&bytes), Err(StorageItemError::InvalidBufferContents));
}

/// Page group header followed by a field that it doesn't have
#[derive(Debug)]
struct PageGroupHeaderWithExtraField(StorageItemPageGroupHeader);

impl StorageItem for PageGroupHeaderWithExtraField {
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        let variant = self.0.write_fields(writer)?;
        writer.write_field(&[])?;

        Ok(variant)
    }

    fn read_fields(_variant: u8, _reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        panic!("Only written in tests");
    }
}

#[test]
fn read_of_storage_item_with_unexpected_fields_fails() {
    let container = StorageItemContainer {
        sequence_number: 0,
        storage_item: PageGroupHeaderWithExtraField(
            StorageItemPageGroupHeader::new(
                DatabaseParameters {
                    database_id: DatabaseId::new([1; _]),
                    database_version: 0,
                    page_group_size: 2,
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
        ),
    };
    let mut pages = OwnedPages::EMPTY;
    container
        .write_to_pages(
            StorageItemLayout::new(&container.storage_item).unwrap(),
            StorageItemLink::NONE,
            StorageItemLink::NONE,
            SessionValue([0; _]),
            &mut pages,
        )
        .unwrap();

    assert_matches!(
        StorageItemContainer::<StorageItemPageGroupHeader>::read_from_pages(&pages.into_shared()),
        Err(StorageItemError::UnexpectedFields { num_fields: 1 })
    );
}

/// Write `storage_item` to pages and read it back, returns it together with the pages
fn round_trip(storage_item: StorageItemTemporary) -> (StorageItemTemporary, SharedPages) {
    let container = StorageItemContainer {
        sequence_number: 1,
        storage_item,
    };
    let layout = StorageItemLayout::new(&container.storage_item).unwrap();
    let previous_link = StorageItemLink([1; _]);
    let committed_link = StorageItemLink([2; _]);
    let mut pages = OwnedPages::EMPTY;
    let link = container
        .write_to_pages(
            layout,
            previous_link,
            committed_link,
            SessionValue([0; _]),
            &mut pages,
        )
        .unwrap();
    let pages = pages.into_shared();
    assert_eq!(pages.len(), layout.num_pages * OwnedPages::ALIGN);

    let read_storage_item = EncodedStorageItem::read_from_pages(&pages).unwrap();
    assert_eq!(read_storage_item.sequence_number, 1);
    assert_eq!(
        (
            read_storage_item.previous_link,
            read_storage_item.committed_link,
            read_storage_item.link
        ),
        (previous_link, committed_link, link)
    );
    assert_eq!(read_storage_item.num_pages, layout.num_pages);

    (read_storage_item.decode().unwrap().storage_item, pages)
}

#[test]
fn temporary_storage_items_are_read_back() {
    for (body_len, contents_lens) in [(0, &[][..]), (33, &[17, 0, 1])] {
        let mut mmr_with_block = BlockMerkleMountainRange::new();
        assert!(mmr_with_block.add_leaf(&[1; _]));
        let block = StorageItemTemporaryBlock {
            best_number: BlockNumber::from(5),
            header: SharedAlignedBuffer::from_bytes(&[2; 17]),
            body: SharedAlignedBuffer::from_bytes(&vec![3; body_len]),
            mmr_with_block: Arc::new(mmr_with_block),
            new_shard_segments_bits: vec![6; body_len / 10],
            system_contract_states: contents_lens
                .iter()
                .zip(0..)
                .map(|(&contents_len, index)| ContractSlotState {
                    owner: Address::from(u128::from(index) * 2),
                    contract: Address::from(u128::from(index) * 2 + 1),
                    contents: SharedAlignedBuffer::from_bytes(&vec![4 + index; contents_len]),
                })
                .collect(),
        };

        let (storage_item, pages) =
            round_trip(StorageItemTemporary::Block(StorageItemTemporaryBlock {
                best_number: block.best_number,
                header: block.header.clone(),
                body: block.body.clone(),
                mmr_with_block: Arc::clone(&block.mmr_with_block),
                new_shard_segments_bits: block.new_shard_segments_bits.clone(),
                system_contract_states: Arc::clone(&block.system_contract_states),
            }));
        let StorageItemTemporary::Block(read_block) = storage_item else {
            panic!("Unexpected storage item: {storage_item:?}");
        };
        // Buffers reference the pages without copying
        let pages_range = pages.as_slice().as_ptr_range();
        let assert_same_buffer = |read_buffer: &SharedAlignedBuffer,
                                  buffer: &SharedAlignedBuffer| {
            assert_eq!(read_buffer.as_slice(), buffer.as_slice());
            if !buffer.is_empty() {
                assert!(pages_range.contains(&read_buffer.as_slice().as_ptr()));
            }
        };
        assert_eq!(read_block.best_number, block.best_number);
        assert_same_buffer(&read_block.header, &block.header);
        assert_same_buffer(&read_block.body, &block.body);
        assert_eq!(
            read_block.mmr_with_block.as_bytes().as_slice(),
            block.mmr_with_block.as_bytes().as_slice()
        );
        assert_eq!(
            read_block.new_shard_segments_bits,
            block.new_shard_segments_bits
        );
        assert_eq!(
            read_block.system_contract_states.len(),
            block.system_contract_states.len()
        );
        for (read_state, state) in read_block
            .system_contract_states
            .iter()
            .zip(block.system_contract_states.iter())
        {
            assert_eq!(
                (read_state.owner, read_state.contract),
                (state.owner, state.contract)
            );
            assert_same_buffer(&read_state.contents, &state.contents);
        }
    }

    // Any of the slices may be empty
    for (num_entries, num_segment_headers, num_super_segment_headers) in
        [(0, 0, 0), (2, 0, 0), (0, 2, 0), (0, 0, 2), (3, 2, 1)]
    {
        let shard_max_local_segment_indices = (0..num_entries)
            .map(|index| ShardMaxLocalSegmentIndex {
                shard_index: ShardIndex::new(u32::try_from(index).unwrap()).unwrap(),
                local_segment_index: Unaligned::from(LocalSegmentIndex::from(index * 3)),
            })
            .collect::<Vec<_>>();
        let segment_headers = (0..num_segment_headers)
            .map(segment_header)
            .collect::<Vec<_>>();
        let super_segment_headers = (0..num_super_segment_headers)
            .map(super_segment_header)
            .collect::<Vec<_>>();
        let (storage_item, _pages) = round_trip(StorageItemTemporary::Segments(
            StorageItemTemporarySegments {
                shard_max_local_segment_indices: shard_max_local_segment_indices.clone(),
                segment_headers: segment_headers.clone(),
                super_segment_headers: super_segment_headers.clone(),
            },
        ));
        let StorageItemTemporary::Segments(read_storage_item) = storage_item else {
            panic!("Unexpected storage item: {storage_item:?}");
        };
        assert_eq!(
            read_storage_item.shard_max_local_segment_indices,
            shard_max_local_segment_indices
        );
        assert_eq!(read_storage_item.segment_headers, segment_headers);
        assert_eq!(
            read_storage_item.super_segment_headers,
            super_segment_headers
        );
    }
}
