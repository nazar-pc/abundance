//! Client API

use ab_aligned_buffer::SharedAlignedBuffer;
use ab_core_primitives::address::Address;
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::segments::{
    LocalSegmentIndex, SegmentHeader, SegmentIndex, SegmentRoot, SuperSegment, SuperSegmentHeader,
    SuperSegmentIndex,
};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use std::io;
use triomphe::Arc;

/// State of a contract slot
#[derive(Debug, Clone)]
pub struct ContractSlotState {
    /// Owner of the slot
    pub owner: Address,
    /// Contract that manages the slot
    pub contract: Address,
    /// Slot contents
    pub contents: SharedAlignedBuffer,
}

/// Additional details about a block
#[derive(Debug, Clone)]
pub struct BlockDetails {
    /// Merkle Mountain Range with block
    pub mmr_with_block: Arc<BlockMerkleMountainRange>,
    /// System contracts state after block
    pub system_contract_states: Arc<[ContractSlotState]>,
}

/// Information about a block persisted with [`ChainInfoWrite::persist_block()`]
#[derive(Debug, Copy, Clone)]
pub struct PersistedBlockInfo {
    /// Whether the block became the new best block
    pub is_new_best: bool,
}

// TODO: Probably move it elsewhere
/// Origin
#[derive(Debug, Clone)]
pub enum BlockOrigin {
    // TODO: Take advantage of this in block import
    /// Created locally by block builder
    LocalBlockBuilder {
        /// Additional details about a block
        block_details: BlockDetails,
    },
    /// Received during the sync process
    Sync,
    /// Broadcast on the network during normal operation (not sync)
    Broadcast,
}

/// Intermediate or leaf shard segment root information
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShardSegmentRoot {
    /// Shard index
    pub shard_index: ShardIndex,
    /// Local segment index
    pub segment_index: LocalSegmentIndex,
    /// Segment root
    pub segment_root: SegmentRoot,
    /// Whether the segment is new in the beacon chain block, `false` if it is repeated.
    ///
    /// Blocks of different forks of a shard include the same segments as long as the forks share
    /// confirmed blocks, so several beacon chain blocks may include the same segment. It is
    /// repeated if an ancestor of the beacon chain block already included it with the same root
    /// and nothing replaced it since: neither the segment itself nor a segment of the shard before
    /// it, since each segment contains the header of the previous one.
    pub is_new: bool,
}

/// Error for [`ChainInfo::block()`]
#[derive(Debug, thiserror::Error)]
pub enum ReadBlockError {
    /// Unknown block root
    #[error("Unknown block root")]
    UnknownBlockRoot,
    /// Failed to decode the block
    #[error("Failed to decode the block")]
    FailedToDecode,
    /// Storage item read error
    #[error("Storage item read error")]
    StorageItemReadError {
        /// Low-level error
        #[from]
        error: io::Error,
    },
}

/// Error for [`ChainInfoWrite::persist_block()`]
#[derive(Debug, thiserror::Error)]
pub enum PersistBlockError {
    /// Block is already known
    #[error("Block is already known")]
    AlreadyKnown,
    /// Missing parent
    #[error("Missing parent")]
    MissingParent,
    /// Block is outside the acceptable range
    #[error("Block is outside the acceptable range")]
    OutsideAcceptableRange,
    /// Persisting is not possible anymore
    #[error("Persisting is not possible anymore")]
    Unavailable,
}

/// Error for [`ChainInfoWrite::set_best_block()`]
#[derive(Debug, thiserror::Error)]
pub enum SetBestBlockError {
    /// Unknown block root
    #[error("Unknown block root")]
    UnknownBlockRoot,
    // TODO: A very deep beacon chain reorg can make a final block of a shard invalid, then the
    //  shard has to start over with sync, like after following an abandoned fork for too long
    /// Block is outside the acceptable range, blocks above it can't change anymore
    #[error("Block is outside the acceptable range")]
    OutsideAcceptableRange,
}

/// Error for [`ChainInfoWrite::persist_segment_headers()`]
#[derive(Debug, thiserror::Error)]
pub enum PersistSegmentHeadersError {
    /// Segment index must strictly follow the last segment index, can't store segment header
    #[error(
        "Segment index {local_segment_index} must strictly follow last segment index \
        {last_local_segment_index}, can't store segment header"
    )]
    MustFollowLastSegmentIndex {
        /// Segment index that was attempted to be inserted
        local_segment_index: LocalSegmentIndex,
        /// Last segment index
        last_local_segment_index: LocalSegmentIndex,
    },
    /// The first segment index must be zero
    #[error("First segment index must be zero, found {local_segment_index}")]
    FirstSegmentIndexZero {
        /// Segment index that was attempted to be inserted
        local_segment_index: LocalSegmentIndex,
    },
    /// Persisting is not possible anymore
    #[error("Persisting is not possible anymore")]
    Unavailable,
}

/// Error for [`BeaconChainInfo::shard_segment_roots()`]
#[derive(Debug, thiserror::Error)]
pub enum ShardSegmentRootsError {
    /// Block missing
    #[error("Block {block_number} is missing")]
    BlockMissing {
        /// The block number that is missing in the database
        block_number: BlockNumber,
    },
}

/// Error for [`BeaconChainInfoWrite::persist_super_segments()`]
#[derive(Debug, thiserror::Error)]
pub enum PersistSuperSegmentsError {
    /// Super segment index must strictly follow the last super segment index, can't store super
    /// segment
    #[error(
        "Super segment index {super_segment_index} must strictly follow last super segment index \
        {last_super_segment_index}, can't store super segment"
    )]
    MustFollowLastSegmentIndex {
        /// Super segment index that was attempted to be inserted
        super_segment_index: SuperSegmentIndex,
        /// Last super segment index
        last_super_segment_index: SuperSegmentIndex,
    },
    /// The first super segment index must be zero
    #[error("First super segment index must be zero, found {super_segment_index}")]
    FirstSegmentIndexZero {
        /// Super segment index that was attempted to be inserted
        super_segment_index: SuperSegmentIndex,
    },
    /// Persisting is not possible anymore
    #[error("Persisting is not possible anymore")]
    Unavailable,
}

// TODO: Split this into different more narrow traits
/// Chain info.
///
/// NOTE:
/// <div class="warning">
/// Blocks or their parts returned from these APIs are reference-counted and cheap to clone.
/// However, it is not expected that they will be retained in memory for a long time. Blocks and
/// headers will not be pruned until their reference count goes down to one. This is important when
/// there is an ongoing block import happening and its parent must exist until the import
/// finishes. Forks that can't become a part of the best chain anymore are the exception (see
/// `ConsensusConstants::block_confirmation_depth`), importing their blocks fails instead.
///
/// Only recent blocks are retained, a block far behind the best block that is still referenced is
/// reported as an error. Requests from other nodes (P2P) must stay within the retained blocks too.
/// </div>
pub trait ChainInfo<Block>: Clone + Send + Sync + 'static
where
    Block: GenericOwnedBlock,
{
    /// Best block root
    fn best_root(&self) -> BlockRoot;

    // TODO: Uncomment if/when necessary
    // /// Find root of ancestor block number for descendant block root
    // fn ancestor_root(
    //     &self,
    //     ancestor_block_number: BlockNumber,
    //     descendant_block_root: &BlockRoot,
    // ) -> Option<BlockRoot>;

    /// Best block header
    fn best_header(&self) -> Block::Header;

    /// Returns the best block header like [`Self::best_header()`] with additional block details
    fn best_header_with_details(&self) -> (Block::Header, BlockDetails);

    /// Get the header of the block at `ancestor_block_number` on the chain ending at
    /// `descendant_block_root`.
    ///
    /// If `ancestor_block_number` is the descendant's own number, the descendant's header is
    /// returned. Returns `None` if `ancestor_block_number` is higher than the descendant's number
    /// or if either block is not available.
    fn ancestor_header(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<Block::Header>;

    /// Block header
    fn header(&self, block_root: &BlockRoot) -> Option<Block::Header>;

    /// Headers of blocks that end the best chain and its forks, which are the blocks without known
    /// descendants.
    ///
    /// Forks that can't become a part of the best chain anymore are not included. The best block is
    /// not included if it has descendants (see [`ChainInfoWrite::set_best_block()`]).
    fn fork_tip_headers(&self) -> Vec<Block::Header>;

    /// Returns a block header like [`Self::header()`] with additional block details
    fn header_with_details(&self, block_root: &BlockRoot) -> Option<(Block::Header, BlockDetails)>;

    fn block(
        &self,
        block_root: &BlockRoot,
    ) -> impl Future<Output = Result<Block, ReadBlockError>> + Send;

    /// Returns the last observed local segment header of this shard
    fn last_segment_header(&self) -> Option<SegmentHeader>;

    /// Get a single segment header
    fn get_segment_header(&self, segment_index: LocalSegmentIndex) -> Option<SegmentHeader>;

    /// Get segment headers that are expected to be included at specified block number
    fn segment_headers_for_block(&self, block_number: BlockNumber) -> Vec<SegmentHeader>;
}

/// [`ChainInfo`] extension for writing information
pub trait ChainInfoWrite<Block>: ChainInfo<Block>
where
    Block: GenericOwnedBlock,
{
    /// Persist newly imported block
    fn persist_block(
        &self,
        block: Block,
        block_details: BlockDetails,
    ) -> impl Future<Output = Result<PersistedBlockInfo, PersistBlockError>> + Send;

    /// Make a known block the best one, which can be lower than the current best block.
    ///
    /// Blocks of intermediate and leaf shards become invalid if the beacon chain switches to a fork
    /// on which they aren't valid. The shard then continues from an earlier block. Confirmed blocks
    /// stay confirmed.
    ///
    /// The blocks above stay known as a fork, in case the beacon chain switches back. The database
    /// doesn't know that they are invalid: the next block that is higher than the best one becomes
    /// the best block, and after a restart the longest chain is the best one again.
    fn set_best_block(
        &self,
        block_root: &BlockRoot,
    ) -> impl Future<Output = Result<(), SetBestBlockError>> + Send;

    /// Persist segment headers.
    ///
    /// Multiple can be inserted for efficiency purposes. Segment headers stored ahead of blocks,
    /// like during Snap sync, should be passed in large batches, since each call may write some of
    /// them to storage that is only freed once blocks are written.
    fn persist_segment_headers(
        &self,
        segment_headers: Vec<SegmentHeader>,
    ) -> impl Future<Output = Result<(), PersistSegmentHeadersError>> + Send;
}

/// Beacon chain info
pub trait BeaconChainInfo: ChainInfo<OwnedBeaconChainBlock> {
    /// Returns intermediate and leaf shard segment roots included in the block at
    /// `ancestor_block_number` on the chain ending at `descendant_block_root`.
    ///
    /// If `ancestor_block_number` is the descendant's own number, the descendant's shard segment
    /// roots are returned.
    fn shard_segment_roots(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Result<Arc<[ShardSegmentRoot]>, ShardSegmentRootsError>;

    /// Returns the last observed super segment header
    fn last_super_segment_header(&self) -> Option<SuperSegmentHeader>;

    /// Returns the previous super segment header for the block built with the specified target
    /// block number.
    ///
    /// `None` is returned for blocks <= 1.
    fn previous_super_segment_header(
        &self,
        block_number: BlockNumber,
    ) -> Option<SuperSegmentHeader>;

    /// Get a single super segment header
    fn get_super_segment_header(
        &self,
        super_segment_index: SuperSegmentIndex,
    ) -> Option<SuperSegmentHeader>;

    /// Get a single super segment header for a segment index
    fn get_super_segment_header_for_segment_index(
        &self,
        segment_index: SegmentIndex,
    ) -> Option<SuperSegmentHeader>;

    /// Returns the highest local segment index of a shard (the beacon chain included) that was
    /// included in super segments.
    ///
    /// `None` is returned if no super segment included a segment of the shard yet.
    fn shard_max_local_segment_index(&self, shard_index: ShardIndex) -> Option<LocalSegmentIndex>;
}

/// [`BeaconChainInfo`] extension for writing information
pub trait BeaconChainInfoWrite: BeaconChainInfo + ChainInfoWrite<OwnedBeaconChainBlock> {
    /// Persist super segments.
    ///
    /// Super segments stored ahead of blocks, like during Snap sync, should be passed in large
    /// batches, since each call may write some of them to storage that is only freed once blocks
    /// are written.
    ///
    /// Returns `Ok(true)` if at least one super segment was inserted, `Ok(false)` if all of them
    /// were already present.
    fn persist_super_segments(
        &self,
        super_segments: &[SuperSegment],
    ) -> impl Future<Output = Result<bool, PersistSuperSegmentsError>> + Send;
}

/// Chain sync status
pub trait ChainSyncStatus: Clone + Send + Sync + 'static {
    /// The block number that the sync process is targeting right now.
    ///
    /// Can be zero if not syncing actively.
    fn target_block_number(&self) -> BlockNumber;

    /// Returns `true` if the chain is currently syncing
    fn is_syncing(&self) -> bool;

    /// Returns `true` if the node is currently offline
    fn is_offline(&self) -> bool;
}
