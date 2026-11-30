pub(crate) mod identity;

use crate::page_group::permanent::identity::StorageItemPermanentIdentity;
use crate::storage_backend_adapter::PageGroupKind;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{
    StorageItem, StorageItemError, UniqueStorageItem,
};
use ab_io_type::trivial_type::TrivialType;

#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(u8)]
enum StorageItemPermanentVariant {
    Identity = 0,
}

/// Storage items of permanent page groups, which are never freed
#[derive(Debug)]
pub(crate) enum StorageItemPermanent {
    /// Identity of the database, the first storage item after the header of the first page group
    Identity(StorageItemPermanentIdentity),
}

impl StorageItem for StorageItemPermanent {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        let variant = match self {
            Self::Identity(identity) => {
                identity.write_fields(writer)?;
                StorageItemPermanentVariant::Identity
            }
        };

        Ok(variant as u8)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        let variant = StorageItemPermanentVariant::try_from_bytes_exact(&[variant])
            .copied()
            .ok_or(StorageItemError::UnknownStorageItemVariant(variant))?;

        Ok(match variant {
            StorageItemPermanentVariant::Identity => {
                Self::Identity(StorageItemPermanentIdentity::read_fields(reader)?)
            }
        })
    }
}

impl UniqueStorageItem for StorageItemPermanent {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Permanent;
}
