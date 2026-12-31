//! Block authoring implementation

#![feature(async_fn_traits, unboxed_closures)]

pub mod beacon_chain;
pub mod slot_worker;

use ab_client_consensus_common::consensus_parameters::SolutionParameters;
use ab_core_primitives::block::header::{BeaconChainHeader, OwnedBlockHeaderSeal};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotCheckpoints, PotOutput, SlotNumber};
use ab_core_primitives::solutions::{
    FarmCommitmentsRoot, ShardMembershipCommitmentsRoot, Solution,
};
use triomphe::Arc;

/// Solution received from a farmer
#[derive(Debug, Copy, Clone)]
pub struct FarmerSolution {
    /// Farm commitments root of the farm that created the solution.
    ///
    /// It decides which shards the solution can be used on and can't be computed from the solution
    /// before a block with it is sealed. It is not checked, block import rejects blocks if it is
    /// wrong.
    pub farm_commitments_root: FarmCommitmentsRoot,
    /// Solution
    pub solution: Solution,
}

/// Slot that blocks can be produced for
#[derive(Debug, Clone)]
pub struct ClaimedSlot {
    /// Slot number
    pub slot: SlotNumber,
    /// Proof of time for this slot
    pub proof_of_time: PotOutput,
    /// Future proof of time
    pub future_proof_of_time: PotOutput,
    /// Parameters that farmers searched for solutions with
    pub solution_parameters: SolutionParameters,
    /// All solutions received for the slot, at least one.
    ///
    /// Farmers search with the solution range of leaf shards, so each of them may only be usable
    /// on some shards, see [`Solution::check_shard_and_solution_range()`].
    pub solutions: Arc<[FarmerSolution]>,
    /// Proof of time checkpoints from after future proof of the parent beacon chain block to
    /// current block's future proof (inclusive) contained in the `future_proof_of_time` field
    pub checkpoints: Arc<[PotCheckpoints]>,
}

/// Block producer interface
pub trait BlockProducer: Send {
    /// Produce (build and import) a new block for the claimed slot, if any of its solutions can be
    /// used for one.
    ///
    /// `seal_block` is called with the shard membership commitments root of the farm whose solution
    /// is used, see [`Solution::shard_membership_commitments_root()`], and the pre-seal hash.
    fn produce_block<SealBlock>(
        &mut self,
        claimed_slot: ClaimedSlot,
        best_beacon_chain_header: &BeaconChainHeader<'_>,
        seal_block: SealBlock,
    ) -> impl Future<Output = ()> + Send
    where
        SealBlock: AsyncFnOnce<
                (ShardMembershipCommitmentsRoot, Blake3Hash),
                Output = Option<OwnedBlockHeaderSeal>,
                CallOnceFuture: Send,
            > + Send;
}
