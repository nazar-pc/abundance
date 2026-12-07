use crate::page_group::PageGroupKind;
use crate::storage_backend_adapter::storage_item::StorageItemError;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use ab_io_type::trivial_type::TrivialType;
use rand::TryRng;
use rand::rngs::{SysError, SysRng};
use std::ops::Deref;

/// Unique identifier for a database
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct DatabaseId([u8; 32]);

impl Deref for DatabaseId {
    type Target = [u8; 32];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[u8]> for DatabaseId {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl DatabaseId {
    #[inline(always)]
    pub(crate) const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

/// Parameters that define the database, set by formatting
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) struct DatabaseParameters {
    pub(crate) database_id: DatabaseId,
    pub(crate) database_version: u8,
    /// Page group size in pages
    pub(crate) page_group_size: u32,
}

/// The first storage item of every page group
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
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

impl StorageItemFields for StorageItemPageGroupHeader {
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

impl StorageItemPageGroupHeader {
    /// Create a header of a page group of `page_group_kind` with a new random nonce
    pub(crate) fn new(
        database_parameters: DatabaseParameters,
        page_group_kind: PageGroupKind,
    ) -> Result<Self, SysError> {
        let DatabaseParameters {
            database_id,
            database_version,
            page_group_size,
        } = database_parameters;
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

    /// Parameters of the database this header belongs to
    pub(crate) fn database_parameters(&self) -> DatabaseParameters {
        DatabaseParameters {
            database_id: self.database_id,
            database_version: self.database_version,
            page_group_size: self.page_group_size,
        }
    }
}
