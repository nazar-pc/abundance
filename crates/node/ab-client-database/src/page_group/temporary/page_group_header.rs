use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::storage_item::StorageItemError;
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields};
use ab_io_type::trivial_type::TrivialType;

/// Temporary page group header, which also records the base block at the time it is written (see
/// [`ClientDatabase::open()`]), and the pages of orphaned blocks in the previous temporary page
/// group of the log
///
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open()
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemTemporaryPageGroupHeader {
    pub(crate) page_group_header: StorageItemPageGroupHeader,
    /// Page offset of the base block, [`Self::NO_BASE_PAGE_OFFSET`] without one
    base_page_offset: u32,
    /// The number of pages of orphaned blocks in the previous temporary page group of the log, `0`
    /// without one (see the block lifecycle in [`ClientDatabaseOptions`])
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(crate) previous_page_group_orphaned_pages: u32,
}

impl StorageItemFields for StorageItemTemporaryPageGroupHeader {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(self)
    }

    #[inline(always)]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        reader.read_trivial().copied()
    }
}

impl StorageItemTemporaryPageGroupHeader {
    /// No storage item starts at this page offset, since a storage backend has at most `u32::MAX`
    /// pages
    const NO_BASE_PAGE_OFFSET: u32 = u32::MAX;

    /// Temporary page group header that records the base block at `maybe_base_page_offset` and
    /// `previous_page_group_orphaned_pages`
    pub(crate) fn new(
        page_group_header: StorageItemPageGroupHeader,
        maybe_base_page_offset: Option<u32>,
        previous_page_group_orphaned_pages: u32,
    ) -> Self {
        Self {
            page_group_header,
            base_page_offset: maybe_base_page_offset.unwrap_or(Self::NO_BASE_PAGE_OFFSET),
            previous_page_group_orphaned_pages,
        }
    }

    /// Page offset of the base block, `None` without one
    pub(crate) fn base_page_offset(&self) -> Option<u32> {
        (self.base_page_offset != Self::NO_BASE_PAGE_OFFSET).then_some(self.base_page_offset)
    }
}
