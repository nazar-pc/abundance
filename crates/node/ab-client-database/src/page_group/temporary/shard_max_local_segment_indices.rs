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
