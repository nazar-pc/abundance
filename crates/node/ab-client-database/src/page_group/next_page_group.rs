use crate::page_group::StorageItemVariant;
use crate::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_item::{StorageItem, StorageItemError};
use ab_io_type::trivial_type::TrivialType;

/// The last storage item of a page group, names the page group the log continues in
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemNextPageGroup {
    pub(crate) page_group_index: u32,
}

impl StorageItem for StorageItemNextPageGroup {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(self)?;

        Ok(u8::from(StorageItemVariant::NextPageGroup))
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        match StorageItemVariant::try_from(variant)? {
            StorageItemVariant::NextPageGroup => reader.read_trivial().copied(),
            _ => Err(StorageItemError::UnknownStorageItemVariant(variant)),
        }
    }
}
