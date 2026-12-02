pub(crate) mod chain_parameters;

use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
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
    ChainParameters = 0,
}

/// Storage items of permanent page groups, which are never freed
#[derive(Debug)]
pub(crate) enum StorageItemPermanent {
    /// Chain parameters, the first storage item after the header of the first page group
    ChainParameters(StorageItemPermanentChainParameters),
}

impl StorageItem for StorageItemPermanent {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        let variant = match self {
            Self::ChainParameters(chain_parameters) => {
                chain_parameters.write_fields(writer)?;
                StorageItemPermanentVariant::ChainParameters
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
            StorageItemPermanentVariant::ChainParameters => {
                Self::ChainParameters(StorageItemPermanentChainParameters::read_fields(reader)?)
            }
        })
    }
}

impl UniqueStorageItem for StorageItemPermanent {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Permanent;
}
