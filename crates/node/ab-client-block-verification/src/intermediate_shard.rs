#[cfg(all(test, not(miri)))]
mod tests;

use crate::shared::{
    check_block_size, check_child_shard_proof_of_time, check_header_prefix, check_own_segments,
    check_solution_piece, history_size_before, is_below_archiving_point,
};
use crate::{
    BlockVerification, BlockVerificationError, ChildShardBlockVerification, GenericHeader,
    VerificationChainInfo,
};
use ab_client_api::{BeaconChainInfo, BlockOrigin, ChainInfo};
use ab_client_consensus_common::ConsensusConstants;
use ab_client_consensus_common::child_shard_blocks::{
    ReferencedBeaconChainBlock, find_referenced_beacon_chain_block,
};
use ab_client_consensus_common::consensus_parameters::{
    SolutionParameters, derive_solution_parameters,
};
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::body::OwnSegments;
use ab_core_primitives::block::header::IntermediateShardHeader;
use ab_core_primitives::block::header::owned::OwnedBeaconChainHeader;
use ab_core_primitives::block::owned::OwnedIntermediateShardBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionVerifyStatelessParams};
use ab_proof_of_space::Table;
use std::future::ready;
use std::marker::PhantomData;
use tracing::{debug, trace};

/// Verification of blocks of an intermediate shard.
///
/// The beacon chain reference and proof of time are checked against the best beacon chain at the
/// time of verification, so a block may become invalid if it changes later. All other checks only
/// depend on the referenced beacon chain block itself, and their results stay the same.
#[derive(Debug)]
pub struct IntermediateShardBlockVerification<PosTable, CI, BCI> {
    consensus_constants: ConsensusConstants,
    beacon_chain_genesis_root: BlockRoot,
    pot_verifier: PotVerifier,
    chain_info: CI,
    beacon_chain_info: BCI,
    _pos_table: PhantomData<PosTable>,
}

impl<PosTable, CI, BCI> BlockVerification<OwnedIntermediateShardBlock, ()>
    for IntermediateShardBlockVerification<PosTable, CI, BCI>
where
    PosTable: Table,
    CI: ChainInfo<OwnedIntermediateShardBlock>,
    BCI: BeaconChainInfo,
{
    #[inline(always)]
    fn verify_concurrent<VCI>(
        &self,
        parent_header: &GenericHeader<'_, OwnedIntermediateShardBlock>,
        parent_block_mmr_root: &Blake3Hash,
        block: &OwnedIntermediateShardBlock,
        origin: &BlockOrigin,
        _verification_chain_info: &VCI,
    ) -> impl Future<Output = Result<(), BlockVerificationError>>
    where
        VCI: VerificationChainInfo<OwnedIntermediateShardBlock>,
    {
        ready(self.verify_concurrent(parent_header, parent_block_mmr_root, block, origin))
    }

    #[inline(always)]
    fn verify_sequential(
        &self,
        parent_header: &GenericHeader<'_, OwnedIntermediateShardBlock>,
        block: &OwnedIntermediateShardBlock,
        origin: &BlockOrigin,
    ) -> impl Future<Output = Result<(), BlockVerificationError>> {
        ready(self.verify_sequential(parent_header, block, origin))
    }
}

impl<PosTable, CI, BCI> ChildShardBlockVerification<OwnedIntermediateShardBlock>
    for IntermediateShardBlockVerification<PosTable, CI, BCI>
where
    PosTable: Table,
    CI: ChainInfo<OwnedIntermediateShardBlock>,
    BCI: BeaconChainInfo,
{
    #[inline(always)]
    fn verify_on_best_beacon_chain(
        &self,
        parent_header: &GenericHeader<'_, OwnedIntermediateShardBlock>,
        header: &GenericHeader<'_, OwnedIntermediateShardBlock>,
    ) -> Result<(), BlockVerificationError> {
        self.check_reference_and_proof_of_time(parent_header, header)
            .map(|_referenced_beacon_chain_header| ())
    }
}

impl<PosTable, CI, BCI> IntermediateShardBlockVerification<PosTable, CI, BCI>
where
    PosTable: Table,
    CI: ChainInfo<OwnedIntermediateShardBlock>,
    BCI: BeaconChainInfo,
{
    /// Create a new instance.
    ///
    /// `pot_verifier` must be the one that the beacon chain uses, since proofs of time of shard
    /// blocks are only compared with the ones it verified.
    #[inline(always)]
    pub fn new(
        consensus_constants: ConsensusConstants,
        beacon_chain_genesis_root: BlockRoot,
        pot_verifier: PotVerifier,
        chain_info: CI,
        beacon_chain_info: BCI,
    ) -> Self {
        Self {
            consensus_constants,
            beacon_chain_genesis_root,
            pot_verifier,
            chain_info,
            beacon_chain_info,
            _pos_table: PhantomData,
        }
    }

    /// Check the beacon chain reference and proof of time of a block against the best beacon chain,
    /// returns the header of the referenced beacon chain block
    fn check_reference_and_proof_of_time(
        &self,
        parent_header: &IntermediateShardHeader<'_>,
        header: &IntermediateShardHeader<'_>,
    ) -> Result<OwnedBeaconChainHeader, BlockVerificationError> {
        let consensus_info = header.consensus_info;
        let ReferencedBeaconChainBlock {
            referenced_beacon_chain_header,
            last_beacon_chain_header,
        } = find_referenced_beacon_chain_block(
            &self.consensus_constants,
            &self.beacon_chain_info,
            &self.beacon_chain_info.best_root(),
            parent_header.beacon_chain_reference(),
            header.beacon_chain_reference(),
            consensus_info.slot,
        )?;

        check_child_shard_proof_of_time(
            &self.pot_verifier,
            self.consensus_constants.block_authoring_delay,
            last_beacon_chain_header.header(),
            consensus_info.slot,
            consensus_info.proof_of_time,
            consensus_info.future_proof_of_time,
        )?;

        Ok(referenced_beacon_chain_header)
    }

    fn check_body(
        &self,
        block_number: BlockNumber,
        own_segments: Option<OwnSegments<'_>>,
    ) -> Result<(), BlockVerificationError> {
        check_own_segments(
            &self.chain_info.segment_headers_for_block(block_number),
            own_segments,
        )?;

        // TODO: Check leaf shard blocks included in the body once leaf shards exist: their headers,
        //  like continuity of block numbers and parent links, and their segments.
        //  `check_beacon_chain_shard_segments()` can't be used for that, its rules depend on super
        //  segments.

        Ok(())
    }

    fn verify_concurrent(
        &self,
        parent_header: &IntermediateShardHeader<'_>,
        parent_block_mmr_root: &Blake3Hash,
        block: &OwnedIntermediateShardBlock,
        _origin: &BlockOrigin,
    ) -> Result<(), BlockVerificationError> {
        let header = block.header.header();

        trace!(header = ?header, "Verify concurrent");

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

        let parent_slot = parent_header.consensus_info.slot;
        if slot <= parent_slot {
            return Err(BlockVerificationError::InvalidSlot { slot, parent_slot });
        }

        let referenced_beacon_chain_header =
            self.check_reference_and_proof_of_time(parent_header, header)?;

        let SolutionParameters {
            solution_range,
            num_shards,
            shard_rotation_index,
            shard_membership_entropy,
        } = derive_solution_parameters(
            &self.consensus_constants,
            &self.beacon_chain_info,
            referenced_beacon_chain_header.header(),
        )?;

        // Verify that the solution is valid (stateless half)
        consensus_info.solution.verify_stateless::<PosTable>(
            slot,
            &self.beacon_chain_genesis_root,
            shard_rotation_index,
            header.seal,
            &header.pre_seal_hash(),
            &SolutionVerifyStatelessParams {
                shard_index: header.prefix.shard_index,
                proof_of_time: consensus_info.proof_of_time,
                solution_range,
                shard_membership_entropy,
                num_shards,
            },
        )?;

        // TODO: Do something about equivocation?

        Ok(())
    }

    fn verify_sequential(
        &self,
        _parent_header: &IntermediateShardHeader<'_>,
        block: &OwnedIntermediateShardBlock,
        _origin: &BlockOrigin,
    ) -> Result<(), BlockVerificationError> {
        let header = block.header.header();

        trace!(header = ?header, "Verify sequential");

        let block_number = header.prefix.number;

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
            // TODO: Query it from the state of the beacon chain at the referenced block
            let max_block_size = 5 * 1024 * 1024;

            check_block_size(block, max_block_size)?;
        }

        // Verify that the solution is valid (piece verification half) with the values that apply to
        // the beacon chain block right after the referenced one
        {
            let beacon_chain_block_number =
                header.beacon_chain_reference().number + BlockNumber::ONE;

            check_solution_piece(
                &self.consensus_constants,
                &self.beacon_chain_genesis_root,
                ShardRotationIndex::from_block_number(
                    beacon_chain_block_number,
                    self.consensus_constants.shard_rotation_interval,
                    self.consensus_constants.shard_rotation_delay,
                ),
                &header.consensus_info.solution,
                header.seal,
                &header.pre_seal_hash(),
                history_size_before(&self.beacon_chain_info, beacon_chain_block_number)?,
                |segment_index| {
                    self.beacon_chain_info
                        .get_super_segment_header_for_segment_index(segment_index)
                },
            )?;
        }

        self.check_body(block_number, block.body.body().own_segments())?;

        Ok(())
    }
}
