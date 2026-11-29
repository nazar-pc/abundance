pub(crate) mod block;
pub(crate) mod shard_max_local_segment_indices;
pub(crate) mod slice;

use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::temporary::slice::StorageItemTemporarySlice;
use crate::storage_backend_adapter::PageGroupKind;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{
    StorageItem, StorageItemError, UniqueStorageItem,
};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use ab_io_type::trivial_type::TrivialType;

#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(u8)]
enum StorageItemBlockVariant {
    Block = 0,
    SegmentHeaders = 1,
    SuperSegmentHeaders = 2,
    ShardMaxLocalSegmentIndices = 3,
}

/// Storage items of temporary page groups.
///
/// They are freed with their page group once they are outdated, segment headers are only stored
/// here until there are enough of them for permanent page groups.
#[derive(Debug)]
pub(crate) enum StorageItemTemporary {
    Block(StorageItemTemporaryBlock),
    SegmentHeaders(StorageItemTemporarySlice<SegmentHeader>),
    SuperSegmentHeaders(StorageItemTemporarySlice<SuperSegmentHeader>),
    ShardMaxLocalSegmentIndices(StorageItemTemporarySlice<ShardMaxLocalSegmentIndex>),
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
                StorageItemBlockVariant::Block
            }
            Self::SegmentHeaders(segment_headers) => {
                segment_headers.write_fields(writer)?;
                StorageItemBlockVariant::SegmentHeaders
            }
            Self::SuperSegmentHeaders(super_segment_headers) => {
                super_segment_headers.write_fields(writer)?;
                StorageItemBlockVariant::SuperSegmentHeaders
            }
            Self::ShardMaxLocalSegmentIndices(shard_max_local_segment_indices) => {
                shard_max_local_segment_indices.write_fields(writer)?;
                StorageItemBlockVariant::ShardMaxLocalSegmentIndices
            }
        };

        Ok(variant as u8)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        let variant = StorageItemBlockVariant::try_from_bytes_exact(&[variant])
            .copied()
            .ok_or(StorageItemError::UnknownStorageItemVariant(variant))?;

        Ok(match variant {
            StorageItemBlockVariant::Block => {
                Self::Block(StorageItemTemporaryBlock::read_fields(reader)?)
            }
            StorageItemBlockVariant::SegmentHeaders => {
                Self::SegmentHeaders(StorageItemTemporarySlice::read_fields(reader)?)
            }
            StorageItemBlockVariant::SuperSegmentHeaders => {
                Self::SuperSegmentHeaders(StorageItemTemporarySlice::read_fields(reader)?)
            }
            StorageItemBlockVariant::ShardMaxLocalSegmentIndices => {
                Self::ShardMaxLocalSegmentIndices(StorageItemTemporarySlice::read_fields(reader)?)
            }
        })
    }
}

impl UniqueStorageItem for StorageItemTemporary {
    #[inline(always)]
    fn page_group_kind() -> PageGroupKind {
        PageGroupKind::Temporary
    }
}
