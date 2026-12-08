pub(crate) mod block;
pub(crate) mod shard_max_local_segment_indices;

use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::{PageGroupKind, StorageItemVariant, UniqueStorageItem};
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields};
use crate::storage_item::{StorageItem, StorageItemError, StorageItemLink};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};

/// Storage items of temporary page groups, which are freed once outdated
#[derive(Debug)]
pub(crate) enum StorageItemTemporary {
    Block(StorageItemTemporaryBlock),
    /// Segment headers that don't fill a page yet
    SegmentHeaders(StorageItemSlice<SegmentHeader>),
    /// Super segment headers that don't fill a page yet
    SuperSegmentHeaders(StorageItemSlice<SuperSegmentHeader>),
    ShardMaxLocalSegmentIndices(StorageItemSlice<ShardMaxLocalSegmentIndex>),
}

impl StorageItem for StorageItemTemporary {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        let variant = match self {
            Self::Block(block) => {
                block.write_fields(writer)?;
                StorageItemVariant::Block
            }
            Self::SegmentHeaders(segment_headers) => {
                segment_headers.write_fields(writer)?;
                StorageItemVariant::SegmentHeadersAfterPages
            }
            Self::SuperSegmentHeaders(super_segment_headers) => {
                super_segment_headers.write_fields(writer)?;
                StorageItemVariant::SuperSegmentHeadersAfterPages
            }
            Self::ShardMaxLocalSegmentIndices(shard_max_local_segment_indices) => {
                shard_max_local_segment_indices.write_fields(writer)?;
                StorageItemVariant::ShardMaxLocalSegmentIndices
            }
        };

        Ok(variant as u8)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(match StorageItemVariant::try_from(variant)? {
            StorageItemVariant::Block => {
                Self::Block(StorageItemTemporaryBlock::read_fields(reader)?)
            }
            StorageItemVariant::SegmentHeadersAfterPages => {
                Self::SegmentHeaders(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemVariant::SuperSegmentHeadersAfterPages => {
                Self::SuperSegmentHeaders(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemVariant::ShardMaxLocalSegmentIndices => {
                Self::ShardMaxLocalSegmentIndices(StorageItemSlice::read_fields(reader)?)
            }
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

/// Temporary storage item as it is written to the temporary log: with the link to the last
/// permanent storage item written in front of it, which commits permanent storage items up to that
/// one (see the crate documentation)
#[derive(Debug)]
pub(crate) struct StorageItemTemporaryEntry {
    /// Link to the last permanent storage item written in front of the storage item
    pub(crate) committed_link: StorageItemLink,
    pub(crate) storage_item: StorageItemTemporary,
}

impl StorageItem for StorageItemTemporaryEntry {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(&self.committed_link)?;
        self.storage_item.write_fields(writer)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        let committed_link = *reader.read_trivial()?;
        let storage_item = StorageItemTemporary::read_fields(variant, reader)?;

        Ok(Self {
            committed_link,
            storage_item,
        })
    }
}

impl UniqueStorageItem for StorageItemTemporaryEntry {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Temporary;
}
