#[cfg(test)]
mod tests;

use crate::BlockVerificationError;
use ab_core_primitives::block::body::OwnSegments;
use ab_core_primitives::block::header::BlockHeaderPrefix;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::SlotNumber;
use ab_core_primitives::segments::SegmentHeader;
use std::time::SystemTime;

/// Slots of a block relative to its parent block, see [`derive_block_slots()`]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct BlockSlots {
    /// Block's future slot: the block's slot plus the block authoring delay
    pub(crate) future_slot: SlotNumber,
    /// Parent block's future slot: the parent block's slot plus the block authoring delay, except
    /// for the genesis block (slot zero), whose future slot is its slot
    pub(crate) parent_future_slot: SlotNumber,
    /// Number of slots from the parent block's slot to the block's slot, never zero
    pub(crate) slots_between_blocks: SlotNumber,
}

/// Derive [`BlockSlots`] of a block at `slot` whose parent block is at `parent_slot`.
///
/// Returns [`BlockVerificationError::InvalidSlot`] if `slot` is not above `parent_slot` or its
/// future slot overflows. The rules are the same for all shard kinds.
pub(crate) fn derive_block_slots(
    block_authoring_delay: SlotNumber,
    parent_slot: SlotNumber,
    slot: SlotNumber,
) -> Result<BlockSlots, BlockVerificationError> {
    let slots_between_blocks = slot
        .checked_sub(parent_slot)
        .filter(|&slots_between_blocks| slots_between_blocks != SlotNumber::ZERO)
        .ok_or_else(|| BlockVerificationError::InvalidSlot { slot, parent_slot })?;
    let future_slot = slot
        .checked_add(block_authoring_delay)
        .ok_or_else(|| BlockVerificationError::InvalidSlot { slot, parent_slot })?;
    let parent_future_slot = if parent_slot == SlotNumber::ZERO {
        parent_slot
    } else {
        parent_slot
            .checked_add(block_authoring_delay)
            .ok_or_else(|| BlockVerificationError::InvalidSlot { slot, parent_slot })?
    };

    Ok(BlockSlots {
        future_slot,
        parent_future_slot,
        slots_between_blocks,
    })
}

/// Whether a block with `block_number` can't become a part of the best chain anymore.
///
/// Importing the next best block (block number `best_number + 1`) confirms the block at
/// `best_number + 1 - block_confirmation_depth` (see
/// [`ConsensusConstants::block_confirmation_depth`]). A block being verified at or below that block
/// number would compete with a block that can't change anymore, the database refuses the same
/// blocks (see the block lifecycle on `ClientDatabaseOptions` in `ab-client-database`).
///
/// With `block_confirmation_depth = 5`:
///
/// ```text
/// block number of the block being verified
/// best_number + 1                             accepted, the next best block
/// best_number - 3 ..= best_number             accepted, forks
/// best_number - 4 and below                   rejected
/// ```
///
/// The rules are the same for all shard kinds.
///
/// [`ConsensusConstants::block_confirmation_depth`]: ab_client_consensus_common::ConsensusConstants::block_confirmation_depth
pub(crate) fn is_below_archiving_point(
    block_number: BlockNumber,
    best_number: BlockNumber,
    block_confirmation_depth: BlockNumber,
) -> bool {
    // The block number of a block being verified is not checked yet, a sum that overflows is
    // above any best block number
    block_number
        .checked_add(block_confirmation_depth)
        .is_some_and(|sum| sum <= best_number + BlockNumber::ONE)
}

/// Check that `header_prefix` continues the chain of the parent block.
///
/// `parent_block_mmr_root` is the root of the MMR with the parent block. The parent root in
/// `header_prefix` is not checked, it is what the parent block was found by.
///
/// Returns [`BlockVerificationError::InvalidHeaderPrefix`] or
/// [`BlockVerificationError::TimestampTooFarInTheFuture`] otherwise. The rules are the same for all
/// shard kinds.
pub(crate) fn check_header_prefix(
    parent_header_prefix: &BlockHeaderPrefix,
    parent_block_mmr_root: &Blake3Hash,
    header_prefix: &BlockHeaderPrefix,
    max_block_timestamp_drift: BlockTimestamp,
) -> Result<(), BlockVerificationError> {
    let basic_valid = header_prefix.number == parent_header_prefix.number + BlockNumber::ONE
        && header_prefix.shard_index == parent_header_prefix.shard_index
        && &header_prefix.mmr_root == parent_block_mmr_root
        && header_prefix.timestamp > parent_header_prefix.timestamp;

    if !basic_valid {
        return Err(BlockVerificationError::InvalidHeaderPrefix);
    }

    let timestamp_now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let timestamp_now =
        BlockTimestamp::from_millis(u64::try_from(timestamp_now).unwrap_or(u64::MAX));

    if header_prefix.timestamp > timestamp_now.saturating_add(max_block_timestamp_drift) {
        return Err(BlockVerificationError::TimestampTooFarInTheFuture);
    }

    Ok(())
}

/// Check that `own_segments` of a block are exactly the ones in `expected_segment_headers`, which
/// are the segments of the shard that the block has to include.
///
/// Returns [`BlockVerificationError::InvalidOwnSegments`] otherwise. The rules are the same for all
/// shard kinds.
pub(crate) fn check_own_segments(
    expected_segment_headers: &[SegmentHeader],
    own_segments: Option<OwnSegments<'_>>,
) -> Result<(), BlockVerificationError> {
    let expected_first_local_segment_index = expected_segment_headers
        .first()
        .map(|segment_header| segment_header.index.as_inner());
    let correct_first_local_segment_index = expected_first_local_segment_index
        == own_segments
            .as_ref()
            .map(|own_segments| own_segments.first_local_segment_index);
    let correct_segment_roots = expected_segment_headers
        .iter()
        .map(|segment_header| &segment_header.root)
        .eq(own_segments
            .as_ref()
            .map_or_default(|own_segments| own_segments.segment_roots));

    if !(correct_first_local_segment_index && correct_segment_roots) {
        return Err(BlockVerificationError::InvalidOwnSegments {
            expected_first_local_segment_index,
            expected_segment_roots: expected_segment_headers
                .iter()
                .map(|segment_header| segment_header.root)
                .collect(),
            actual_first_local_segment_index: own_segments
                .as_ref()
                .map(|own_segments| own_segments.first_local_segment_index),
            actual_segment_roots: own_segments
                .as_ref()
                .map_or_default(|own_segments| own_segments.segment_roots.to_vec()),
        });
    }

    Ok(())
}

/// Check that `block` is not larger than `max_block_size`.
///
/// Returns [`BlockVerificationError::BlockTooLarge`] otherwise. The rules are the same for all
/// shard kinds.
pub(crate) fn check_block_size<Block>(
    block: &Block,
    max_block_size: u32,
) -> Result<(), BlockVerificationError>
where
    Block: GenericOwnedBlock,
{
    let size = block.size();
    if size > max_block_size {
        return Err(BlockVerificationError::BlockTooLarge {
            size,
            max_block_size,
        });
    }

    Ok(())
}
