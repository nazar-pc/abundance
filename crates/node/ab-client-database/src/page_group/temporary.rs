pub(crate) mod block;
pub(crate) mod page_group_header;
pub(crate) mod shard_max_local_segment_indices;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::page_group_header::StorageItemTemporaryPageGroupHeader;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::{PageGroupKind, UniqueStorageItem};
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields};
use crate::storage_item::{StorageItem, StorageItemError, StorageItemLink};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};

#[derive(Debug, Copy, Clone)]
#[repr(u8)]
pub(super) enum StorageItemTemporaryVariant {
    PageGroupHeader = 0,
    Block = 1,
    SegmentHeaders = 2,
    SuperSegmentHeaders = 3,
    ShardMaxLocalSegmentIndices = 4,
    NextPageGroup = u8::MAX,
}

const impl TryFrom<u8> for StorageItemTemporaryVariant {
    type Error = StorageItemError;

    #[inline(always)]
    fn try_from(variant: u8) -> Result<Self, Self::Error> {
        Ok(match variant {
            0 => Self::PageGroupHeader,
            1 => Self::Block,
            2 => Self::SegmentHeaders,
            3 => Self::SuperSegmentHeaders,
            4 => Self::ShardMaxLocalSegmentIndices,
            u8::MAX => Self::NextPageGroup,
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

/// Storage items of temporary page groups, which are freed once outdated
#[derive(Debug)]
pub(crate) enum StorageItemTemporary {
    PageGroupHeader(StorageItemTemporaryPageGroupHeader),
    Block(StorageItemTemporaryBlock),
    /// Segment headers that don't fill a page yet
    SegmentHeaders(StorageItemSlice<SegmentHeader>),
    /// Super segment headers that don't fill a page yet
    SuperSegmentHeaders(StorageItemSlice<SuperSegmentHeader>),
    ShardMaxLocalSegmentIndices(StorageItemSlice<ShardMaxLocalSegmentIndex>),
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
                Self::PageGroupHeader(StorageItemTemporaryPageGroupHeader::read_fields(reader)?)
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
            StorageItemTemporaryVariant::NextPageGroup => {
                Self::NextPageGroup(StorageItemNextPageGroup::read_fields(reader)?)
            }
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

    #[inline(always)]
    fn next_page_group_in_front(&self, next_page_group: StorageItemNextPageGroup) -> Self {
        Self {
            committed_link: self.committed_link,
            storage_item: StorageItemTemporary::NextPageGroup(next_page_group),
        }
    }

    #[inline(always)]
    fn as_page_group_header(&self) -> Option<&StorageItemPageGroupHeader> {
        if let StorageItemTemporary::PageGroupHeader(page_group_header) = &self.storage_item {
            Some(&page_group_header.page_group_header)
        } else {
            None
        }
    }

    #[inline(always)]
    fn as_next_page_group(&self) -> Option<&StorageItemNextPageGroup> {
        if let StorageItemTemporary::NextPageGroup(next_page_group) = &self.storage_item {
            Some(next_page_group)
        } else {
            None
        }
    }
}
