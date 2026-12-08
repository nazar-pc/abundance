pub(crate) mod chain_parameters;

use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::{PageGroupKind, StorageItemVariant, UniqueStorageItem};
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields};
use crate::storage_item::{StorageItem, StorageItemError};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};

/// Storage items of permanent page groups, which are never freed
#[derive(Debug)]
pub(crate) enum StorageItemPermanent {
    /// Chain parameters, the first storage item after the header of the first page group
    ChainParameters(StorageItemPermanentChainParameters),
    /// A page of segment headers
    SegmentHeaders(StorageItemSlice<SegmentHeader>),
    /// A page of super segment headers
    SuperSegmentHeaders(StorageItemSlice<SuperSegmentHeader>),
    NextPageGroup(StorageItemNextPageGroup),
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
                StorageItemVariant::ChainParameters
            }
            Self::SegmentHeaders(segment_headers) => {
                segment_headers.write_fields(writer)?;
                StorageItemVariant::SegmentHeaders
            }
            Self::SuperSegmentHeaders(super_segment_headers) => {
                super_segment_headers.write_fields(writer)?;
                StorageItemVariant::SuperSegmentHeaders
            }
            Self::NextPageGroup(next_page_group) => {
                next_page_group.write_fields(writer)?;
                StorageItemVariant::NextPageGroup
            }
        };

        Ok(variant as u8)
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(match StorageItemVariant::try_from(variant)? {
            StorageItemVariant::ChainParameters => {
                Self::ChainParameters(StorageItemPermanentChainParameters::read_fields(reader)?)
            }
            StorageItemVariant::SegmentHeaders => {
                Self::SegmentHeaders(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemVariant::SuperSegmentHeaders => {
                Self::SuperSegmentHeaders(StorageItemSlice::read_fields(reader)?)
            }
            StorageItemVariant::NextPageGroup => {
                Self::NextPageGroup(StorageItemNextPageGroup::read_fields(reader)?)
            }
            _ => return Err(StorageItemError::UnknownStorageItemVariant(variant)),
        })
    }
}

impl UniqueStorageItem for StorageItemPermanent {
    const PAGE_GROUP_KIND: PageGroupKind = PageGroupKind::Permanent;

    #[inline(always)]
    fn next_page_group_in_front(&self, next_page_group: StorageItemNextPageGroup) -> Self {
        Self::NextPageGroup(next_page_group)
    }

    #[inline(always)]
    fn as_next_page_group(&self) -> Option<&StorageItemNextPageGroup> {
        if let Self::NextPageGroup(next_page_group) = self {
            Some(next_page_group)
        } else {
            None
        }
    }
}
