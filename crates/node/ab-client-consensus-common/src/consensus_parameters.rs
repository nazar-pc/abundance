#[cfg(test)]
mod tests;

use crate::{ConsensusConstants, PotConsensusConstants};
use ab_client_api::ChainInfo;
use ab_core_primitives::block::header::{
    BeaconChainHeader, BlockHeaderConsensusParameters, BlockHeaderFixedConsensusParameters,
    BlockHeaderPotParametersChange,
};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::pieces::RecordChunk;
use ab_core_primitives::pot::{PotOutput, PotParametersChange, SlotNumber};
use ab_core_primitives::shard::NumShards;
use ab_core_primitives::solutions::{ShardMembershipEntropy, ShardRotationIndex, SolutionRange};
use std::num::NonZeroU32;

struct SolutionRanges {
    current: SolutionRange,
    next: Option<SolutionRange>,
}

struct PotInfo {
    slot_iterations: NonZeroU32,
    parameters_change: Option<PotParametersChange>,
}

/// Derived consensus parameters, to be eventually turned into
/// [`OwnedBlockHeaderConsensusParameters`]
///
/// [`OwnedBlockHeaderConsensusParameters`]: ab_core_primitives::block::header::OwnedBlockHeaderConsensusParameters
#[derive(Debug, Copy, Clone)]
pub struct DerivedConsensusParameters {
    /// Consensus parameters that are always present
    pub fixed_parameters: BlockHeaderFixedConsensusParameters,
    /// Solution range for the next block/interval (if any)
    pub next_solution_range: Option<SolutionRange>,
    /// Change of parameters to apply to the proof of time chain (if any)
    pub pot_parameters_change: Option<BlockHeaderPotParametersChange>,
}

/// Error for [`derive_consensus_parameters()`]
#[derive(Debug, thiserror::Error)]
pub enum DeriveConsensusParametersError {
    /// Failed to get ancestor header
    #[error("Failed to get ancestor header")]
    GetAncestorHeader,
}

/// A limited subset of consensus information in [`BeaconChainHeader`] for
/// [`derive_consensus_parameters()`]
#[derive(Debug, Clone, Copy)]
pub struct DeriveConsensusParametersConsensusInfo {
    /// Slot number
    pub slot: SlotNumber,
    /// Proof of time for this slot
    pub proof_of_time: PotOutput,
    /// Record chunk used in a solution
    pub solution_record_chunk: RecordChunk,
    /// Solution range of the block
    pub solution_range: SolutionRange,
}

impl DeriveConsensusParametersConsensusInfo {
    pub fn from_header(header: &BeaconChainHeader<'_>) -> Self {
        let consensus_info = header.consensus_info;

        Self {
            slot: consensus_info.slot,
            proof_of_time: consensus_info.proof_of_time,
            solution_record_chunk: consensus_info.solution.chunk,
            solution_range: header
                .consensus_parameters()
                .fixed_parameters
                .solution_range,
        }
    }
}

/// Chain info for [`derive_consensus_parameters()`].
///
/// Must have access to enough parent blocks.
pub trait DeriveConsensusParametersChainInfo: Send + Sync {
    /// Get consensus info of the block at `ancestor_block_number` on the chain ending at
    /// `descendant_block_root`.
    ///
    /// If `ancestor_block_number` is the descendant's own number, the descendant's consensus info
    /// is returned. Returns `None` if `ancestor_block_number` is higher than the descendant's
    /// number or if either block is not available.
    fn ancestor_header_consensus_info(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<DeriveConsensusParametersConsensusInfo>;
}

impl<T> DeriveConsensusParametersChainInfo for T
where
    T: ChainInfo<OwnedBeaconChainBlock>,
{
    fn ancestor_header_consensus_info(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<DeriveConsensusParametersConsensusInfo> {
        let header = self.ancestor_header(ancestor_block_number, descendant_block_root)?;

        Some(DeriveConsensusParametersConsensusInfo::from_header(
            header.header(),
        ))
    }
}

pub fn derive_consensus_parameters<BCI>(
    consensus_constants: &ConsensusConstants,
    beacon_chain_info: &BCI,
    parent_block_root: &BlockRoot,
    parent_consensus_parameters: &BlockHeaderConsensusParameters<'_>,
    parent_slot: SlotNumber,
    block_number: BlockNumber,
    slot: SlotNumber,
) -> Result<DerivedConsensusParameters, DeriveConsensusParametersError>
where
    BCI: DeriveConsensusParametersChainInfo,
{
    let solution_ranges = derive_solution_ranges(
        consensus_constants.retarget_interval,
        consensus_constants.slot_probability,
        beacon_chain_info,
        parent_block_root,
        parent_consensus_parameters.fixed_parameters.solution_range,
        parent_consensus_parameters.next_solution_range,
        block_number,
    )?;
    let pot_info = derive_pot_info(
        &consensus_constants.pot,
        beacon_chain_info,
        parent_block_root,
        parent_slot,
        parent_consensus_parameters.fixed_parameters.slot_iterations,
        parent_consensus_parameters
            .pot_parameters_change
            .copied()
            .map(PotParametersChange::from),
        block_number,
        slot,
    )?;

    Ok(DerivedConsensusParameters {
        fixed_parameters: BlockHeaderFixedConsensusParameters {
            solution_range: solution_ranges.current,
            slot_iterations: pot_info.slot_iterations,
            num_shards: parent_consensus_parameters.fixed_parameters.num_shards,
        },
        next_solution_range: solution_ranges.next,
        pot_parameters_change: pot_info
            .parameters_change
            .map(BlockHeaderPotParametersChange::from),
    })
}

/// Every block whose block number is a multiple of `retarget_interval` measures the retarget
/// interval before the last one, which ends `retarget_interval` blocks before it, starting with the
/// first block that has two whole intervals behind it.
///
/// The end of the measured interval is confirmed, since `retarget_interval` is at least
/// `block_confirmation_depth`. So blocks with the same block number have the same solution range on
/// all chains that can still be extended, and the longest of them is also the one that took the
/// most space to build.
///
/// What is adjusted is the solution range that applied during the measured interval. Adjusting the
/// current one would correct twice for the same change of space, and the solution range would
/// swing back and forth.
fn derive_solution_ranges<BCI>(
    retarget_interval: BlockNumber,
    slot_probability: (u64, u64),
    beacon_chain_info: &BCI,
    parent_block_root: &BlockRoot,
    solution_range: SolutionRange,
    next_solution_range: Option<SolutionRange>,
    block_number: BlockNumber,
) -> Result<SolutionRanges, DeriveConsensusParametersError>
where
    BCI: DeriveConsensusParametersChainInfo,
{
    if let Some(next_solution_range) = next_solution_range {
        return Ok(SolutionRanges {
            current: next_solution_range,
            next: None,
        });
    }

    let next_solution_range = if u64::from(block_number)
        .is_multiple_of(u64::from(retarget_interval))
        && let Some(interval_end_block) = block_number.checked_sub(retarget_interval)
        && let Some(interval_start_block) = interval_end_block.checked_sub(retarget_interval)
    {
        let interval_start = beacon_chain_info
            .ancestor_header_consensus_info(interval_start_block, parent_block_root)
            .ok_or(DeriveConsensusParametersError::GetAncestorHeader)?;
        let interval_end = beacon_chain_info
            .ancestor_header_consensus_info(interval_end_block, parent_block_root)
            .ok_or(DeriveConsensusParametersError::GetAncestorHeader)?;

        // The solution range only changes after the last block of an interval, so all blocks of the
        // measured interval have the solution range of its last block
        Some(interval_end.solution_range.derive_next(
            interval_end.slot.saturating_sub(interval_start.slot),
            slot_probability,
            retarget_interval,
        ))
    } else {
        None
    };

    Ok(SolutionRanges {
        current: solution_range,
        next: next_solution_range,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Explicit minimal input for better testability"
)]
fn derive_pot_info<BCI>(
    pot_consensus_constants: &PotConsensusConstants,
    beacon_chain_info: &BCI,
    parent_block_root: &BlockRoot,
    parent_slot: SlotNumber,
    parent_slot_iterations: NonZeroU32,
    parent_parameters_change: Option<PotParametersChange>,
    block_number: BlockNumber,
    slot: SlotNumber,
) -> Result<PotInfo, DeriveConsensusParametersError>
where
    BCI: DeriveConsensusParametersChainInfo,
{
    let pot_entropy_injection_interval = pot_consensus_constants.entropy_injection_interval;
    let pot_entropy_injection_lookback_depth =
        pot_consensus_constants.entropy_injection_lookback_depth;
    let pot_entropy_injection_delay = pot_consensus_constants.entropy_injection_delay;

    // Value right after parent block's slot
    let slot_iterations = if let Some(change) = &parent_parameters_change
        && change.slot <= parent_slot.saturating_add(SlotNumber::ONE)
    {
        change.slot_iterations
    } else {
        parent_slot_iterations
    };

    // The change is retained until it is included in `slot_iterations`, otherwise blocks after
    // this one would lose the number of iterations of the change if its slot is after the slot
    // right after the parent block's slot, but not after this block's slot
    let parameters_change = if let Some(change) = parent_parameters_change
        && change.slot > parent_slot.saturating_add(SlotNumber::ONE)
    {
        Some(change)
    } else {
        let lookback_in_blocks = BlockNumber::from(
            u64::from(pot_entropy_injection_interval)
                * u64::from(pot_entropy_injection_lookback_depth.get()),
        );
        let last_entropy_injection_block_number = BlockNumber::from(
            u64::from(block_number) / u64::from(pot_entropy_injection_interval)
                * u64::from(pot_entropy_injection_interval),
        );
        let maybe_entropy_source_block_number =
            last_entropy_injection_block_number.checked_sub(lookback_in_blocks);

        // Inject entropy every `pot_entropy_injection_interval` blocks
        if last_entropy_injection_block_number == block_number
            && let Some(entropy_source_block_number) = maybe_entropy_source_block_number
            && entropy_source_block_number > BlockNumber::ZERO
        {
            let entropy = {
                let consensus_info = beacon_chain_info
                    .ancestor_header_consensus_info(entropy_source_block_number, parent_block_root)
                    .ok_or(DeriveConsensusParametersError::GetAncestorHeader)?;

                consensus_info
                    .proof_of_time
                    .derive_pot_entropy(&consensus_info.solution_record_chunk)
            };

            let target_slot = slot
                .checked_add(pot_entropy_injection_delay)
                .unwrap_or(SlotNumber::MAX);

            Some(PotParametersChange {
                slot: target_slot,
                // TODO: A mechanism to increase (not decrease!) number of iterations if slots
                //  are created too frequently on long enough timescale, maybe based on the same
                //  lookback depth as entropy (would be the cleanest and easiest to explain)
                slot_iterations,
                entropy,
            })
        } else {
            None
        }
    };

    Ok(PotInfo {
        slot_iterations,
        parameters_change,
    })
}

/// Chain info for [`derive_solution_parameters()`].
///
/// Must have access to enough parent blocks.
pub trait ShardMembershipEntropySourceChainInfo: Send + Sync {
    /// Get proof of time of the block at `ancestor_block_number` on the chain ending at
    /// `descendant_block_root`.
    ///
    /// If `ancestor_block_number` is the descendant's own number, the descendant's proof of time
    /// is returned. Returns `None` if `ancestor_block_number` is higher than the descendant's
    /// number or if either block is not available.
    fn ancestor_header_proof_of_time(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<PotOutput>;
}

impl<T> ShardMembershipEntropySourceChainInfo for T
where
    T: ChainInfo<OwnedBeaconChainBlock>,
{
    fn ancestor_header_proof_of_time(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<PotOutput> {
        let header =
            ChainInfo::ancestor_header(self, ancestor_block_number, descendant_block_root)?;
        Some(header.header().consensus_info.proof_of_time)
    }
}

/// Error for [`derive_solution_parameters()`]
#[derive(Debug, thiserror::Error)]
pub enum ShardMembershipEntropySourceError {
    /// Failed to find a beacon chain block with the shard membership entropy source
    #[error(
        "Failed to find a beacon chain block {block_number} with the shard membership entropy \
        source"
    )]
    FailedToFindBeaconChainBlock {
        /// Entropy source block number
        block_number: BlockNumber,
    },
}

/// Find shard membership entropy for a shard rotation.
///
/// The entropy source block of the rotation is looked up among the ancestors of
/// `parent_block_root`, on the chain that the block being built or verified extends. The rotation
/// of a beacon chain block is [`ShardRotationIndex::from_block_number()`].
fn shard_membership_entropy_source<BCI>(
    shard_rotation_index: ShardRotationIndex,
    parent_block_root: &BlockRoot,
    shard_rotation_interval: BlockNumber,
    beacon_chain_info: &BCI,
) -> Result<ShardMembershipEntropy, ShardMembershipEntropySourceError>
where
    BCI: ShardMembershipEntropySourceChainInfo,
{
    let entropy_source_block_number =
        shard_rotation_index.entropy_source_block_number(shard_rotation_interval);

    let proof_of_time = beacon_chain_info
        .ancestor_header_proof_of_time(entropy_source_block_number, parent_block_root)
        .ok_or(
            ShardMembershipEntropySourceError::FailedToFindBeaconChainBlock {
                block_number: entropy_source_block_number,
            },
        )?;

    Ok(proof_of_time.shard_membership_entropy())
}

/// Parameters a solution depends on in addition to the slot and its proof of time, see
/// [`derive_solution_parameters()`]
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct SolutionParameters {
    /// Solution range of the beacon chain
    pub solution_range: SolutionRange,
    /// Number of shards in the network
    pub num_shards: NumShards,
    /// Shard rotation
    pub shard_rotation_index: ShardRotationIndex,
    /// Shard membership entropy of the shard rotation
    pub shard_membership_entropy: ShardMembershipEntropy,
}

/// Derive parameters of solutions for the child of the beacon chain block with `parent_header`.
///
/// Blocks of intermediate and leaf shards that reference the beacon chain block use the same
/// parameters.
pub fn derive_solution_parameters<BCI>(
    consensus_constants: &ConsensusConstants,
    beacon_chain_info: &BCI,
    parent_header: &BeaconChainHeader<'_>,
) -> Result<SolutionParameters, ShardMembershipEntropySourceError>
where
    BCI: ShardMembershipEntropySourceChainInfo,
{
    let parent_consensus_parameters = parent_header.consensus_parameters();

    let shard_rotation_index = ShardRotationIndex::from_block_number(
        parent_header.prefix.number + BlockNumber::ONE,
        consensus_constants.shard_rotation_interval,
        consensus_constants.shard_rotation_delay,
    );
    let shard_membership_entropy = shard_membership_entropy_source(
        shard_rotation_index,
        &parent_header.root(),
        consensus_constants.shard_rotation_interval,
        beacon_chain_info,
    )?;

    Ok(SolutionParameters {
        solution_range: parent_consensus_parameters
            .next_solution_range
            .unwrap_or(parent_consensus_parameters.fixed_parameters.solution_range),
        num_shards: parent_consensus_parameters.fixed_parameters.num_shards,
        shard_rotation_index,
        shard_membership_entropy,
    })
}
