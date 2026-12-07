pub(crate) mod next_page_group;
pub(crate) mod page_group_header;
pub(crate) mod permanent;
pub(crate) mod slice;
pub(crate) mod temporary;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::page_group::permanent::{StorageItemPermanent, StorageItemPermanentVariant};
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::{StorageItemTemporary, StorageItemTemporaryVariant};
use crate::storage_backend_adapter::storage_item::StorageItem;
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use ab_io_type::trivial_type::{AnyBitPattern, TrivialType};

// Page group headers and next page group entries are shared by page groups of both kinds, a header
// is read before its page group kind is known
const {
    assert!(
        StorageItemPermanentVariant::PageGroupHeader as u8
            == StorageItemTemporaryVariant::PageGroupHeader as u8,
        "Page group headers have the same variant in page groups of both kinds"
    );
    assert!(
        StorageItemPermanentVariant::NextPageGroup as u8
            == StorageItemTemporaryVariant::NextPageGroup as u8,
        "Next page group entries have the same variant in page groups of both kinds"
    );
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

    /// Next page group entry as a storage item of this kind
    fn from_next_page_group(next_page_group: StorageItemNextPageGroup) -> Self;

    /// Page group header if this storage item is one
    fn as_page_group_header(&self) -> Option<&StorageItemPageGroupHeader>;

    /// Next page group entry if this storage item is one
    fn as_next_page_group(&self) -> Option<&StorageItemNextPageGroup>;

    /// Whether this storage item is a commit
    fn is_commit(&self) -> bool;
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
