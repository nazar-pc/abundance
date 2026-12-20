#[cfg(test)]
mod tests;

use crate::shared::{BlockSlots, check_block_size, derive_block_slots};
use crate::{BlockVerification, BlockVerificationError, GenericHeader};
use ab_client_api::{BeaconChainInfo, BlockOrigin, ChainSyncStatus};
use ab_client_consensus_common::ConsensusConstants;
use ab_client_consensus_common::consensus_parameters::{
    CheckShardSegmentsError, DeriveConsensusParametersChainInfo, DeriveConsensusParametersError,
    DeriveSuperSegmentForBlockError, ShardMembershipEntropySourceChainInfo, check_shard_segments,
    derive_consensus_parameters, derive_super_segment_for_block, shard_membership_entropy_source,
};
use ab_client_proof_of_time::PotNextSlotInput;
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::body::{IntermediateShardBlocksInfo, OwnSegments};
use ab_core_primitives::block::header::{
    BeaconChainHeader, BlockHeaderPrefix, OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotCheckpoints, PotOutput, PotParametersChange, SlotNumber};
use ab_core_primitives::replot_schedule::{
    ReplotPeriodEntropy, ReplotPeriodIndex, ReplotPositionKey,
};
use ab_core_primitives::sectors::SectorId;
use ab_core_primitives::segments::{HistorySize, SegmentIndex, SuperSegment, SuperSegmentRoot};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::{
    ShardRotationIndex, SolutionVerifyError, SolutionVerifyPieceParams,
    SolutionVerifyStatelessParams,
};
use ab_proof_of_space::Table;
use rand::prelude::*;
use rayon::prelude::*;
use std::future::ready;
use std::iter;
use std::marker::PhantomData;
use std::time::SystemTime;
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
        error: CheckShardSegmentsError,
    },
    /// Invalid consensus parameters
    #[error("Invalid consensus parameters: expected {expected:?}, actual {actual:?}")]
    InvalidConsensusParameters {
        /// Expected consensus parameters
        expected: Box<OwnedBlockHeaderConsensusParameters>,
        /// Actual consensus parameters
        actual: Box<OwnedBlockHeaderConsensusParameters>,
    },
    /// Missing a super segment in the first block
    #[error("Missing super segment in the first block")]
    MissingSuperSegmentInFirstBlock,
    /// Previous super segment header not found
    #[error("Previous super segment header not found")]
    PreviousSuperSegmentHeaderNotFound,
    /// Super segment of the solution's piece not found
    #[error("Super segment of the solution's piece in segment {segment_index} not found")]
    SolutionSuperSegmentNotFound {
        /// Segment index of the piece the solution's sector requires
        segment_index: SegmentIndex,
    },
    /// Super segment with the entropy of a replot period not found
    #[error(
        "Super segment with the entropy of replot period {period_index} (segment {segment_index}) \
        not found"
    )]
    PeriodEntropyNotFound {
        /// Index of the replot period
        period_index: ReplotPeriodIndex,
        /// Segment index whose super segment root is the entropy of the period
        segment_index: SegmentIndex,
    },
    /// Super segment in which history reached the next replot point of the solution's sector not
    /// found
    #[error(
        "Super segment in which history reached the next replot point (segment {segment_index}) \
        not found"
    )]
    ReplotPointSuperSegmentNotFound {
        /// Index of the segment before the next replot point
        segment_index: SegmentIndex,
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
    /// Invalid proof of time
    #[error("Invalid proof of time")]
    InvalidProofOfTime,
    /// Solution error
    #[error("Solution error: {error}")]
    SolutionError {
        /// Solution error
        #[from]
        error: SolutionVerifyError,
    },
}

impl From<BeaconChainBlockVerificationError> for BlockVerificationError {
    #[inline(always)]
    fn from(error: BeaconChainBlockVerificationError) -> Self {
        Self::Custom {
            error: error.into(),
        }
    }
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
fn is_below_archiving_point(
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
    // future slots.
    //
    // The first block after genesis is a special case and is handled separately here.
    if !(u64::from(slots_between_blocks) == checkpoints.len() as u64
        || (parent_slot == SlotNumber::ZERO && u64::from(future_slot) == checkpoints.len() as u64))
    {
        return Err(BlockVerificationError::from(
            BeaconChainBlockVerificationError::InvalidPotCheckpoints,
        ));
    }

    let mut pot_input = if parent_slot == SlotNumber::ZERO {
        PotNextSlotInput {
            slot: parent_slot + SlotNumber::ONE,
            slot_iterations: parent_consensus_parameters.fixed_parameters.slot_iterations,
            seed: pot_verifier.genesis_seed(),
        }
    } else {
        // Calculate slot iterations as of parent future slot
        let slot_iterations = parent_pot_parameters_change
            .and_then(|parameters_change| {
                (parameters_change.slot <= parent_future_slot)
                    .then_some(parameters_change.slot_iterations)
            })
            .unwrap_or(parent_consensus_parameters.fixed_parameters.slot_iterations);
        // Derive inputs to the slot, which follows the parent future slot
        PotNextSlotInput::derive(
            slot_iterations,
            parent_future_slot,
            parent_future_proof_of_time,
            &parent_pot_parameters_change,
        )
    };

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
        let pot_input = if parent_slot == SlotNumber::ZERO {
            PotNextSlotInput {
                slot: parent_slot + SlotNumber::ONE,
                slot_iterations: parent_consensus_parameters.fixed_parameters.slot_iterations,
                seed: pot_verifier.genesis_seed(),
            }
        } else {
            // Calculate slot iterations as of the parent slot
            let slot_iterations = parent_pot_parameters_change
                .and_then(|parameters_change| {
                    (parameters_change.slot <= parent_slot)
                        .then_some(parameters_change.slot_iterations)
                })
                .unwrap_or(parent_consensus_parameters.fixed_parameters.slot_iterations);
            // Derive inputs to the slot, which follows the parent slot
            PotNextSlotInput::derive(
                slot_iterations,
                parent_slot,
                parent_proof_of_time,
                &parent_pot_parameters_change,
            )
        };

        if !pot_verifier.is_output_valid(
            pot_input,
            slots_between_blocks,
            proof_of_time,
            parent_pot_parameters_change,
        ) {
            return Err(BlockVerificationError::from(
                BeaconChainBlockVerificationError::InvalidProofOfTime,
            ));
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

impl<PosTable, CI, CSS> BlockVerification<OwnedBeaconChainBlock, Option<SuperSegment>>
    for BeaconChainBlockVerification<PosTable, CI, CSS>
where
    PosTable: Table,
    CI: BeaconChainInfo,
    CSS: ChainSyncStatus,
{
    #[inline(always)]
    fn verify_concurrent<BCI>(
        &self,
        parent_header: &GenericHeader<'_, OwnedBeaconChainBlock>,
        parent_block_mmr_root: &Blake3Hash,
        block: &OwnedBeaconChainBlock,
        origin: &BlockOrigin,
        beacon_chain_info: &BCI,
    ) -> impl Future<Output = Result<(), BlockVerificationError>>
    where
        BCI: DeriveConsensusParametersChainInfo + ShardMembershipEntropySourceChainInfo,
    {
        ready(self.verify_concurrent(
            parent_header,
            parent_block_mmr_root,
            block,
            origin,
            beacon_chain_info,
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

    fn check_header_prefix(
        &self,
        parent_header_prefix: &BlockHeaderPrefix,
        parent_block_mmr_root: &Blake3Hash,
        header_prefix: &BlockHeaderPrefix,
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

        if header_prefix.timestamp
            > timestamp_now.saturating_add(self.consensus_constants.max_block_timestamp_drift)
        {
            return Err(BlockVerificationError::TimestampTooFarInTheFuture);
        }

        Ok(())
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
        let expected_segment_headers = self.chain_info.segment_headers_for_block(block_number);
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

        // TODO: Check headers of intermediate shard blocks included in the body, like continuity of
        //  their block numbers and parent links

        check_shard_segments(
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
        let consensus_parameters = header.consensus_parameters();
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

        self.check_header_prefix(parent_header.prefix, parent_block_mmr_root, header.prefix)?;

        self.check_consensus_parameters_concurrent(
            &parent_block_root,
            parent_header,
            header,
            beacon_chain_info,
        )?;

        // Find shard membership entropy for the slot
        let shard_rotation_index = ShardRotationIndex::from_block_number(
            block_number,
            self.consensus_constants.shard_rotation_interval,
            self.consensus_constants.shard_rotation_delay,
        );
        let shard_membership_entropy = shard_membership_entropy_source(
            shard_rotation_index,
            &parent_block_root,
            self.consensus_constants.shard_rotation_interval,
            beacon_chain_info,
        )?;

        // Verify that the solution is valid (stateless half)
        consensus_info
            .solution
            .verify_stateless::<PosTable>(
                slot,
                &self.genesis_root,
                shard_rotation_index,
                header.seal,
                &header.pre_seal_hash(),
                &SolutionVerifyStatelessParams {
                    shard_index: ShardIndex::BEACON_CHAIN,
                    proof_of_time: consensus_info.proof_of_time,
                    solution_range: consensus_parameters.fixed_parameters.solution_range,
                    shard_membership_entropy,
                    num_shards: consensus_parameters.fixed_parameters.num_shards,
                },
            )
            .map_err(BeaconChainBlockVerificationError::from)?;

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
            // TODO: Query it from an actual chain
            let max_pieces_in_sector = 1000;

            let shard_rotation_index = ShardRotationIndex::from_block_number(
                block_number,
                self.consensus_constants.shard_rotation_interval,
                self.consensus_constants.shard_rotation_delay,
            );
            let pre_seal_hash = header.pre_seal_hash();
            // Only used to look up the inputs of piece verification, which recomputes the root
            // from the solution and the seal itself
            let farm_commitments_root = consensus_info
                .solution
                .farm_commitments_root(
                    &self.genesis_root,
                    shard_rotation_index,
                    header.seal,
                    &pre_seal_hash,
                )
                .ok_or(BeaconChainBlockVerificationError::from(
                    SolutionVerifyError::InvalidSeal,
                ))?;

            let replot_schedule = &self.consensus_constants.replot_schedule;
            let solution = &consensus_info.solution;

            let (
                current_history_size,
                solution_super_segment_header,
                period_entropy,
                next_period_entropy,
                replot_point_block_number,
            ) = if block_number == BlockNumber::ONE {
                // With history size one the piece is in the genesis segment, which is in the super
                // segment this block creates
                let latest_super_segment = maybe_super_segment
                    .as_ref()
                    .ok_or(BeaconChainBlockVerificationError::MissingSuperSegmentInFirstBlock)?;

                // At current history size one the sector can only be at history size one, which
                // is valid for every sector index without period entropies
                (
                    HistorySize::ONE,
                    latest_super_segment.header,
                    None,
                    None,
                    None,
                )
            } else {
                let max_segment_index = self
                    .chain_info
                    .previous_super_segment_header(block_number)
                    .ok_or(BeaconChainBlockVerificationError::PreviousSuperSegmentHeaderNotFound)?
                    .max_segment_index
                    .as_inner();
                let current_history_size = HistorySize::from(max_segment_index);

                let segment_index = SectorId::new(
                    &solution.identity_hash,
                    &farm_commitments_root,
                    solution.sector_index,
                    solution.history_size,
                )
                .derive_piece_index(
                    solution.piece_offset,
                    solution.history_size,
                    max_pieces_in_sector,
                    self.consensus_constants.recent_segments,
                    self.consensus_constants.recent_history_fraction,
                )
                .segment_index();
                let solution_super_segment_header = self
                    .chain_info
                    .get_super_segment_header_for_segment_index(segment_index)
                    .ok_or(
                        BeaconChainBlockVerificationError::SolutionSuperSegmentNotFound {
                            segment_index,
                        },
                    )?;

                // Entropy segments of periods that have started are below the current history
                // size, so their super segments must exist
                let started_period_entropy = |period_index: ReplotPeriodIndex| -> Result<
                    Option<ReplotPeriodEntropy>,
                    BeaconChainBlockVerificationError,
                > {
                    if !period_index.has_started(current_history_size) {
                        return Ok(None);
                    }

                    let segment_index = replot_schedule.entropy_segment_index(period_index);
                    let super_segment_header = self
                        .chain_info
                        .get_super_segment_header_for_segment_index(segment_index)
                        .ok_or(BeaconChainBlockVerificationError::PeriodEntropyNotFound {
                            period_index,
                            segment_index,
                        })?;

                    Ok(Some(ReplotPeriodEntropy::from(super_segment_header.root)))
                };
                let period_index = ReplotPeriodIndex::from_history_size(solution.history_size);
                let period_entropy = started_period_entropy(period_index)?;
                let next_period_entropy =
                    if let Some(next_period_index) = period_index.checked_next() {
                        started_period_entropy(next_period_index)?
                    } else {
                        None
                    };

                // The grace is counted from the block that includes the super segment in which
                // history reached the next replot point, which is below the current history size.
                // If the next replot point can't be determined, the sector is invalid and piece
                // verification rejects it with the same error, so it is ignored here.
                let replot_point_block_number = if let Ok(Some(next_point)) =
                    ReplotPositionKey::derive(&farm_commitments_root).next_replot_point(
                        solution.sector_index,
                        solution.history_size,
                        current_history_size,
                        period_entropy.as_ref(),
                        next_period_entropy.as_ref(),
                    )
                    && next_point <= current_history_size
                {
                    let segment_index = next_point.segment_index();
                    let super_segment_header = self
                        .chain_info
                        .get_super_segment_header_for_segment_index(segment_index)
                        .ok_or(
                            BeaconChainBlockVerificationError::ReplotPointSuperSegmentNotFound {
                                segment_index,
                            },
                        )?;

                    Some(
                        super_segment_header
                            .target_beacon_chain_block_number
                            .as_inner(),
                    )
                } else {
                    None
                };

                (
                    current_history_size,
                    solution_super_segment_header,
                    period_entropy,
                    next_period_entropy,
                    replot_point_block_number,
                )
            };

            solution
                .verify_piece(
                    &self.genesis_root,
                    shard_rotation_index,
                    header.seal,
                    &pre_seal_hash,
                    &SolutionVerifyPieceParams {
                        max_pieces_in_sector,
                        super_segment_root: solution_super_segment_header.root,
                        num_segments: solution_super_segment_header.num_segments,
                        max_segment_index: solution_super_segment_header
                            .max_segment_index
                            .as_inner(),
                        recent_segments: self.consensus_constants.recent_segments,
                        recent_history_fraction: self.consensus_constants.recent_history_fraction,
                        replot_schedule: *replot_schedule,
                        current_history_size,
                        block_number,
                        period_entropy,
                        next_period_entropy,
                        replot_point_block_number,
                    },
                )
                .map_err(BeaconChainBlockVerificationError::from)?;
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
