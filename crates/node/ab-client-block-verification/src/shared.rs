#[cfg(test)]
mod tests;

use crate::BlockVerificationError;
use ab_client_api::BeaconChainInfo;
use ab_client_consensus_common::ConsensusConstants;
use ab_client_proof_of_time::PotNextSlotInput;
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::body::OwnSegments;
use ab_core_primitives::block::header::{
    BeaconChainHeader, BlockHeaderPrefix, BlockHeaderSeal, OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, PotParametersChange, SlotNumber};
use ab_core_primitives::sectors::SectorId;
use ab_core_primitives::segments::{HistorySize, SegmentHeader, SegmentIndex, SuperSegmentHeader};
use ab_core_primitives::solutions::{
    ShardRotationIndex, Solution, SolutionVerifyError, SolutionVerifyPieceParams,
};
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

/// Derive proof of time input for the slot after `slot` of a beacon chain block.
///
/// `slot` is the slot or the future slot of the block and `output` is its proof of time at that
/// slot. `consensus_parameters` are the ones in the header of the block.
pub(crate) fn derive_next_pot_input(
    slot: SlotNumber,
    output: PotOutput,
    consensus_parameters: &OwnedBlockHeaderConsensusParameters,
) -> PotNextSlotInput {
    let pot_parameters_change = consensus_parameters
        .pot_parameters_change
        .map(PotParametersChange::from);
    let slot_iterations = pot_parameters_change
        .and_then(|parameters_change| {
            (parameters_change.slot <= slot).then_some(parameters_change.slot_iterations)
        })
        .unwrap_or(consensus_parameters.fixed_parameters.slot_iterations);

    PotNextSlotInput::derive(slot_iterations, slot, output, &pot_parameters_change)
}

/// Check that proofs of time of a child shard block extend the proof of time chain of the beacon
/// chain.
///
/// `last_beacon_chain_header` is the header of the last beacon chain block with a slot below
/// `shard_block_slot`. The parent of the shard block was checked against the same proof of time
/// chain, so proofs of time of the shard block extend the ones of its parent too.
///
/// Expects that `pot_verifier` has verified proofs up to the future slot of the shard block
/// already, see [`BlockVerification::verify_concurrent()`]. Returns
/// [`BlockVerificationError::UnknownProofOfTime`] otherwise.
///
/// [`BlockVerification::verify_concurrent()`]: crate::BlockVerification::verify_concurrent
pub(crate) fn check_child_shard_proof_of_time(
    pot_verifier: &PotVerifier,
    block_authoring_delay: SlotNumber,
    last_beacon_chain_header: &BeaconChainHeader<'_>,
    shard_block_slot: SlotNumber,
    shard_block_proof_of_time: PotOutput,
    shard_block_future_proof_of_time: PotOutput,
) -> Result<(), BlockVerificationError> {
    let beacon_chain_slot = last_beacon_chain_header.consensus_info.slot;
    let beacon_chain_proof_of_time = last_beacon_chain_header.consensus_info.proof_of_time;
    // This is the last beacon chain block before the shard block, so its header has every change of
    // parameters that can matter here. A later beacon chain block could only announce a change that
    // takes effect after the future slot of the shard block.
    let beacon_chain_consensus_parameters =
        OwnedBlockHeaderConsensusParameters::from(last_beacon_chain_header.consensus_parameters());
    let pot_parameters_change = beacon_chain_consensus_parameters
        .pot_parameters_change
        .map(PotParametersChange::from);

    // From the slot of the beacon chain block to the slot of the shard block
    let expected_proof_of_time = pot_verifier
        .try_get_output(
            derive_next_pot_input(
                beacon_chain_slot,
                beacon_chain_proof_of_time,
                &beacon_chain_consensus_parameters,
            ),
            shard_block_slot - beacon_chain_slot,
            pot_parameters_change,
        )
        .ok_or(BlockVerificationError::UnknownProofOfTime)?;
    if shard_block_proof_of_time != expected_proof_of_time {
        return Err(BlockVerificationError::InvalidProofOfTime);
    }

    // From the slot of the shard block to its future slot
    let expected_future_proof_of_time = pot_verifier
        .try_get_output(
            derive_next_pot_input(
                shard_block_slot,
                shard_block_proof_of_time,
                &beacon_chain_consensus_parameters,
            ),
            block_authoring_delay,
            pot_parameters_change,
        )
        .ok_or(BlockVerificationError::UnknownProofOfTime)?;
    if shard_block_future_proof_of_time != expected_future_proof_of_time {
        return Err(BlockVerificationError::InvalidProofOfTime);
    }

    Ok(())
}

/// History size that solutions of beacon chain block `block_number` are checked against, which
/// follows from super segments created by blocks before it.
///
/// Block 1 is an exception, there are no super segments before it, and its history size is one.
pub(crate) fn history_size_before<BCI>(
    beacon_chain_info: &BCI,
    block_number: BlockNumber,
) -> Result<HistorySize, BlockVerificationError>
where
    BCI: BeaconChainInfo,
{
    if block_number == BlockNumber::ONE {
        return Ok(HistorySize::ONE);
    }

    let max_segment_index = beacon_chain_info
        .previous_super_segment_header(block_number)
        .ok_or(BlockVerificationError::PreviousSuperSegmentHeaderNotFound)?
        .max_segment_index
        .as_inner();

    Ok(HistorySize::from(max_segment_index))
}

/// Check the half of `solution` that needs history: that its piece is in the sector and in the
/// history of the beacon chain.
///
/// `get_super_segment_header` returns the header of the super segment with a segment. The rules are
/// the same for all shard kinds.
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit minimal input, all of them are different types"
)]
pub(crate) fn check_solution_piece<GSSH>(
    consensus_constants: &ConsensusConstants,
    genesis_root: &BlockRoot,
    shard_rotation_index: ShardRotationIndex,
    solution: &Solution,
    seal: BlockHeaderSeal<'_>,
    pre_seal_hash: &Blake3Hash,
    current_history_size: HistorySize,
    get_super_segment_header: GSSH,
) -> Result<(), BlockVerificationError>
where
    GSSH: FnOnce(SegmentIndex) -> Option<SuperSegmentHeader>,
{
    // Only used to look up the inputs of piece verification, which recomputes the root from the
    // solution and the seal itself
    let farm_commitments_root = solution
        .farm_commitments_root(genesis_root, shard_rotation_index, seal, pre_seal_hash)
        .ok_or(SolutionVerifyError::InvalidSeal)?;

    let segment_index = SectorId::new(
        &farm_commitments_root,
        solution.sector_index,
        solution.history_size,
    )
    .derive_piece_index(
        solution.piece_offset,
        solution.history_size,
        consensus_constants.max_pieces_in_sector.get(),
        consensus_constants.recent_segments,
        consensus_constants.recent_history_fraction,
    )
    .segment_index();
    let super_segment_header = get_super_segment_header(segment_index)
        .ok_or(BlockVerificationError::SolutionSuperSegmentNotFound { segment_index })?;

    solution.verify_piece(
        genesis_root,
        shard_rotation_index,
        seal,
        pre_seal_hash,
        &SolutionVerifyPieceParams {
            max_pieces_in_sector: consensus_constants.max_pieces_in_sector.get(),
            super_segment_root: super_segment_header.root,
            num_segments: super_segment_header.num_segments,
            max_segment_index: super_segment_header.max_segment_index.as_inner(),
            recent_segments: consensus_constants.recent_segments,
            recent_history_fraction: consensus_constants.recent_history_fraction,
            current_history_size,
        },
    )?;

    Ok(())
}
