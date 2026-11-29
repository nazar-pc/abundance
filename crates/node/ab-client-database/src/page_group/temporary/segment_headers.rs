use crate::storage_backend_adapter::storage_item::StorageItemError;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use ab_core_primitives::segments::SegmentHeader;

/// Segment headers, written as a single field
#[derive(Debug)]
pub(crate) struct StorageItemTemporarySegmentHeaders {
    pub(crate) segment_headers: Vec<SegmentHeader>,
}

impl StorageItemFields for StorageItemTemporarySegmentHeaders {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial_slice(&self.segment_headers)
    }

    #[inline(always)]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(Self {
            segment_headers: reader.read_trivial_slice()?.to_vec(),
        })
    }
}
