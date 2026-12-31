use crate::{BlockProducer, ClaimedSlot, FarmerSolution};
use ab_client_api::{BlockOrigin, ChainInfo};
use ab_client_block_builder::{BlockBuilder, BlockBuilderResult};
use ab_client_block_import::BlockImport;
use ab_core_primitives::block::header::{
    BeaconChainHeader, BlockHeaderConsensusInfo, OwnedBlockHeaderSeal,
};
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::{
    ShardMembershipCommitmentsRoot, SolutionVerifyStatelessParams,
};
use tracing::{error, info, trace};

/// Beacon chain block producer
#[derive(Debug)]
pub struct BeaconChainBlockProducer<BB, BI, CI> {
    block_builder: BB,
    block_import: BI,
    chain_info: CI,
}

impl<BB, BI, CI> BlockProducer for BeaconChainBlockProducer<BB, BI, CI>
where
    BB: BlockBuilder<OwnedBeaconChainBlock>,
    BI: BlockImport<OwnedBeaconChainBlock>,
    CI: ChainInfo<OwnedBeaconChainBlock>,
{
    async fn produce_block<SealBlock>(
        &mut self,
        claimed_slot: ClaimedSlot,
        best_beacon_chain_header: &BeaconChainHeader<'_>,
        seal_block: SealBlock,
    ) where
        SealBlock: AsyncFnOnce<
                (ShardMembershipCommitmentsRoot, Blake3Hash),
                Output = Option<OwnedBlockHeaderSeal>,
                CallOnceFuture: Send,
            > + Send,
    {
        let ClaimedSlot {
            slot,
            proof_of_time,
            future_proof_of_time,
            solution_parameters,
            solutions,
            checkpoints,
        } = claimed_slot;

        let maybe_farmer_solution = solutions.iter().find(|farmer_solution| {
            farmer_solution
                .solution
                .check_shard_and_solution_range(
                    &farmer_solution.farm_commitments_root,
                    slot,
                    &SolutionVerifyStatelessParams {
                        shard_index: ShardIndex::BEACON_CHAIN,
                        proof_of_time,
                        solution_range: solution_parameters.solution_range,
                        shard_membership_entropy: solution_parameters.shard_membership_entropy,
                        num_shards: solution_parameters.num_shards,
                    },
                )
                .is_ok()
        });
        let Some(&FarmerSolution {
            farm_commitments_root: _,
            solution,
        }) = maybe_farmer_solution
        else {
            trace!(%slot, "No solutions that can be used on the beacon chain");
            return;
        };

        let consensus_info = BlockHeaderConsensusInfo {
            slot,
            proof_of_time,
            future_proof_of_time,
            solution,
        };
        let shard_membership_commitments_root =
            solution.shard_membership_commitments_root(solution_parameters.shard_rotation_index);

        let best_header = best_beacon_chain_header;
        let parent_block_root = &*best_header.root();
        let (_, best_block_details) = self
            .chain_info
            .header_with_details(parent_block_root)
            .expect("Best beacon chain block is never missing during block production; qed");

        let BlockBuilderResult {
            block,
            block_details,
            extra: (),
        } = match self
            .block_builder
            .build(
                parent_block_root,
                best_header,
                &best_block_details,
                &consensus_info,
                &checkpoints,
                move |pre_seal_hash| seal_block(shard_membership_commitments_root, pre_seal_hash),
            )
            .await
        {
            Ok(block_builder_result) => block_builder_result,
            Err(error) => {
                error!(%slot, %parent_block_root, %error, "Failed to build a block");
                return;
            }
        };

        let header = block.header().header();
        info!(
            slot = %header.consensus_info.slot,
            number = %header.prefix.number,
            root = %&*header.root(),
            pre_seal_hash = %header.pre_seal_hash(),
            "🔖 Built new block",
        );

        let block_import_fut = match self
            .block_import
            .import(block, BlockOrigin::LocalBlockBuilder { block_details })
        {
            Ok(block_import_fut) => block_import_fut,
            Err(error) => {
                error!(
                    best_root = %*best_header.root(),
                    %error,
                    "Failed to queue a newly produced block for import"
                );
                return;
            }
        };

        match block_import_fut.await {
            Ok(()) => {
                // Nothing else to do
            }
            Err(error) => {
                error!(
                    best_root = %*best_header.root(),
                    %error,
                    "Failed to import a newly produced block"
                );
            }
        }
    }
}

impl<BB, BI, CI> BeaconChainBlockProducer<BB, BI, CI>
where
    BB: BlockBuilder<OwnedBeaconChainBlock>,
    BI: BlockImport<OwnedBeaconChainBlock>,
    CI: ChainInfo<OwnedBeaconChainBlock>,
{
    /// Create a new instance
    pub fn new(block_builder: BB, block_import: BI, chain_info: CI) -> Self {
        Self {
            block_builder,
            block_import,
            chain_info,
        }
    }
}
