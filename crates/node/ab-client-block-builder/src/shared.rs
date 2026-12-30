#[cfg(test)]
mod tests;

use crate::BlockBuilderError;
use ab_core_primitives::block::header::BlockHeaderPrefix;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use std::time::SystemTime;

/// Create a header prefix of the child of the block with `parent_header_prefix` and
/// `parent_block_root` on the same shard.
///
/// `mmr_with_parent_block` is the MMR with the parent block. The timestamp is the current time, or
/// right after the timestamp of the parent block if that is not in the past.
pub(crate) fn create_header_prefix(
    parent_header_prefix: &BlockHeaderPrefix,
    parent_block_root: &BlockRoot,
    mmr_with_parent_block: &BlockMerkleMountainRange,
) -> Result<BlockHeaderPrefix, BlockBuilderError> {
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut timestamp = BlockTimestamp::from_millis(u64::try_from(timestamp).unwrap_or(u64::MAX));

    if timestamp <= parent_header_prefix.timestamp {
        timestamp = BlockTimestamp::from_millis(
            parent_header_prefix.timestamp.as_millis().saturating_add(1),
        );
    }

    Ok(BlockHeaderPrefix {
        number: parent_header_prefix.number + BlockNumber::ONE,
        shard_index: parent_header_prefix.shard_index,
        padding_0: [0; _],
        timestamp,
        parent_root: *parent_block_root,
        mmr_root: Blake3Hash::new(
            mmr_with_parent_block
                .root()
                .ok_or(BlockBuilderError::InvalidParentMmr)?,
        ),
    })
}
