use crate::storage_backend::OwnedPages;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, SINGLE_FIELD_TABLE_SIZE, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{StorageItemError, min_segment_item_overhead};
use ab_core_primitives::segments::LocalSegmentIndex;
use ab_core_primitives::shard::ShardIndex;
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;

/// The highest local segment index of a shard
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct ShardMaxLocalSegmentIndex {
    pub(crate) shard_index: ShardIndex,
    pub(crate) local_segment_index: Unaligned<LocalSegmentIndex>,
}

/// The highest local segment indices of a subset of shards, written as a single field
#[derive(Debug)]
pub(crate) struct StorageItemTemporaryShardMaxLocalSegmentIndices {
    pub(crate) shard_max_local_segment_indices: Vec<ShardMaxLocalSegmentIndex>,
}

impl StorageItemFields for StorageItemTemporaryShardMaxLocalSegmentIndices {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial_slice(&self.shard_max_local_segment_indices)
    }

    #[inline(always)]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(Self {
            shard_max_local_segment_indices: reader.read_trivial_slice()?.to_vec(),
        })
    }
}

impl StorageItemTemporaryShardMaxLocalSegmentIndices {
    /// The number of entries that can be added without increasing the number of pages this storage
    /// item occupies
    pub(crate) fn num_free_entries_in_last_page(&self) -> usize {
        let num_free_bytes = self
            .shard_max_local_segment_indices
            .len()
            .checked_mul(size_of::<ShardMaxLocalSegmentIndex>())
            .and_then(|entries_len| {
                entries_len.checked_add(SINGLE_FIELD_TABLE_SIZE + min_segment_item_overhead())
            })
            .and_then(|num_bytes| {
                let num_occupied_bytes =
                    num_bytes.checked_next_multiple_of(OwnedPages::ALIGN as usize)?;
                num_occupied_bytes.checked_sub(num_bytes)
            })
            .expect("Entries of at most `ShardIndex::MAX_SHARDS` shards take 12 MiB; qed");

        num_free_bytes / size_of::<ShardMaxLocalSegmentIndex>()
    }
}
