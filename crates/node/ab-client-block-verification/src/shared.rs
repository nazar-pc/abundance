#[cfg(test)]
mod tests;

use crate::BlockVerificationError;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::pot::SlotNumber;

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
