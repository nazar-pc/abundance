use crate::storage_backend_adapter::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_backend_adapter::storage_item::{StorageItem, StorageItemError};

#[derive(Debug)]
pub(crate) enum StorageItemPermanent {
    // TODO
}

impl StorageItem for StorageItemPermanent {
    #[inline(always)]
    fn write_fields<Writer>(&self, _writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        match *self {}
    }

    #[inline(always)]
    fn read_fields(variant: u8, _reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Err(StorageItemError::UnknownStorageItemVariant(variant))
    }
}
