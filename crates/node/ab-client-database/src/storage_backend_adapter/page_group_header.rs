use crate::DatabaseId;
use crate::storage_backend_adapter::PageGroupKind;
use crate::storage_backend_adapter::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_backend_adapter::storage_item::{StorageItem, StorageItemError};
use ab_io_type::trivial_type::TrivialType;
use rand::TryRng;
use rand::rngs::{SysError, SysRng};

#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemPageGroupHeader {
    /// Database ID.
    ///
    /// Must be the same for all pages in a database.
    pub(crate) database_id: DatabaseId,
    /// Database version
    pub(crate) database_version: u8,
    /// The kind of page group
    pub(crate) page_group_kind: PageGroupKind,
    // Padding for data alignment
    pub(crate) padding: [u8; 2],
    /// The number of pages in a page group
    pub(crate) page_group_size: u32,
    /// Random value, so that a header never repeats even when everything else in it does.
    ///
    /// Storage items left in a reused page group then link to a header that is not in front of
    /// them anymore.
    pub(crate) nonce: [u8; 16],
}

impl StorageItem for StorageItemPageGroupHeader {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(self)?;

        Ok(0)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        if variant != 0 {
            return Err(StorageItemError::UnknownStorageItemVariant(variant));
        }

        reader.read_trivial().copied()
    }
}

impl StorageItemPageGroupHeader {
    /// Create a page group header with a new random nonce
    pub(crate) fn new(
        database_id: DatabaseId,
        database_version: u8,
        page_group_kind: PageGroupKind,
        page_group_size: u32,
    ) -> Result<Self, SysError> {
        let mut nonce = [0; _];
        SysRng.try_fill_bytes(&mut nonce)?;

        Ok(Self {
            database_id,
            database_version,
            page_group_kind,
            padding: [0; _],
            page_group_size,
            nonce,
        })
    }
}
