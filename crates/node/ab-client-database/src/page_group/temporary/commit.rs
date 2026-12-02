use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{StorageItemError, StorageItemLink};
use ab_io_type::trivial_type::TrivialType;

/// Commit of the permanent storage item that `link` links to
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemTemporaryCommit {
    pub(crate) link: StorageItemLink,
}

impl StorageItemFields for StorageItemTemporaryCommit {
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
