#![cfg_attr(all(test, not(miri)), feature(const_convert, const_trait_impl))]

pub mod beacon_chain;
pub mod intermediate_shard;
mod shared;
// Plotting takes too long under Miri
#[cfg(all(test, not(miri)))]
mod test_utils;

use ab_client_api::BlockOrigin;
use ab_client_consensus_common::child_shard_blocks::BeaconChainReferenceError;
use ab_client_consensus_common::consensus_parameters::ShardMembershipEntropySourceError;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::SlotNumber;
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentIndex, SegmentRoot};
use ab_core_primitives::solutions::SolutionVerifyError;

type GenericHeader<'a, Block> =
    <<Block as GenericOwnedBlock>::Header as GenericOwnedBlockHeader>::Header<'a>;

/// Error for [`BlockVerification`]
#[derive(Debug, thiserror::Error)]
pub enum BlockVerificationError {
    /// Block is below the archiving point.
    ///
    /// The block being verified is at or below the block number of the block that the next best
    /// block (the child of the current best block) confirms, so it is a fork that can't become a
    /// part of the best chain anymore, see [`ConsensusConstants::block_confirmation_depth`].
    ///
    /// [`ConsensusConstants::block_confirmation_depth`]: ab_client_consensus_common::ConsensusConstants::block_confirmation_depth
    #[error("Block is below archiving point")]
    BelowArchivingPoint,
    /// Block is larger than the max block size
    #[error("Block is too large: {size} bytes, max block size is {max_block_size} bytes")]
    BlockTooLarge {
        /// Size of the block, see [`GenericOwnedBlock::size()`]
        size: u32,
        /// Max block size
        max_block_size: u32,
    },
    /// Invalid header prefix
    #[error("Invalid header prefix")]
    InvalidHeaderPrefix,
    /// Timestamp too far in the future
    #[error("Timestamp too far in the future")]
    TimestampTooFarInTheFuture,
    /// Invalid slot.
    ///
    /// The slot must be above the parent block's slot, and adding the block authoring delay to it
    /// must not overflow.
    #[error("Invalid slot {slot} (parent slot {parent_slot})")]
    InvalidSlot {
        /// Block's slot
        slot: SlotNumber,
        /// Parent block's slot
        parent_slot: SlotNumber,
    },
    /// Invalid own segments
    #[error("Invalid own segments")]
    InvalidOwnSegments {
        /// Expected first local segment index (correct)
        expected_first_local_segment_index: Option<LocalSegmentIndex>,
        /// Expected segment roots (correct)
        expected_segment_roots: Vec<SegmentRoot>,
        /// Actual first local segment index (invalid)
        actual_first_local_segment_index: Option<LocalSegmentIndex>,
        /// Actual segment roots (invalid)
        actual_segment_roots: Vec<SegmentRoot>,
    },
    /// Invalid beacon chain reference of an intermediate or leaf shard block
    #[error("Invalid beacon chain reference: {error}")]
    InvalidBeaconChainReference {
        /// Low-level error
        #[from]
        error: BeaconChainReferenceError,
    },
    /// Invalid proof of time
    #[error("Invalid proof of time")]
    InvalidProofOfTime,
    /// Proof of time up to the future slot of an intermediate or leaf shard block was not verified
    /// yet.
    ///
    /// This doesn't mean that the block is invalid, see [`BlockVerification::verify_concurrent()`].
    #[error("Proof of time up to the future slot of the block was not verified yet")]
    UnknownProofOfTime,
    /// Super segment header that the history size is derived from not found
    #[error("Previous super segment header not found")]
    PreviousSuperSegmentHeaderNotFound,
    /// Super segment of the solution's piece not found
    #[error("Super segment of the solution's piece in segment {segment_index} not found")]
    SolutionSuperSegmentNotFound {
        /// Segment index of the piece the solution's sector requires
        segment_index: SegmentIndex,
    },
    /// Solution error
    #[error("Solution error: {error}")]
    SolutionError {
        /// Solution error
        #[from]
        error: SolutionVerifyError,
    },
    /// Shard membership entropy source error
    #[error("Shard membership entropy source error: {error}")]
    ShardMembershipEntropySource {
        /// Low-level error
        #[from]
        error: ShardMembershipEntropySourceError,
    },
    /// Custom verification error
    #[error("Custom verification error: {error}")]
    Custom {
        /// Custom block verification error
        #[from]
        error: anyhow::Error,
    },
}

/// Chain of a shard that blocks are verified with. It may end with blocks that are being imported,
/// which are not in the database yet.
pub trait VerificationChainInfo<Block>: Send + Sync
where
    Block: GenericOwnedBlock,
{
    /// Like [`ChainInfo::ancestor_header()`], but the chain may end with blocks that are being
    /// imported.
    ///
    /// Block numbers of blocks being imported aren't verified yet. On a chain where one of them is
    /// invalid, the result may not match the description of [`ChainInfo::ancestor_header()`], which
    /// only changes the error that verification of that chain fails with.
    ///
    /// [`ChainInfo::ancestor_header()`]: ab_client_api::ChainInfo::ancestor_header
    fn ancestor_header(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<Block::Header>;
}

/// Block verification interface
pub trait BlockVerification<Block, ExtraBlockVerificationDetails>: Send + Sync
where
    Block: GenericOwnedBlock,
{
    /// Verify the provided block, typically as part of the block import, without executing it.
    ///
    /// This method can be called concurrently even for interdependent blocks.
    ///
    /// Expects (and doesn't check) that `parent_header` corresponds to the block's parent root.
    ///
    /// Since verification doesn't execute the block, the state root is ignored and needs to be
    /// checked separately after/if the block is re-executed.
    ///
    /// Blocks of intermediate and leaf shards don't contain proof of time checkpoints. The caller
    /// must make sure that proof of time up to the future slot of the block is verified already,
    /// for example, by requesting missing checkpoints from the node that the block comes from.
    /// Otherwise, verification fails with [`BlockVerificationError::UnknownProofOfTime`] and can be
    /// repeated later.
    ///
    /// `verification_chain_info` is the chain of the same shard as the block. It includes the
    /// parent block, which may still be imported. In contrast, intermediate and leaf shard blocks
    /// can only reference beacon chain blocks that are imported already.
    fn verify_concurrent<VCI>(
        &self,
        parent_header: &GenericHeader<'_, Block>,
        parent_block_mmr_root: &Blake3Hash,
        block: &Block,
        origin: &BlockOrigin,
        verification_chain_info: &VCI,
    ) -> impl Future<Output = Result<(), BlockVerificationError>> + Send
    where
        VCI: VerificationChainInfo<Block>;

    /// Complementary to [`Self::verify_concurrent()`] that expects the parent block to be already
    /// successfully imported.
    fn verify_sequential(
        &self,
        parent_header: &GenericHeader<'_, Block>,
        block: &Block,
        origin: &BlockOrigin,
    ) -> impl Future<Output = Result<ExtraBlockVerificationDetails, BlockVerificationError>> + Send;
}

/// Extension of [`BlockVerification`] for blocks of child shards, which are intermediate and leaf
/// shards
pub trait ChildShardBlockVerification<Block>: BlockVerification<Block, ()>
where
    Block: GenericOwnedBlock,
{
    /// Repeat the checks of [`BlockVerification::verify_concurrent()`] that depend on the best
    /// beacon chain: the beacon chain reference and proof of time.
    ///
    /// Results of all other checks stay the same when the best beacon chain changes, so this is
    /// sufficient to check a block that was verified before. It is cheap.
    fn verify_on_best_beacon_chain(
        &self,
        parent_header: &GenericHeader<'_, Block>,
        header: &GenericHeader<'_, Block>,
    ) -> Result<(), BlockVerificationError>;
}
