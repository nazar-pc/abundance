pub(crate) mod chain_parameters;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::storage_backend_adapter::PageGroupKind;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{
    StorageItem, StorageItemError, UniqueStorageItem,
};

#[derive(Debug, Copy, Clone)]
#[repr(u8)]
pub(super) enum StorageItemPermanentVariant {
    PageGroupHeader = 0,
    ChainParameters = 1,
    NextPageGroup = u8::MAX,
}

const impl TryFrom<u8> for StorageItemPermanentVariant {
    type Error = StorageItemError;

    #[inline(always)]
    fn try_from(variant: u8) -> Result<Self, Self::Error> {
        Ok(match variant {
            0 => Self::PageGroupHeader,
            1 => Self::ChainParameters,
            u8::MAX => Self::NextPageGroup,
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

/// Storage items of permanent page groups, which are never freed
#[derive(Debug)]
pub(crate) enum StorageItemPermanent {
    PageGroupHeader(StorageItemPageGroupHeader),
    /// Chain parameters, the first storage item after the header of the first page group
    ChainParameters(StorageItemPermanentChainParameters),
    NextPageGroup(StorageItemNextPageGroup),
}

impl StorageItem for StorageItemPermanent {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        let variant = match self {
            Self::PageGroupHeader(page_group_header) => {
                page_group_header.write_fields(writer)?;
                StorageItemPermanentVariant::PageGroupHeader
            }
            Self::ChainParameters(chain_parameters) => {
                chain_parameters.write_fields(writer)?;
                StorageItemPermanentVariant::ChainParameters
            }
            Self::NextPageGroup(next_page_group) => {
                next_page_group.write_fields(writer)?;
                StorageItemPermanentVariant::NextPageGroup
            }
        };

        Ok(variant as u8)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        let variant = StorageItemPermanentVariant::try_from(variant)?;

        Ok(match variant {
            StorageItemPermanentVariant::PageGroupHeader => {
                Self::PageGroupHeader(StorageItemPageGroupHeader::read_fields(reader)?)
            }
            StorageItemPermanentVariant::ChainParameters => {
                Self::ChainParameters(StorageItemPermanentChainParameters::read_fields(reader)?)
            }
            StorageItemPermanentVariant::NextPageGroup => {
                Self::NextPageGroup(StorageItemNextPageGroup::read_fields(reader)?)
            }
        })
    }
}

impl UniqueStorageItem for StorageItemPermanent {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Permanent;

    #[inline(always)]
    fn from_page_group_header(page_group_header: StorageItemPageGroupHeader) -> Self {
        Self::PageGroupHeader(page_group_header)
    }

    #[inline(always)]
    fn from_next_page_group(next_page_group: StorageItemNextPageGroup) -> Self {
        Self::NextPageGroup(next_page_group)
    }

    #[inline(always)]
    fn as_page_group_header(&self) -> Option<&StorageItemPageGroupHeader> {
        if let Self::PageGroupHeader(page_group_header) = self {
            Some(page_group_header)
        } else {
            None
        }
    }

    #[inline(always)]
    fn as_next_page_group(&self) -> Option<&StorageItemNextPageGroup> {
        if let Self::NextPageGroup(next_page_group) = self {
            Some(next_page_group)
        } else {
            None
        }
    }

    #[inline(always)]
    fn is_commit(&self) -> bool {
        false
    }
}
