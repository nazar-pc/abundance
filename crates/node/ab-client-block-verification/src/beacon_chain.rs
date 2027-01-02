#[cfg(test)]
mod tests;

use crate::shared::{
    BlockSlots, check_block_size, check_header_prefix, check_own_segments, check_solution_piece,
    derive_block_slots, derive_next_pot_input, history_size_before, is_below_archiving_point,
};
use crate::{BlockVerification, BlockVerificationError, GenericHeader, VerificationChainInfo};
use ab_client_api::{BeaconChainInfo, BlockOrigin, ChainSyncStatus};
use ab_client_consensus_common::ConsensusConstants;
use ab_client_consensus_common::consensus_parameters::{
    DeriveConsensusParametersChainInfo, DeriveConsensusParametersConsensusInfo,
    DeriveConsensusParametersError, ShardMembershipEntropySourceChainInfo, SolutionParameters,
    derive_consensus_parameters, derive_solution_parameters,
};
use ab_client_consensus_common::super_segments::{
    CheckBeaconChainShardSegmentsError, DeriveSuperSegmentForBlockError,
    check_beacon_chain_shard_segments, derive_super_segment_for_block,
};
use ab_client_proof_of_time::PotNextSlotInput;
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::body::{IntermediateShardBlocksInfo, OwnSegments};
use ab_core_primitives::block::header::{BeaconChainHeader, OwnedBlockHeaderConsensusParameters};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotCheckpoints, PotOutput, PotParametersChange, SlotNumber};
use ab_core_primitives::segments::{SuperSegment, SuperSegmentRoot};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionVerifyStatelessParams};
use ab_proof_of_space::Table;
use cast_as::CastFrom;
use rand::prelude::*;
use rayon::prelude::*;
use std::future::ready;
use std::iter;
use std::marker::PhantomData;
use tracing::{debug, trace};

/// Errors for [`BeaconChainBlockVerification`]
#[derive(Debug, thiserror::Error)]
pub enum BeaconChainBlockVerificationError {
    /// Consensus parameters derivation error
    #[error("Consensus parameters derivation error: {error}")]
    ConsensusParametersDerivation {
        /// Consensus parameters derivation error
        #[from]
        error: DeriveConsensusParametersError,
    },
    /// Super segment derivation error
    #[error("Super segment derivation error: {error}")]
    SuperSegmentDerivation {
        /// Super segment derivation error
        #[from]
        error: DeriveSuperSegmentForBlockError,
    },
    /// Shard segments check error
    #[error("Shard segments check error: {error}")]
    ShardSegmentsCheck {
        /// Shard segments check error
        #[from]
        error: CheckBeaconChainShardSegmentsError,
    },
    /// Invalid consensus parameters
    #[error("Invalid consensus parameters: expected {expected:?}, actual {actual:?}")]
    InvalidConsensusParameters {
        /// Expected consensus parameters
        expected: Box<OwnedBlockHeaderConsensusParameters>,
        /// Actual consensus parameters
        actual: Box<OwnedBlockHeaderConsensusParameters>,
    },
    /// Invalid super segment root
    #[error("Invalid super segment root: expected {expected:?}, actual {actual:?}")]
    InvalidSuperSegmentRoot {
        /// Expected super segment root
        expected: Box<Option<SuperSegmentRoot>>,
        /// Actual super segment root
        actual: Box<Option<SuperSegmentRoot>>,
    },
    /// Invalid PoT checkpoints
    #[error("Invalid PoT checkpoints")]
    InvalidPotCheckpoints,
}

impl From<BeaconChainBlockVerificationError> for BlockVerificationError {
    #[inline(always)]
    fn from(error: BeaconChainBlockVerificationError) -> Self {
        Self::Custom {
            error: error.into(),
        }
    }
}

// TODO: This is a blocking function, but ideally wouldn't be block an executor
/// Checks current/future proof of time in the consensus info for the slot and corresponding
/// checkpoints.
///
/// `consensus_parameters` is assumed to be correct and needs to be verified separately.
///
/// When `verify_checkpoints == false` checkpoints are assumed to be correct and verification
/// for them is skipped.
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit minimal input for better testability"
)]
fn check_proof_of_time(
    pot_verifier: &PotVerifier,
    block_authoring_delay: SlotNumber,
    parent_slot: SlotNumber,
    parent_proof_of_time: PotOutput,
    parent_future_proof_of_time: PotOutput,
    parent_consensus_parameters: &OwnedBlockHeaderConsensusParameters,
    slot: SlotNumber,
    proof_of_time: PotOutput,
    future_proof_of_time: PotOutput,
    checkpoints: &[PotCheckpoints],
    verify_checkpoints: bool,
) -> Result<(), BlockVerificationError> {
    let BlockSlots {
        future_slot,
        parent_future_slot,
        slots_between_blocks,
    } = derive_block_slots(block_authoring_delay, parent_slot, slot)?;

    let parent_pot_parameters_change = parent_consensus_parameters
        .pot_parameters_change
        .map(PotParametersChange::from);

    // The last checkpoint must be the future proof of time
    if checkpoints.last().map(PotCheckpoints::output) != Some(future_proof_of_time) {
        return Err(BlockVerificationError::from(
            BeaconChainBlockVerificationError::InvalidPotCheckpoints,
        ));
    }

    // The number of checkpoints must match the difference between parent's and this block's
    // future slots
    let future_slots_between_blocks = future_slot.checked_sub(parent_future_slot).expect(
        "The slot is after the parent slot, so the future slot is after the parent future slot; \
        qed",
    );
    if u64::from(future_slots_between_blocks) != u64::cast_from(checkpoints.len()) {
        return Err(BlockVerificationError::from(
            BeaconChainBlockVerificationError::InvalidPotCheckpoints,
        ));
    }

    // Derive inputs to the slot, which follows the parent future slot
    let mut pot_input = derive_next_pot_input(
        parent_future_slot,
        parent_future_proof_of_time,
        parent_consensus_parameters,
    );

    // Collect all the data we will use for verification so we can process it in parallel
    let checkpoints_verification_input = iter::once((
        pot_input,
        *checkpoints
            .first()
            .expect("Not empty, contents was checked above; qed"),
    ));
    let checkpoints_verification_input = checkpoints_verification_input
        .chain(checkpoints.array_windows::<2>().map(|[left, right]| {
            pot_input = PotNextSlotInput::derive(
                pot_input.slot_iterations,
                pot_input.slot,
                left.output(),
                &parent_pot_parameters_change,
            );

            (pot_input, *right)
        }))
        // TODO: Would be nice to avoid extra allocation here
        .collect::<Vec<_>>();

    // All checkpoints must be valid, search for the first verification failure
    let all_checkpoints_valid =
        checkpoints_verification_input
            .into_par_iter()
            .all(|(pot_input, checkpoints)| {
                if verify_checkpoints {
                    pot_verifier.verify_checkpoints(
                        pot_input.seed,
                        pot_input.slot_iterations,
                        &checkpoints,
                    )
                } else {
                    // Store checkpoints as verified when verification is skipped
                    pot_verifier.inject_verified_checkpoints(
                        pot_input.seed,
                        pot_input.slot_iterations,
                        checkpoints,
                    );
                    true
                }
            });

    if !all_checkpoints_valid {
        return Err(BlockVerificationError::from(
            BeaconChainBlockVerificationError::InvalidPotCheckpoints,
        ));
    }

    // Make sure proof of time of this block correctly extends proof of time of the parent block
    {
        // Derive inputs to the slot, which follows the parent slot
        let pot_input = derive_next_pot_input(
            parent_slot,
            parent_proof_of_time,
            parent_consensus_parameters,
        );

        if !pot_verifier.is_output_valid(
            pot_input,
            slots_between_blocks,
            proof_of_time,
            parent_pot_parameters_change,
        ) {
            return Err(BlockVerificationError::InvalidProofOfTime);
        }
    }

    Ok(())
}

#[derive(Debug)]
pub struct BeaconChainBlockVerification<PosTable, CI, CSS> {
    consensus_constants: ConsensusConstants,
    genesis_root: BlockRoot,
    pot_verifier: PotVerifier,
    chain_info: CI,
    chain_sync_status: CSS,
    _pos_table: PhantomData<PosTable>,
}

/// [`VerificationChainInfo`] of the beacon chain as the source of consensus parameters
struct VerificationBeaconChainInfo<'a, VCI>(&'a VCI);

impl<VCI> DeriveConsensusParametersChainInfo for VerificationBeaconChainInfo<'_, VCI>
where
    VCI: VerificationChainInfo<OwnedBeaconChainBlock>,
{
    fn ancestor_header_consensus_info(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<DeriveConsensusParametersConsensusInfo> {
        let header = self
            .0
            .ancestor_header(ancestor_block_number, descendant_block_root)?;

        Some(DeriveConsensusParametersConsensusInfo::from_header(
            header.header(),
        ))
    }
}

impl<VCI> ShardMembershipEntropySourceChainInfo for VerificationBeaconChainInfo<'_, VCI>
where
    VCI: VerificationChainInfo<OwnedBeaconChainBlock>,
{
    fn ancestor_header_proof_of_time(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<PotOutput> {
        let header = self
            .0
            .ancestor_header(ancestor_block_number, descendant_block_root)?;

        Some(header.header().consensus_info.proof_of_time)
    }
}

impl<PosTable, CI, CSS> BlockVerification<OwnedBeaconChainBlock, Option<SuperSegment>>
    for BeaconChainBlockVerification<PosTable, CI, CSS>
where
    PosTable: Table,
    CI: BeaconChainInfo,
    CSS: ChainSyncStatus,
{
    #[inline(always)]
    fn verify_concurrent<VCI>(
        &self,
        parent_header: &GenericHeader<'_, OwnedBeaconChainBlock>,
        parent_block_mmr_root: &Blake3Hash,
        block: &OwnedBeaconChainBlock,
        origin: &BlockOrigin,
        verification_chain_info: &VCI,
    ) -> impl Future<Output = Result<(), BlockVerificationError>>
    where
        VCI: VerificationChainInfo<OwnedBeaconChainBlock>,
    {
        ready(self.verify_concurrent(
            parent_header,
            parent_block_mmr_root,
            block,
            origin,
            &VerificationBeaconChainInfo(verification_chain_info),
        ))
    }

    #[inline(always)]
    fn verify_sequential(
        &self,
        parent_header: &GenericHeader<'_, OwnedBeaconChainBlock>,
        block: &OwnedBeaconChainBlock,
        origin: &BlockOrigin,
    ) -> impl Future<Output = Result<Option<SuperSegment>, BlockVerificationError>> {
        ready(self.verify_sequential(parent_header, block, origin))
    }
}

impl<PosTable, CI, CSS> BeaconChainBlockVerification<PosTable, CI, CSS>
where
    PosTable: Table,
    CI: BeaconChainInfo,
    CSS: ChainSyncStatus,
{
    /// Create a new instance
    #[inline(always)]
    pub fn new(
        consensus_constants: ConsensusConstants,
        genesis_root: BlockRoot,
        pot_verifier: PotVerifier,
        chain_info: CI,
        chain_sync_status: CSS,
    ) -> Self {
        Self {
            consensus_constants,
            genesis_root,
            pot_verifier,
            chain_info,
            chain_sync_status,
            _pos_table: PhantomData,
        }
    }

    /// Determine if full proof of time verification is needed for this block number
    fn full_pot_verification(&self, block_number: BlockNumber) -> bool {
        let sync_target_block_number = self.chain_sync_status.target_block_number();
        let Some(diff) = sync_target_block_number.checked_sub(block_number) else {
            return true;
        };
        let diff = u64::from(diff);

        let sample_size = match diff {
            ..=1_581 => {
                return true;
            }
            1_582..=6_234 => 1_581,
            6_235..=63_240 => 3_162 * (diff - 3_162) / (diff - 1),
            63_241..=3_162_000 => 3_162,
            _ => diff / 1_000,
        };

        let n = rand::rng().random_range(0..=diff);

        n < sample_size
    }

    fn check_consensus_parameters_concurrent<BCI>(
        &self,
        parent_block_root: &BlockRoot,
        parent_header: &BeaconChainHeader<'_>,
        header: &BeaconChainHeader<'_>,
        beacon_chain_info: &BCI,
    ) -> Result<(), BeaconChainBlockVerificationError>
    where
        BCI: DeriveConsensusParametersChainInfo,
    {
        let derived_consensus_parameters = derive_consensus_parameters(
            &self.consensus_constants,
            beacon_chain_info,
            parent_block_root,
            parent_header.consensus_parameters(),
            parent_header.consensus_info.slot,
            header.prefix.number,
            header.consensus_info.slot,
        )?;

        let actual_consensus_parameters =
            OwnedBlockHeaderConsensusParameters::from(header.consensus_parameters());
        let expected_consensus_parameters = OwnedBlockHeaderConsensusParameters {
            fixed_parameters: derived_consensus_parameters.fixed_parameters,
            // TODO: This field is verified separately in the sequential part
            super_segment_root: actual_consensus_parameters.super_segment_root,
            next_solution_range: derived_consensus_parameters.next_solution_range,
            pot_parameters_change: derived_consensus_parameters.pot_parameters_change,
        };

        if actual_consensus_parameters != expected_consensus_parameters {
            return Err(
                BeaconChainBlockVerificationError::InvalidConsensusParameters {
                    expected: Box::new(expected_consensus_parameters),
                    actual: Box::new(actual_consensus_parameters),
                },
            );
        }

        Ok(())
    }

    fn check_body(
        &self,
        block_number: BlockNumber,
        parent_block_root: &BlockRoot,
        own_segments: Option<OwnSegments<'_>>,
        intermediate_shard_blocks: &IntermediateShardBlocksInfo<'_>,
    ) -> Result<(), BlockVerificationError> {
        check_own_segments(
            &self.chain_info.segment_headers_for_block(block_number),
            own_segments,
        )?;

        // TODO: Check headers of intermediate shard blocks included in the body, like continuity of
        //  their block numbers and parent links

        check_beacon_chain_shard_segments(
            &self.chain_info,
            block_number,
            parent_block_root,
            intermediate_shard_blocks
                .iter()
                .flat_map(|intermediate_shard_block_info| {
                    let shard_index = intermediate_shard_block_info.header.prefix.shard_index;

                    intermediate_shard_block_info
                        .own_segments
                        .map(|own_segments| (shard_index, own_segments))
                        .into_iter()
                        .chain(intermediate_shard_block_info.leaf_shards_segments().map(
                            |(_position, shard_index, own_segments)| (shard_index, own_segments),
                        ))
                }),
            self.consensus_constants.block_confirmation_depth,
            self.consensus_constants.shard_confirmation_depth,
        )
        .map_err(BeaconChainBlockVerificationError::from)?;

        Ok(())
    }

    fn verify_concurrent<BCI>(
        &self,
        parent_header: &BeaconChainHeader<'_>,
        parent_block_mmr_root: &Blake3Hash,
        block: &OwnedBeaconChainBlock,
        _origin: &BlockOrigin,
        beacon_chain_info: &BCI,
    ) -> Result<(), BlockVerificationError>
    where
        BCI: DeriveConsensusParametersChainInfo + ShardMembershipEntropySourceChainInfo,
    {
        let header = block.header.header();
        let body = block.body.body();

        trace!(header = ?header, "Verify concurrent");

        let parent_block_root = parent_header.root();

        let block_number = header.prefix.number;
        let consensus_info = header.consensus_info;
        let slot = consensus_info.slot;

        let best_header = self.chain_info.best_header();
        let best_header = best_header.header();
        let best_number = best_header.prefix.number;

        if is_below_archiving_point(
            block_number,
            best_number,
            self.consensus_constants.block_confirmation_depth,
        ) {
            debug!(
                ?header,
                %best_number,
                "Rejecting a block below the archiving point"
            );

            return Err(BlockVerificationError::BelowArchivingPoint);
        }

        check_header_prefix(
            parent_header.prefix,
            parent_block_mmr_root,
            header.prefix,
            self.consensus_constants.max_block_timestamp_drift,
        )?;

        self.check_consensus_parameters_concurrent(
            &parent_block_root,
            parent_header,
            header,
            beacon_chain_info,
        )?;

        let SolutionParameters {
            solution_range,
            num_shards,
            shard_rotation_index,
            shard_membership_entropy,
        } = derive_solution_parameters(
            &self.consensus_constants,
            beacon_chain_info,
            parent_header,
        )?;

        // Verify that the solution is valid (stateless half)
        consensus_info.solution.verify_stateless::<PosTable>(
            slot,
            &self.genesis_root,
            shard_rotation_index,
            header.seal,
            &header.pre_seal_hash(),
            &SolutionVerifyStatelessParams {
                shard_index: ShardIndex::BEACON_CHAIN,
                proof_of_time: consensus_info.proof_of_time,
                solution_range,
                shard_membership_entropy,
                num_shards,
            },
        )?;

        check_proof_of_time(
            &self.pot_verifier,
            self.consensus_constants.block_authoring_delay,
            parent_header.consensus_info.slot,
            parent_header.consensus_info.proof_of_time,
            parent_header.consensus_info.future_proof_of_time,
            &OwnedBlockHeaderConsensusParameters::from(parent_header.consensus_parameters()),
            consensus_info.slot,
            consensus_info.proof_of_time,
            consensus_info.future_proof_of_time,
            body.pot_checkpoints(),
            self.full_pot_verification(block_number),
        )?;

        // TODO: Do something about equivocation?

        Ok(())
    }

    fn verify_sequential(
        &self,
        parent_header: &BeaconChainHeader<'_>,
        block: &OwnedBeaconChainBlock,
        _origin: &BlockOrigin,
    ) -> Result<Option<SuperSegment>, BlockVerificationError> {
        let header = block.header.header();
        let body = block.body.body();

        trace!(header = ?header, "Verify sequential");

        let block_number = header.prefix.number;
        let consensus_info = header.consensus_info;

        let best_header = self.chain_info.best_header();
        let best_header = best_header.header();
        let best_number = best_header.prefix.number;

        if is_below_archiving_point(
            block_number,
            best_number,
            self.consensus_constants.block_confirmation_depth,
        ) {
            debug!(
                ?header,
                %best_number,
                "Rejecting a block below the archiving point"
            );

            return Err(BlockVerificationError::BelowArchivingPoint);
        }

        {
            // TODO: Query it from the state at the parent block
            let max_block_size = 5 * 1024 * 1024;

            check_block_size(block, max_block_size)?;
        }

        let parent_block_root = parent_header.root();

        let maybe_super_segment = derive_super_segment_for_block(
            &self.chain_info,
            parent_header.prefix.number,
            &parent_block_root,
            self.consensus_constants.block_confirmation_depth,
            self.consensus_constants.shard_confirmation_depth,
        )
        .map_err(BeaconChainBlockVerificationError::from)?;
        let maybe_super_segment_root = maybe_super_segment
            .as_ref()
            .map(|super_segment| super_segment.header.root);

        if maybe_super_segment_root.as_ref() != header.consensus_parameters().super_segment_root {
            return Err(BlockVerificationError::from(
                BeaconChainBlockVerificationError::InvalidSuperSegmentRoot {
                    expected: Box::new(maybe_super_segment_root),
                    actual: Box::new(header.consensus_parameters().super_segment_root.copied()),
                },
            ));
        }

        // Verify that the solution is valid (piece verification half)
        {
            let shard_rotation_index = ShardRotationIndex::from_block_number(
                block_number,
                self.consensus_constants.shard_rotation_interval,
                self.consensus_constants.shard_rotation_delay,
            );

            check_solution_piece(
                &self.consensus_constants,
                &self.genesis_root,
                shard_rotation_index,
                &consensus_info.solution,
                header.seal,
                &header.pre_seal_hash(),
                history_size_before(&self.chain_info, block_number)?,
                |segment_index| {
                    if block_number == BlockNumber::ONE {
                        // With history size one the piece is in the genesis segment, which is in
                        // the super segment this block creates
                        maybe_super_segment
                            .as_ref()
                            .map(|super_segment| super_segment.header)
                    } else {
                        self.chain_info
                            .get_super_segment_header_for_segment_index(segment_index)
                    }
                },
            )?;
        }

        self.check_body(
            block_number,
            &parent_block_root,
            body.own_segments(),
            body.intermediate_shard_blocks(),
        )?;

        Ok(maybe_super_segment)
    }
}
