pub(crate) mod block;
pub(crate) mod commit;
pub(crate) mod shard_max_local_segment_indices;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::commit::StorageItemTemporaryCommit;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::storage_backend_adapter::PageGroupKind;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{
    StorageItem, StorageItemError, UniqueStorageItem,
};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};

#[derive(Debug, Copy, Clone)]
#[repr(u8)]
pub(super) enum StorageItemTemporaryVariant {
    PageGroupHeader = 0,
    Block = 1,
    SegmentHeaders = 2,
    SuperSegmentHeaders = 3,
    ShardMaxLocalSegmentIndices = 4,
    Commit = u8::MAX - 1,
    NextPageGroup = u8::MAX,
}

const impl TryFrom<u8> for StorageItemTemporaryVariant {
    type Error = StorageItemError;

    #[inline(always)]
    fn try_from(variant: u8) -> Result<Self, Self::Error> {
        // An expression like `u8::MAX - 1` is not a pattern
        const COMMIT: u8 = StorageItemTemporaryVariant::Commit as u8;

        Ok(match variant {
            0 => Self::PageGroupHeader,
            1 => Self::Block,
            2 => Self::SegmentHeaders,
            3 => Self::SuperSegmentHeaders,
            4 => Self::ShardMaxLocalSegmentIndices,
            COMMIT => Self::Commit,
            u8::MAX => Self::NextPageGroup,
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

/// Storage items of temporary page groups.
///
/// They are freed with their page group once they are outdated, segment headers are only stored
/// here until there are enough of them for permanent page groups.
#[derive(Debug)]
pub(crate) enum StorageItemTemporary {
    PageGroupHeader(StorageItemPageGroupHeader),
    Block(StorageItemTemporaryBlock),
    SegmentHeaders(StorageItemSlice<SegmentHeader>),
    SuperSegmentHeaders(StorageItemSlice<SuperSegmentHeader>),
    ShardMaxLocalSegmentIndices(StorageItemSlice<ShardMaxLocalSegmentIndex>),
    Commit(StorageItemTemporaryCommit),
    NextPageGroup(StorageItemNextPageGroup),
}

impl StorageItem for StorageItemTemporary {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        let variant = match self {
            Self::PageGroupHeader(page_group_header) => {
                page_group_header.write_fields(writer)?;
                StorageItemTemporaryVariant::PageGroupHeader
            }
            Self::Block(block) => {
                block.write_fields(writer)?;
                StorageItemTemporaryVariant::Block
            }
            Self::SegmentHeaders(segment_headers) => {
                segment_headers.write_fields(writer)?;
                StorageItemTemporaryVariant::SegmentHeaders
            }
            Self::SuperSegmentHeaders(super_segment_headers) => {
                super_segment_headers.write_fields(writer)?;
                StorageItemTemporaryVariant::SuperSegmentHeaders
            }
            Self::ShardMaxLocalSegmentIndices(shard_max_local_segment_indices) => {
                shard_max_local_segment_indices.write_fields(writer)?;
                StorageItemTemporaryVariant::ShardMaxLocalSegmentIndices
            }
            Self::Commit(commit) => {
                commit.write_fields(writer)?;
                StorageItemTemporaryVariant::Commit
            }
            Self::NextPageGroup(next_page_group) => {
                next_page_group.write_fields(writer)?;
                StorageItemTemporaryVariant::NextPageGroup
            }
        };

        Ok(variant as u8)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        let variant = StorageItemTemporaryVariant::try_from(variant)?;

        Ok(match variant {
            StorageItemTemporaryVariant::PageGroupHeader => {
                Self::PageGroupHeader(StorageItemPageGroupHeader::read_fields(reader)?)
            }
            StorageItemTemporaryVariant::Block => {
                Self::Block(StorageItemTemporaryBlock::read_fields(reader)?)
            }
            StorageItemTemporaryVariant::SegmentHeaders => {
                Self::SegmentHeaders(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemTemporaryVariant::SuperSegmentHeaders => {
                Self::SuperSegmentHeaders(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemTemporaryVariant::ShardMaxLocalSegmentIndices => {
                Self::ShardMaxLocalSegmentIndices(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemTemporaryVariant::Commit => {
                Self::Commit(StorageItemTemporaryCommit::read_fields(reader)?)
            }
            StorageItemTemporaryVariant::NextPageGroup => {
                Self::NextPageGroup(StorageItemNextPageGroup::read_fields(reader)?)
            }
        })
    }
}

impl UniqueStorageItem for StorageItemTemporary {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Temporary;

    #[inline(always)]
    fn from_page_group_header(page_group_header: StorageItemPageGroupHeader) -> Self {
        Self::PageGroupHeader(page_group_header)
    }

    #[inline(always)]
    fn from_next_page_group(next_page_group: StorageItemNextPageGroup) -> Self {
        Self::NextPageGroup(next_page_group)
    }

    #[inline(always)]
    fn as_page_group_header(&self) -> Option<&StorageItemPageGroupHeader> {
        if let Self::PageGroupHeader(page_group_header) = self {
            Some(page_group_header)
        } else {
            None
        }
    }

    #[inline(always)]
    fn as_next_page_group(&self) -> Option<&StorageItemNextPageGroup> {
        if let Self::NextPageGroup(next_page_group) = self {
            Some(next_page_group)
        } else {
            None
        }
    }

    #[inline(always)]
    fn is_commit(&self) -> bool {
        matches!(self, Self::Commit(_))
    }
}
