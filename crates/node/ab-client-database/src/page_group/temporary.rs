pub(crate) mod block;
pub(crate) mod segments;
pub(crate) mod shard_max_local_segment_indices;

use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::page_group::{PageGroupKind, StorageItemVariant, UniqueStorageItem};
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields};
use crate::storage_item::{StorageItem, StorageItemError};

/// Storage items of temporary page groups, which are freed once outdated
#[derive(Debug)]
pub(crate) enum StorageItemTemporary {
    Block(StorageItemTemporaryBlock),
    Segments(StorageItemTemporarySegments),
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
            Self::Segments(segments) => {
                segments.write_fields(writer)?;
                StorageItemVariant::Segments
            }
        };

        Ok(u8::from(variant))
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(match StorageItemVariant::try_from(variant)? {
            StorageItemVariant::Block => {
                Self::Block(StorageItemTemporaryBlock::read_fields(reader)?)
            }
            StorageItemVariant::Segments => {
                Self::Segments(StorageItemTemporarySegments::read_fields(reader)?)
            }
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

impl UniqueStorageItem for StorageItemTemporary {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Temporary;
}
