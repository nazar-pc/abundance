use crate::storage_backend_adapter::storage_item::StorageItemError;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use ab_io_type::trivial_type::TrivialType;

/// The last storage item of a page group, names the page group the log continues in
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemNextPageGroup {
    pub(crate) page_group_index: u32,
}

impl StorageItemFields for StorageItemNextPageGroup {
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
