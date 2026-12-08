pub(crate) mod next_page_group;
pub(crate) mod page_group_header;
pub(crate) mod permanent;
pub(crate) mod slice;
pub(crate) mod temporary;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::storage_item::{StorageItem, StorageItemError};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use ab_io_type::trivial_type::{AnyBitPattern, TrivialType};

/// Variant of a storage item, see [`StorageItem::write_fields()`].
///
/// This is one list for storage items of all kinds. So numbers are unique across kinds, and a
/// storage item of one kind never decodes as another.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[repr(u8)]
pub(crate) enum StorageItemVariant {
    /// [`page_group_header::StorageItemPageGroupHeader`], in page groups of both kinds
    PageGroupHeader = 0,
    /// [`StorageItemPermanent::ChainParameters`]
    ChainParameters = 1,
    /// [`StorageItemPermanent::SegmentHeaders`]
    SegmentHeaders = 2,
    /// [`StorageItemPermanent::SuperSegmentHeaders`]
    SuperSegmentHeaders = 3,
    /// [`StorageItemTemporary::Block`]
    Block = 4,
    /// [`StorageItemTemporary::SegmentHeaders`]
    SegmentHeadersAfterPages = 5,
    /// [`StorageItemTemporary::SuperSegmentHeaders`]
    SuperSegmentHeadersAfterPages = 6,
    /// [`StorageItemTemporary::ShardMaxLocalSegmentIndices`]
    ShardMaxLocalSegmentIndices = 7,
    /// [`StorageItemPermanent::NextPageGroup`] and [`StorageItemTemporary::NextPageGroup`]
    NextPageGroup = u8::MAX,
}

const impl TryFrom<u8> for StorageItemVariant {
    type Error = StorageItemError;

    #[inline(always)]
    fn try_from(variant: u8) -> Result<Self, Self::Error> {
        Ok(match variant {
            0 => Self::PageGroupHeader,
            1 => Self::ChainParameters,
            2 => Self::SegmentHeaders,
            3 => Self::SuperSegmentHeaders,
            4 => Self::Block,
            5 => Self::SegmentHeadersAfterPages,
            6 => Self::SuperSegmentHeadersAfterPages,
            7 => Self::ShardMaxLocalSegmentIndices,
            u8::MAX => Self::NextPageGroup,
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType, enum_map::Enum)]
#[repr(u8)]
pub(crate) enum PageGroupKind {
    /// These pages are stored permanently and are never freed
    Permanent = 0,
    /// These pages are temporary and are freed over time as blocks become buried deeper in
    /// blockchain history
    Temporary = 1,
}

impl PageGroupKind {
    /// Index of the page group the log of this kind starts in
    pub(crate) const fn first_page_group_index(self) -> u32 {
        match self {
            Self::Permanent => 0,
            Self::Temporary => 1,
        }
    }
}

/// Storage items of page groups of one kind
pub(crate) trait UniqueStorageItem: StorageItem {
    /// Kind of page groups this storage item is stored in
    const PAGE_GROUP_KIND: PageGroupKind;

    /// Next page group entry to write in front of this storage item
    fn next_page_group_in_front(&self, next_page_group: StorageItemNextPageGroup) -> Self;

    /// Next page group entry if this storage item is one
    fn as_next_page_group(&self) -> Option<&StorageItemNextPageGroup>;
}

/// Segment header or super segment header, which are written in pages of permanent page groups
pub(crate) trait PagedHeader: AnyBitPattern {
    /// Position among headers of this kind, from the first one
    fn position(&self) -> u64;

    /// Permanent storage item with a page of `headers`
    fn permanent_storage_item(headers: StorageItemSlice<Self>) -> StorageItemPermanent;

    /// Temporary storage item with `headers` after the last page
    fn temporary_storage_item(headers: StorageItemSlice<Self>) -> StorageItemTemporary;
}

impl PagedHeader for SegmentHeader {
    #[inline(always)]
    fn position(&self) -> u64 {
        u64::from(self.index.as_inner())
    }

    #[inline(always)]
    fn permanent_storage_item(headers: StorageItemSlice<Self>) -> StorageItemPermanent {
        StorageItemPermanent::SegmentHeaders(headers)
    }

    #[inline(always)]
    fn temporary_storage_item(headers: StorageItemSlice<Self>) -> StorageItemTemporary {
        StorageItemTemporary::SegmentHeaders(headers)
    }
}

impl PagedHeader for SuperSegmentHeader {
    #[inline(always)]
    fn position(&self) -> u64 {
        u64::from(self.index.as_inner())
    }

    #[inline(always)]
    fn permanent_storage_item(headers: StorageItemSlice<Self>) -> StorageItemPermanent {
        StorageItemPermanent::SuperSegmentHeaders(headers)
    }

    #[inline(always)]
    fn temporary_storage_item(headers: StorageItemSlice<Self>) -> StorageItemTemporary {
        StorageItemTemporary::SuperSegmentHeaders(headers)
    }
}
