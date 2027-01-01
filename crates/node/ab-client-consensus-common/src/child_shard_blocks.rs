//! Rules of blocks of child shards, which are intermediate and leaf shards

#[cfg(test)]
mod tests;

use crate::ConsensusConstants;
use crate::state::GlobalState;
use ab_client_api::ChainInfo;
use ab_core_primitives::block::header::owned::OwnedBeaconChainHeader;
use ab_core_primitives::block::header::{
    BeaconChainHeader, BlockHeaderBeaconChainReference, BlockHeaderConsensusInfo,
    BlockHeaderPrefix, BlockHeaderSeal, BlockHeaderWotsPlusCSeal,
};
use ab_core_primitives::block::owned::{
    OwnedBeaconChainBlock, OwnedIntermediateShardBlock, OwnedIntermediateShardBlockBuilderError,
};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::SlotNumber;
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::Solution;
use std::iter;

/// Error for [`find_referenced_beacon_chain_block()`]
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BeaconChainReferenceError {
    /// Referenced block is not on the beacon chain that the node follows.
    ///
    /// It is either on another fork or the node doesn't have it yet.
    #[error("Referenced beacon chain block {number} ({root}) is not on the best beacon chain")]
    NotOnBestChain {
        /// Block number of the referenced block
        number: BlockNumber,
        /// Block root of the referenced block
        root: BlockRoot,
    },
    /// Referenced block is older than the one that the parent block references
    #[error(
        "Referenced beacon chain block {number} is older than block {parent_number} that the \
        parent block references"
    )]
    OlderThanParentReference {
        /// Block number of the referenced block
        number: BlockNumber,
        /// Block number of the block that the parent block references
        parent_number: BlockNumber,
    },
    /// Referenced block is too recent.
    ///
    /// It is possible that the node doesn't have all beacon chain blocks that the producer of the
    /// block had.
    #[error("Referenced beacon chain block {number} is too recent, its depth is only {depth}")]
    TooRecent {
        /// Block number of the referenced block
        number: BlockNumber,
        /// Depth of the referenced block
        depth: BlockNumber,
    },
    /// Referenced block is too old
    #[error(
        "Referenced beacon chain block {number} is too old, its depth is more than {max_depth}"
    )]
    TooOld {
        /// Block number of the referenced block
        number: BlockNumber,
        /// Max depth
        max_depth: BlockNumber,
    },
}

/// Beacon chain blocks that a shard block is checked with, see
/// [`find_referenced_beacon_chain_block()`]
#[derive(Debug, Clone)]
pub struct ReferencedBeaconChainBlock {
    /// Header of the referenced block, the shard block is checked with the values that apply to
    /// the beacon chain block right after it
    pub referenced_beacon_chain_header: OwnedBeaconChainHeader,
    /// Header of the last beacon chain block with a slot below the slot of the shard block, which
    /// proof of time of the shard block must extend
    pub last_beacon_chain_header: OwnedBeaconChainHeader,
}

/// Find the beacon chain block that `reference` of a shard block at `shard_block_slot` refers to.
///
/// The block must be on the beacon chain that ends with `best_beacon_chain_block_root` and must not
/// be older than `parent_reference`, the reference of the parent of the shard block. The depth of
/// the block must be from [`ConsensusConstants::min_beacon_chain_reference_depth`] to
/// [`ConsensusConstants::max_beacon_chain_reference_depth`]. The last block with a slot below
/// `shard_block_slot` has depth 0, its parent has depth 1, and so on.
///
/// Expects (and doesn't check) that `parent_reference` is valid on the same beacon chain.
pub fn find_referenced_beacon_chain_block<BCI>(
    consensus_constants: &ConsensusConstants,
    beacon_chain_info: &BCI,
    best_beacon_chain_block_root: &BlockRoot,
    parent_reference: &BlockHeaderBeaconChainReference,
    reference: &BlockHeaderBeaconChainReference,
    shard_block_slot: SlotNumber,
) -> Result<ReferencedBeaconChainBlock, BeaconChainReferenceError>
where
    BCI: ChainInfo<OwnedBeaconChainBlock>,
{
    let BlockHeaderBeaconChainReference { number, root } = *reference;
    let min_depth = consensus_constants.min_beacon_chain_reference_depth;
    let max_depth = consensus_constants.max_beacon_chain_reference_depth;

    if number < parent_reference.number {
        return Err(BeaconChainReferenceError::OlderThanParentReference {
            number,
            parent_number: parent_reference.number,
        });
    }

    let referenced_beacon_chain_header = beacon_chain_info
        .ancestor_header(number, best_beacon_chain_block_root)
        .filter(|header| *header.root() == root)
        .ok_or(BeaconChainReferenceError::NotOnBestChain { number, root })?;

    // Count blocks after the referenced one instead of walking from the best block, which can be
    // far away during sync
    let mut last_beacon_chain_header = referenced_beacon_chain_header.clone();
    let mut depth = BlockNumber::ZERO;
    while let Some(next_header) = beacon_chain_info
        .ancestor_header(
            number + depth + BlockNumber::ONE,
            best_beacon_chain_block_root,
        )
        .filter(|next_header| next_header.header().consensus_info.slot < shard_block_slot)
    {
        if depth == max_depth {
            return Err(BeaconChainReferenceError::TooOld { number, max_depth });
        }

        depth += BlockNumber::ONE;
        last_beacon_chain_header = next_header;
    }

    if depth < min_depth {
        return Err(BeaconChainReferenceError::TooRecent { number, depth });
    }

    Ok(ReferencedBeaconChainBlock {
        referenced_beacon_chain_header,
        last_beacon_chain_header,
    })
}

/// Create block 0 of intermediate shard `shard_index`, which every node does itself.
///
/// `beacon_chain_header` is the header of the beacon chain block that created the shard, the
/// genesis block for shards that exist from the start. Block 0 has the same slot, proofs of time
/// and timestamp and references it. Everything else is like in the genesis block of the beacon
/// chain.
///
/// Returns an error if `shard_index` is not an intermediate shard.
pub fn create_first_intermediate_shard_block(
    shard_index: ShardIndex,
    beacon_chain_header: &BeaconChainHeader<'_>,
) -> Result<OwnedIntermediateShardBlock, OwnedIntermediateShardBlockBuilderError> {
    let beacon_chain_consensus_info = beacon_chain_header.consensus_info;

    let block_unsealed = OwnedIntermediateShardBlock::init(iter::empty(), iter::empty())
        .expect("Empty body is always valid; qed")
        .with_header(
            &BlockHeaderPrefix {
                number: BlockNumber::ZERO,
                shard_index,
                padding_0: [0; _],
                timestamp: beacon_chain_header.prefix.timestamp,
                parent_root: BlockRoot::default(),
                mmr_root: Blake3Hash::default(),
            },
            // TODO: Initial state once it is specified
            GlobalState::new(&[]).root(),
            &BlockHeaderConsensusInfo {
                slot: beacon_chain_consensus_info.slot,
                proof_of_time: beacon_chain_consensus_info.proof_of_time,
                future_proof_of_time: beacon_chain_consensus_info.future_proof_of_time,
                solution: Solution::genesis_solution(),
            },
            &BlockHeaderBeaconChainReference {
                number: beacon_chain_header.prefix.number,
                root: *beacon_chain_header.root(),
            },
        )?;

    Ok(block_unsealed.with_seal(BlockHeaderSeal::WotsPlusC(
        &BlockHeaderWotsPlusCSeal::default(),
    )))
}
