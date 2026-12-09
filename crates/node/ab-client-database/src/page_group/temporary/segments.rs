use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields, table_size};
use crate::storage_item::{StorageItemError, StorageItemPrefix};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use ab_io_type::trivial_type::TrivialType;

/// The number of bytes in front of the highest local segment indices of shards: the prefix and the
/// table of the three fields
pub(crate) const SHARD_MAX_LOCAL_SEGMENT_INDICES_OFFSET: u32 =
    StorageItemPrefix::SIZE + table_size(3).expect("Small number; qed");

/// The highest local segment indices of shards, and segment headers and super segment headers after
/// the last full page.
///
/// Fields are these three slices in this order, any of them may be empty.
#[derive(Debug, Default)]
pub(crate) struct StorageItemTemporarySegments {
    pub(crate) shard_max_local_segment_indices: Vec<ShardMaxLocalSegmentIndex>,
    pub(crate) segment_headers: Vec<SegmentHeader>,
    pub(crate) super_segment_headers: Vec<SuperSegmentHeader>,
}

impl StorageItemFields for StorageItemTemporarySegments {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial_slice(&self.shard_max_local_segment_indices)?;
        writer.write_trivial_slice(&self.segment_headers)?;
        writer.write_trivial_slice(&self.super_segment_headers)
    }

    #[inline(always)]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(Self {
            shard_max_local_segment_indices: reader.read_trivial_slice()?.to_vec(),
            segment_headers: reader.read_trivial_slice()?.to_vec(),
            super_segment_headers: reader.read_trivial_slice()?.to_vec(),
        })
    }
}

impl StorageItemTemporarySegments {
    /// Whether all three slices are empty, then there is nothing to write
    pub(crate) fn is_empty(&self) -> bool {
        self.shard_max_local_segment_indices.is_empty()
            && self.segment_headers.is_empty()
            && self.super_segment_headers.is_empty()
    }
}
