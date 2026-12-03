//! Client database of a single shard.
//!
//! ## Architecture
//!
//! The database is stored on a [`ClientDatabaseStorageBackend`], a file preallocated to its full
//! size or a raw block device, so no write fails due to lack of disk space. It is read and written
//! in whole pages of [`OwnedPages::ALIGN`] bytes, which is a multiple of the sector size of modern
//! SSDs, and has to be formatted with [`ClientDatabase::format()`] before it can be opened.
//!
//! [`OwnedPages::ALIGN`]: crate::storage_backend::OwnedPages::ALIGN
//!
//! Pages are grouped into page groups of [`ClientDatabaseFormatOptions::page_group_size`] pages,
//! which are the unit of allocation. A page group is either permanent or temporary. Permanent page
//! groups are never freed, so data only goes there in amounts that fill whole pages, like segment
//! headers once there are enough of them, or once per database, like its chain parameters.
//! Temporary page groups store blocks and everything else until it becomes outdated or moves to
//! permanent page groups, and are freed whole once nothing in them is needed anymore. The database
//! starts with one permanent and one temporary page group.
//!
//! Page groups of each kind form an append-only log, starting with the first page group of that
//! kind. A page group holds storage items, each occupying whole pages: a header first, then storage
//! items in the order they were written. The last page is left for a "next page group" storage
//! item, which names the page group the log continues in. Every storage item holds its sequence
//! number and a link to the previous storage item of the log, so the log can only be read in the
//! order it was written.
//!
//! Right after each permanent storage item, a commit entry that links to it is written to the
//! temporary log, which effectively determines the end of the permanent log. This allows replaying
//! both in the original write order without extra complexity.
//!
//! The first permanent storage item after the header holds the chain parameters of the database:
//! the root of the genesis block of the chain it stores and the block confirmation depth, which
//! must stay the same (see [`ClientDatabaseOptions`]). [`ClientDatabase::open()`] writes them when
//! the database doesn't have them, and otherwise refuses to open the database with other values
//! before anything else is replayed.
//!
//! Segment headers and super segment headers are all kept in memory. Each page they fill is written
//! to permanent page groups once, and the headers after the last page go to a temporary storage
//! item.
//!
//! [`ClientDatabase::open()`] reads both logs, one page group of each at a time, and reconstructs
//! the state in memory by replaying storage items. Page groups on neither log are free. Writing
//! continues after the last storage item of the temporary log and the last committed permanent
//! storage item, overwriting whatever is left there. The block lifecycle in
//! [`ClientDatabaseOptions`] describes which blocks are kept in memory and when they are written to
//! disk.
//!
//! ## Design constraints
//!
//! Disk usage is fixed by the size of the storage backend, so the space the database needs has an
//! upper bound that follows from protocol parameters, and storage is reused one page group at a
//! time.
//!
//! RAM usage has an upper bound too, which matters as much as disk usage, since a node participates
//! in several shards, each with its own database instance on the same storage. Only recent blocks
//! are kept in memory with their details, and a new fork is only supposed to start being imported
//! if it is going to become the new best block, which limits how many forks are in memory.
//!
//! The blockchain is replicated by every node, after a crash the node re-syncs whatever didn't make
//! it to disk. So writes don't need hard durability: nothing waits for data to reach the disk
//! (there is no `fsync`), and nothing should add latency for it. Writes that are in flight complete
//! in any order, so after a crash any of them may be missing while later ones are present. The
//! first storage item that is broken (incomplete, corrupted, out of sequence or not linked to the
//! previous one) is where the log ends, which is not an error. Storage items left over from before,
//! like the ones after the end of the log or in a reused page group, never continue the log, so
//! nothing has to be erased to keep them out. That holds even when the storage item in front of
//! them is written again the same way, like a block imported again, since every storage item has a
//! random value chosen when the database was opened or formatted. A storage item that continues the
//! log, but can't be decoded or is not valid where it is, is an error though, since checksums leave
//! nothing but a bug as the cause, like a change of the format without a change of the database
//! version. Pruning and confirmation are not recorded either, [`ClientDatabase::open()`] prunes and
//! confirms blocks again as it replays them, and the best block after opening doesn't have to be
//! the best block before shutdown. The same data may also end up written more than once (for
//! example, when a future that wrote it is dropped before the state in memory is updated, or when
//! page groups are compacted or recycled), which [`ClientDatabase::open()`] handles by replaying it
//! once.
//!
//! Storage backend read and write errors are fatal by design: if the storage backend fails, the
//! node is broken and can't make progress anyway, so it is expected to stop. Nothing tries to
//! recover from such errors (for example, a write buffer entry stays occupied after its write
//! failed), and there is no need to add recovery logic.

#![feature(
    const_block_items,
    const_convert,
    const_trait_impl,
    default_field_values,
    iter_collect_into
)]

mod page_group;
pub mod storage_backend;
mod storage_backend_adapter;
#[cfg(test)]
mod test_utils;
#[cfg(test)]
mod tests;

use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::{
    PageGroupKind, ReplayedStorageItem, StorageBackendAdapter, StorageItemHandlerArg, WriteLocation,
};
use ab_client_api::{
    BeaconChainInfo, BeaconChainInfoWrite, BlockDetails, ChainInfo, ChainInfoWrite,
    ContractSlotState, PersistBlockError, PersistSegmentHeadersError, PersistSuperSegmentsError,
    PersistedBlockInfo, ReadBlockError, ShardSegmentRoot, ShardSegmentRootsError,
};
use ab_core_primitives::block::body::BeaconChainBody;
use ab_core_primitives::block::body::owned::{GenericOwnedBlockBody, OwnedBeaconChainBody};
use ab_core_primitives::block::header::GenericBlockHeader;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{BlockNumber, BlockRoot, GenericBlock};
use ab_core_primitives::segments::{
    LocalSegmentIndex, SegmentHeader, SegmentIndex, ShardSegmentRootWithPosition, SuperSegment,
    SuperSegmentHeader, SuperSegmentIndex,
};
use ab_core_primitives::shard::{RealShardKind, ShardIndex};
use ab_core_primitives::trees::BlockMerkleMountainRange;
use ab_io_type::trivial_type::{AnyBitPattern, TrivialType};
use ab_io_type::unaligned::Unaligned;
use async_lock::{
    RwLock as AsyncRwLock, RwLockUpgradableReadGuard, RwLockWriteGuard as AsyncRwLockWriteGuard,
};
use rand::rngs::SysError;
use replace_with::replace_with_or_abort;
use smallvec::{SmallVec, smallvec};
use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::Deref;
use std::{io, iter, mem};
use tracing::{debug, error};
use triomphe::Arc;

/// Unique identifier for a database
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub struct DatabaseId([u8; 32]);

impl Deref for DatabaseId {
    type Target = [u8; 32];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[u8]> for DatabaseId {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl DatabaseId {
    #[inline(always)]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

#[derive(Default)]
struct BlockRootHasher(u64);

impl Hasher for BlockRootHasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        let Some(state) = bytes.as_chunks().0.first().copied().map(u64::from_le_bytes) else {
            return;
        };

        self.0 = state;
    }
}

#[derive(Debug)]
pub struct GenesisBlockBuilderResult<Block> {
    /// Genesis block
    pub block: Block,
    /// System contracts state in the genesis block
    pub system_contract_states: Arc<[ContractSlotState]>,
}

/// Options for [`ClientDatabase`].
///
/// Lifecycle of a block, by block offset from the best block with block number `n`, with
/// `block_confirmation_depth = 5` and `soft_confirmation_depth = 2` as an example:
///
/// ```text
/// block   block   fork       written   block details
/// offset  number  blocks     to disk   in memory
///         n + 1                                    next best block, being imported
///      0  n       accepted   no        yes         best block
///      1  n - 1   accepted   no        yes
///      2  n - 2   accepted   yes       yes         soft-confirmed <- soft_confirmation_depth
///      3  n - 3   accepted   yes       yes         soft-confirmed
///      4  n - 4   rejected   yes       yes         confirmed once n + 1 is imported
///      5  n - 5   rejected   yes       no          confirmed <- block_confirmation_depth
///    ...
/// ```
///
/// When block `n` is built, the block at `n - block_confirmation_depth` is confirmed (see
/// `ConsensusConstants::block_confirmation_depth`), and the database marks the same block as
/// confirmed. Fork blocks are only accepted above block offset `block_confirmation_depth - 1`. The
/// block there is only confirmed once `n + 1` is imported, but it already can't change: a fork
/// block next to it would start a reorg of `block_confirmation_depth` blocks, more than the largest
/// allowed reorg of `block_confirmation_depth - 1` blocks. Soft-confirmed blocks are only written
/// to disk early, a reorg can still revert them.
///
/// Importing `n + 1` on any fork makes it the best block and shifts all block offsets by one. Then
/// other blocks at block offset `block_confirmation_depth - 1` are pruned with their descendants,
/// the block at block offset `block_confirmation_depth` is confirmed, which drops its block details
/// (MMR and system contract states) from memory, and blocks that reached block offset
/// `soft_confirmation_depth` are written to disk. Block details of confirmed blocks are only left
/// on disk, [`ChainInfo::header_with_details()`] doesn't return them.
#[derive(Debug, Copy, Clone)]
#[expect(unevaluated_default_field_value, reason = "Intentional")]
pub struct ClientDatabaseOptions<GBB, StorageBackend> {
    /// Write buffer size.
    ///
    /// Larger buffer allows buffering more async writes for improved responsiveness but requires
    /// more RAM. Zero buffer size means all writes must be completed before returning from the
    /// operation that triggered it. Non-zero buffer means writes can happen in the background.
    ///
    /// The recommended value is 5.
    pub write_buffer_size: usize = 5,
    /// Block confirmation depth, the value of `ConsensusConstants::block_confirmation_depth`.
    ///
    /// Fork blocks are only accepted above block offset `block_confirmation_depth - 1` from the
    /// best block, other blocks at that block offset are pruned with their descendants, and blocks
    /// are confirmed at block offset `block_confirmation_depth` (see the block lifecycle in
    /// [`ClientDatabaseOptions`]).
    ///
    /// Must be at least 2. The database records it when it is opened for the first time and is not
    /// opened with another value after that.
    pub block_confirmation_depth: BlockNumber,
    /// Soft confirmation depth for blocks.
    ///
    /// Doesn't prevent forking on the consensus level but makes it extremely unlikely.
    ///
    /// This parameter determines how many blocks are retained in memory before being written to
    /// disk. Writing discarded blocks to disk is a waste of resources, so they are retained in
    /// memory before being soft-confirmed and written to disk for longer-term storage.
    ///
    /// Blocks are persisted as soon as they reach this depth. More recent blocks may be lost if the
    /// node is not shut down gracefully (crash, killed by the OS, etc.).
    ///
    /// A smaller number reduces memory usage while increasing the probability of unnecessary disk
    /// writes. A larger number increases memory usage and the number of blocks that may be lost
    /// this way, while avoiding unnecessary disk writes.
    ///
    /// The recommended value is 3 blocks.
    pub soft_confirmation_depth: BlockNumber = BlockNumber::from(3),
    /// Defines how many fork tips should be maintained in total.
    ///
    /// As natural forks occur, there may be more than one tip in existence, with only one of them
    /// being considered "canonical". This parameter defines how many of these tips to maintain in a
    /// sort of LRU style cache. Tips beyond this limit that were not extended for a long time will
    /// be pruned automatically.
    ///
    /// A larger number results in higher memory usage and higher complexity of pruning algorithms.
    ///
    /// The recommended value is 3 blocks.
    pub max_fork_tips: NonZeroUsize = NonZeroUsize::new(3).expect("Not zero; qed"),
    /// Max distance between fork tip and the best block.
    ///
    /// When forks are deeper than this, they will be pruned, even without reaching the
    /// `max_fork_tips` limit. This essentially means the tip was not extended for some time, and
    /// while it is theoretically possible for the chain to continue from this tip, the probability
    /// is so small that it is not worth storing it.
    ///
    /// A larger value results in higher memory usage and higher complexity of pruning algorithms.
    ///
    /// Fork blocks at block offset `block_confirmation_depth - 1` and deeper are pruned regardless
    /// (see the block lifecycle in [`ClientDatabaseOptions`]), so values of
    /// `block_confirmation_depth - 2` and larger all have the same effect as no limit.
    ///
    /// The recommended value is 5 blocks.
    pub max_fork_tip_distance: BlockNumber = BlockNumber::from(5),
    /// Genesis block builder is responsible to create genesis block and corresponding state for
    /// bootstrapping purposes.
    ///
    /// It is called every time the database is opened: the root of the genesis block identifies the
    /// chain the database stores, and the database is not opened with another one.
    pub genesis_block_builder: GBB,
    /// Storage backend to use for storing and retrieving storage items
    pub storage_backend: StorageBackend,
}

/// Options for [`ClientDatabase::format()`]
#[derive(Debug, Copy, Clone)]
pub struct ClientDatabaseFormatOptions {
    /// The number of pages of [`OwnedPages::ALIGN`] bytes in a single page group.
    ///
    /// [`OwnedPages::ALIGN`]: crate::storage_backend::OwnedPages::ALIGN
    ///
    /// A storage item must fit into a single page group together with the page group header and a
    /// next page group entry, so this bounds the size of the largest storage item, like a block. A
    /// larger number also wastes a smaller share of each page group at its end, where the next
    /// storage item doesn't fit. A smaller number reclaims storage in smaller steps, since page
    /// groups are freed whole, and makes [`ClientDatabase::open()`] use less RAM, since it reads a
    /// whole page group at once.
    ///
    /// The recommended size is 256 MiB unless a tiny database is used for testing purposes, where
    /// a smaller value might work too.
    pub page_group_size: NonZeroU32,
    /// By default, formatting will be aborted if the database appears to be already formatted.
    ///
    /// Setting this option to `true` skips the check and formats the database anyway.
    pub force: bool,
}

/// Invalid page group size, see [`ClientDatabaseFormatOptions::page_group_size`]
#[derive(Debug, thiserror::Error)]
pub enum PageGroupSizeError {
    /// Page group size is too small, must be at least three pages
    #[error("Page group size is too small ({page_group_size}), must be at least three pages")]
    TooSmall {
        /// Page group size in pages
        page_group_size: u32,
    },
    /// Page group size is larger than the storage backend
    #[error(
        "Page group size is too large ({page_group_size}), storage backend only has {num_pages} \
        pages"
    )]
    TooLarge {
        /// Page group size in pages
        page_group_size: u32,
        /// Number of pages in the storage backend
        num_pages: u32,
    },
    /// Page group size is too large, the whole page group must fit into an aligned buffer, whose
    /// max capacity is less than 4 GiB
    #[error(
        "Page group size is too large ({page_group_size}), the whole page group must fit into an \
        aligned buffer"
    )]
    ExceedsBufferCapacity {
        /// Page group size in pages
        page_group_size: u32,
    },
}

/// Why a storage item is not valid, see [`ClientDatabaseError::InvalidStorageItem`]
#[derive(Debug, thiserror::Error)]
pub enum InvalidStorageItemError {
    /// Failed to decode block header
    #[error("Failed to decode block header")]
    BlockHeaderDecoding,
    /// Failed to decode block body
    #[error("Failed to decode block body")]
    BlockBodyDecoding,
    /// Block above the best block must be only one block higher than the best block
    #[error(
        "Block {block_number} above the best block must be only one block higher than the best \
        block {best_number}"
    )]
    BlockNumberAboveBestBlock {
        /// Number of the block in the storage item
        block_number: BlockNumber,
        /// Number of the best block
        best_number: BlockNumber,
    },
    /// Segment headers can't be added
    #[error("Segment headers can't be added: {error}")]
    SegmentHeaders {
        /// Low-level error
        error: PersistSegmentHeadersError,
    },
    /// Super segment headers can't be added
    #[error("Super segment headers can't be added: {error}")]
    SuperSegmentHeaders {
        /// Low-level error
        error: PersistSuperSegmentsError,
    },
    /// Page of headers is not full
    #[error("Page of {num_headers} headers must hold {num_headers_per_page} headers")]
    HeaderPage {
        /// The number of headers in the page
        num_headers: usize,
        /// The number of headers that fit into a page
        num_headers_per_page: usize,
    },
    /// Headers of a storage item don't start right after the headers in pages
    #[error(
        "Headers starting at header {first_header_position} must start right after \
        {num_headers_in_pages} headers in pages"
    )]
    HeadersAfterPages {
        /// Position of the first header among headers of its kind
        first_header_position: u64,
        /// The number of headers in pages
        num_headers_in_pages: usize,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ClientDatabaseError {
    /// Invalid block confirmation depth, it must be at least 2.
    ///
    /// Fork blocks are only accepted above block offset `block_confirmation_depth - 1`, smaller
    /// values leave no block offset for them.
    #[error("Invalid block confirmation depth, it must be at least 2")]
    InvalidBlockConfirmationDepth,
    /// Invalid soft confirmation depth, it must be smaller than block confirmation depth
    #[error("Invalid soft confirmation depth, it must be smaller than block confirmation depth")]
    InvalidSoftConfirmationDepth,
    /// Storage backend has canceled read request
    #[error("Storage backend has canceled read request")]
    ReadRequestCancelled,
    /// Storage backend read error
    #[error("Storage backend read error: {error}")]
    ReadError {
        /// Low-level error
        error: io::Error,
    },
    /// Unsupported database version
    #[error("Unsupported database version: {database_version}")]
    UnsupportedDatabaseVersion {
        /// Database version
        database_version: u8,
    },
    /// Invalid page group size in the page group header
    #[error("Invalid page group size: {error}")]
    InvalidPageGroupSize {
        /// Low-level error
        error: PageGroupSizeError,
    },
    /// Storage item was read successfully, but its contents are not valid
    #[error("Invalid {storage_item} storage item at page offset {page_offset}: {error}")]
    InvalidStorageItem {
        /// Name of the storage item
        storage_item: &'static str,
        /// Page offset where storage item is found
        page_offset: u32,
        /// Why the storage item is not valid
        error: InvalidStorageItemError,
    },
    /// Storage item continues the log, but can't be decoded or is not valid where it is, like after
    /// a change of the format without a change of the database version
    #[error("Invalid log entry {sequence_number} at page offset {page_offset}")]
    InvalidLogEntry {
        /// Sequence number of the storage item
        sequence_number: u64,
        /// Page offset where the storage item is found
        page_offset: u32,
    },
    /// Page group is in the logs more than once
    #[error("Page group {page_group_index} is in the logs more than once")]
    PageGroupUsedMoreThanOnce {
        /// Index of the page group
        page_group_index: u32,
    },
    /// Temporary storage item is in front of the chain parameters of the database
    #[error(
        "Temporary storage item at page offset {page_offset} is in front of the chain parameters"
    )]
    TemporaryStorageItemBeforeChainParameters {
        /// Page offset where the storage item is found
        page_offset: u32,
    },
    /// Failed to adjust ancestor block forks, because not all ancestors of the block were found
    #[error("Failed to adjust ancestor block forks, ancestors of block {block_number} not found")]
    FailedToAdjustAncestorBlockForks {
        /// Number of the block whose ancestors were not found
        block_number: BlockNumber,
    },
    /// Database is not formatted yet
    #[error("Database is not formatted yet")]
    Unformatted,
    /// Non-permanent first page group
    #[error("Non-permanent first page group")]
    NonPermanentFirstPageGroup,
    /// Failed to generate the random value that storage items written after opening carry
    #[error("Failed to generate session value: {error}")]
    FailedToGenerateSessionValue {
        /// Low-level error
        error: SysError,
    },
    /// Database stores another chain, whose genesis root is not the root of the genesis block
    /// built by [`ClientDatabaseOptions::genesis_block_builder`]
    #[error("Database stores another chain: genesis root {stored}, expected {expected}")]
    GenesisRootMismatch {
        /// Root of the genesis block built by [`ClientDatabaseOptions::genesis_block_builder`]
        expected: BlockRoot,
        /// Genesis root stored in the database
        stored: BlockRoot,
    },
    /// Database was opened with another block confirmation depth before, see
    /// [`ClientDatabaseOptions::block_confirmation_depth`]
    #[error(
        "Database was opened with block confirmation depth {stored} before, expected {expected}"
    )]
    BlockConfirmationDepthMismatch {
        /// [`ClientDatabaseOptions::block_confirmation_depth`]
        expected: BlockNumber,
        /// Block confirmation depth stored in the database
        stored: BlockNumber,
    },
    /// Failed to write the chain parameters of the database that doesn't have them
    #[error("Failed to write chain parameters: {error}")]
    FailedToWriteChainParameters {
        /// Low-level error
        error: io::Error,
    },
}

/// Error for [`ClientDatabase::format()`]
#[derive(Debug, thiserror::Error)]
pub enum ClientDatabaseFormatError {
    /// Storage backend has canceled read request
    #[error("Storage backend has canceled read request")]
    ReadRequestCancelled,
    /// Storage backend read error
    #[error("Storage backend read error: {error}")]
    ReadError {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to generate database id
    #[error("Failed to generate database id")]
    FailedToGenerateDatabaseId {
        /// Low-level error
        #[from]
        error: SysError,
    },
    /// Failed to generate the random value that the first page group header carries
    #[error("Failed to generate session value: {error}")]
    FailedToGenerateSessionValue {
        /// Low-level error
        error: SysError,
    },
    /// Invalid page group size
    #[error("Invalid page group size: {error}")]
    InvalidPageGroupSize {
        /// Low-level error
        error: PageGroupSizeError,
    },
    /// Database is already formatted yet
    #[error("Database is already formatted yet")]
    AlreadyFormatted,
    /// Storage backend has canceled a writing request
    #[error("Storage backend has canceled a writing request")]
    WriteRequestCancelled,
    /// Storage item write error
    #[error("Storage item write error")]
    StorageItemWriteError {
        /// Low-level error
        #[from]
        error: io::Error,
    },
}

#[derive(Debug, Copy, Clone)]
struct ForkTip {
    number: BlockNumber,
    root: BlockRoot,
}

/// How far [`StateData::adjust_ancestor_block_forks()`] walks towards older blocks
#[derive(Debug, Copy, Clone)]
enum AncestorBlockForksWalk {
    /// Stop at the first ancestor that is already at fork offset `0`, relies on the invariant
    /// documented on [`StateData::blocks`]
    UntilCanonical,
    /// Walk block offsets up to and including `max_block_offset`, for when the invariant doesn't
    /// hold (in [`ClientDatabase::open()`])
    UpToBlockOffset { max_block_offset: usize },
}

enum FullBlock<'a, Block>
where
    Block: GenericOwnedBlock,
{
    InMemory(&'a Block),
    Persisted {
        header: &'a Block::Header,
        write_location: WriteLocation,
    },
}

#[derive(Debug)]
struct BeaconChainBlockDetails {
    // Shard segment roots, only present for beacon chain blocks
    shard_segment_roots: Arc<[ShardSegmentRoot]>,
}

impl BeaconChainBlockDetails {
    fn from_body(body: &BeaconChainBody<'_>) -> Self {
        let shard_segment_roots = body
            .intermediate_shard_blocks()
            .iter()
            .flat_map(|intermediate_shard_block_info| {
                let own_segments = intermediate_shard_block_info
                    .own_segments
                    .into_iter()
                    .flat_map({
                        let shard_index = intermediate_shard_block_info.header.prefix.shard_index;

                        move |own_segments| {
                            own_segments
                                .iter()
                                .map(move |(segment_index, &segment_root)| ShardSegmentRoot {
                                    shard_index,
                                    segment_index,
                                    segment_root,
                                })
                        }
                    });
                let child_shard_segment_roots = intermediate_shard_block_info
                    .leaf_shards_segments()
                    .flat_map(move |(_position, shard_index, own_segments)| {
                        own_segments
                            .iter()
                            .map(move |(segment_index, &segment_root)| ShardSegmentRoot {
                                shard_index,
                                segment_index,
                                segment_root,
                            })
                    });

                own_segments.chain(child_shard_segment_roots)
            })
            .collect();

        Self {
            shard_segment_roots,
        }
    }
}

/// Client database block contains details about the block state in the database.
///
/// Originally all blocks are stored in memory. Once a block is soft-confirmed (see
/// [`ClientDatabaseOptions::soft_confirmation_depth`]), it is persisted (likely on disk). Later, at
/// block offset `block_confirmation_depth` (see the block lifecycle in [`ClientDatabaseOptions`]),
/// it is marked as confirmed and its [`BlockDetails`] are dropped from memory, they are only left
/// on disk.
#[derive(Debug)]
enum ClientDatabaseBlock<Block>
where
    Block: GenericOwnedBlock,
{
    /// Block is stored in memory and wasn't persisted yet
    InMemory {
        block: Block,
        block_details: BlockDetails,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
    },
    /// Block was persisted (likely on disk)
    Persisted {
        header: Block::Header,
        block_details: BlockDetails,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
        write_location: WriteLocation,
    },
    /// Block was persisted (likely on disk) and confirmed, its [`BlockDetails`] are only on disk
    PersistedConfirmed {
        header: Block::Header,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
        write_location: WriteLocation,
    },
}

impl<Block> ClientDatabaseBlock<Block>
where
    Block: GenericOwnedBlock,
{
    #[inline(always)]
    fn header(&self) -> &Block::Header {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory { block, .. } => block.header(),
            Self::Persisted { header, .. } | Self::PersistedConfirmed { header, .. } => header,
        }
    }

    #[inline(always)]
    fn full_block(&self) -> FullBlock<'_, Block> {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory { block, .. } => FullBlock::InMemory(block),
            Self::Persisted {
                header,
                write_location,
                ..
            }
            | Self::PersistedConfirmed {
                header,
                write_location,
                ..
            } => FullBlock::Persisted {
                header,
                write_location: *write_location,
            },
        }
    }

    #[inline(always)]
    fn block_details(&self) -> Option<&BlockDetails> {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory { block_details, .. } | Self::Persisted { block_details, .. } => {
                Some(block_details)
            }
            Self::PersistedConfirmed { .. } => None,
        }
    }

    #[inline(always)]
    fn beacon_chain_block_details(&self) -> Option<&BeaconChainBlockDetails> {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory {
                beacon_chain_block_details,
                ..
            }
            | Self::Persisted {
                beacon_chain_block_details,
                ..
            }
            | Self::PersistedConfirmed {
                beacon_chain_block_details,
                ..
            } => beacon_chain_block_details.as_ref(),
        }
    }
}

#[derive(Debug)]
struct StateData<Block>
where
    Block: GenericOwnedBlock,
{
    /// Tips of forks that have no descendants.
    ///
    /// The current best block is at the front, the rest are in the order from most recently
    /// updated towards the front to least recently at the back.
    fork_tips: VecDeque<ForkTip>,
    /// Map from block root to block number.
    ///
    /// Is meant to be used in conjunction with `headers` and `blocks` fields, which are indexed by
    /// block numbers.
    block_roots: HashMap<BlockRoot, BlockNumber, BuildHasherDefault<BlockRootHasher>>,
    /// List of blocks with the newest at the front.
    ///
    /// The first element of the first entry corresponds to the best block.
    ///
    /// It is expected that in most block numbers there will be exactly one block, some two,
    /// anything more than that will be very rare. The list of forks for a block number is
    /// organized in such a way that the first entry at every block number corresponds to the
    /// canonical version of the blockchain at any point in time.
    ///
    /// In other words, except while reading blocks in [`ClientDatabase::open()`], the block at
    /// block offset `n + 1` and fork offset `0` is always the parent of the block at block offset
    /// `n` and fork offset `0`. New best blocks establish this with
    /// [`Self::adjust_ancestor_block_forks()`], other blocks are only appended at fork
    /// offset `1` or higher, and pruning never removes the block at fork offset `0`. Block offset
    /// [`ClientDatabaseInnerOptions::fork_pruning_block_offset()`] and deeper ones have no forks.
    ///
    /// A position within this data structure is called "block offset". This is an ephemeral value
    /// and changes as new best blocks are added. Blocks at the same height are collectively called
    /// "block forks" and the position of the block within the same block height is called
    /// "fork offset". While fork offset `0` always corresponds to the canonical version of the
    /// blockchain, other offsets are not guaranteed to follow any particular ordering rules.
    blocks: VecDeque<SmallVec<[ClientDatabaseBlock<Block>; 2]>>,
}

impl<Block> StateData<Block>
where
    Block: GenericOwnedBlock,
{
    /// Adjust the relative order of forks to ensure the first index always corresponds to
    /// `parent_block_root` and its ancestors.
    ///
    /// Returns `true` on success and `false` if one of the parents was not found.
    #[must_use = "The return value indicates whether all parent blocks were found"]
    fn adjust_ancestor_block_forks(
        &mut self,
        mut parent_block_root: BlockRoot,
        walk: AncestorBlockForksWalk,
    ) -> bool {
        for (block_offset, parent_blocks) in self.blocks.iter_mut().enumerate() {
            if let AncestorBlockForksWalk::UpToBlockOffset { max_block_offset } = walk
                && block_offset > max_block_offset
            {
                break;
            }

            let Some(fork_offset_parent_block_root) =
                parent_blocks
                    .iter()
                    .enumerate()
                    .find_map(|(fork_offset, fork_block)| {
                        let fork_header = fork_block.header().header();
                        if *fork_header.root() == parent_block_root {
                            Some((fork_offset, fork_header.prefix.parent_root))
                        } else {
                            None
                        }
                    })
            else {
                return false;
            };

            let fork_offset;
            (fork_offset, parent_block_root) = fork_offset_parent_block_root;

            if fork_offset == 0 && matches!(walk, AncestorBlockForksWalk::UntilCanonical) {
                // All older ancestors are already at fork offset `0` too
                break;
            }

            parent_blocks.swap(0, fork_offset);
        }

        true
    }

    /// Prune outdated fork tips that are too deep and have not been updated for a long time.
    ///
    /// Note that actual headers, blocks and MMRs could remain if they are currently used by
    /// something or were already persisted on disk. With persisted blocks specifically, RAM usage
    /// implications are minimal, and we wouldn't want to re-download already stored blocks in case
    /// they end up being necessary later.
    fn prune_outdated_fork_tips(
        &mut self,
        best_number: BlockNumber,
        options: &ClientDatabaseInnerOptions,
    ) {
        // These forks are just candidates because they will not be pruned if the reference count is
        // not 1, indicating they are still in use by something
        let mut candidate_forks_to_remove = Vec::with_capacity(options.max_fork_tips.get());

        // Prune forks that are too far away from the best block
        self.fork_tips.retain(|fork_tip| {
            if best_number - fork_tip.number > options.max_fork_tip_distance {
                candidate_forks_to_remove.push(*fork_tip);
                false
            } else {
                true
            }
        });
        // Prune forks that exceed the maximum number of forks
        if self.fork_tips.len() > options.max_fork_tips.get() {
            self.fork_tips
                .drain(options.max_fork_tips.get()..)
                .collect_into(&mut candidate_forks_to_remove);
        }

        // Prune all possible candidates
        candidate_forks_to_remove
            .retain(|fork_tip| !self.prune_outdated_fork(best_number, fork_tip));
        // Return those that were not pruned back to the list of tips
        self.fork_tips.extend(candidate_forks_to_remove);
    }

    /// Returns `true` if the tip was pruned successfully and `false` if it should be returned to
    /// the list of fork tips
    #[must_use = "The return value indicates whether the fork tip was pruned"]
    fn prune_outdated_fork(&mut self, best_number: BlockNumber, fork_tip: &ForkTip) -> bool {
        let block_offset = u64::from(best_number - fork_tip.number) as usize;

        // Prune fork top and all its ancestors that are not used
        let mut block_root_to_prune = fork_tip.root;
        let mut pruned_tip = false;
        for block_offset in block_offset.. {
            let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
                if !pruned_tip {
                    error!(
                        %best_number,
                        ?fork_tip,
                        block_offset,
                        "Fork tip to prune is deeper than stored blocks, this is an implementation \
                        bug"
                    );
                }
                // No forks left to prune
                break;
            };

            if fork_blocks.len() == 1 {
                if !pruned_tip {
                    error!(
                        %best_number,
                        ?fork_tip,
                        block_offset,
                        "Fork tip to prune is the only block at its block offset, this is an \
                        implementation bug"
                    );
                }

                // No forks left to prune
                break;
            }

            let Some((fork_offset, block)) = fork_blocks
                .iter()
                .enumerate()
                // Skip ancestor of the best block, it is certainly not a fork to be pruned
                .skip(1)
                .find(|(_fork_offset, block)| *block.header().root() == block_root_to_prune)
            else {
                if !pruned_tip {
                    error!(
                        %best_number,
                        ?fork_tip,
                        block_offset,
                        "Fork tip to prune is not among fork blocks at its block offset, this is \
                        an implementation bug"
                    );
                }

                // Nothing left to prune
                break;
            };

            let header = block.header();

            // More than one instance means something somewhere is using this block, children are
            // not counted here and are checked separately below
            if header.ref_count() > 1 {
                break;
            }

            // Blocks that are already persisted
            #[expect(
                clippy::rest_pattern_accessible_field,
                reason = "Do not care about fields"
            )]
            match block {
                ClientDatabaseBlock::InMemory { .. } => {
                    // Prune
                }
                ClientDatabaseBlock::Persisted { .. }
                | ClientDatabaseBlock::PersistedConfirmed { .. } => {
                    // Already on disk, keep it in memory for later, but prune the tip
                    pruned_tip = true;
                    break;
                }
            }

            let parent_root = header.header().prefix.parent_root;
            self.block_roots.remove(&block_root_to_prune);
            fork_blocks.swap_remove(fork_offset);

            pruned_tip = true;

            // The parent is still needed by its other children
            if fork_blocks
                .iter()
                .any(|fork_block| fork_block.header().header().prefix.parent_root == parent_root)
            {
                break;
            }

            block_root_to_prune = parent_root;
        }

        pruned_tip
    }

    /// Confirm the block at block offset `block_confirmation_depth`.
    ///
    /// The block at that block offset must be an ancestor of the block at `best_number` that was
    /// just added, other blocks at that block offset were pruned by
    /// [`Self::prune_non_canonical_blocks()`] at
    /// [`ClientDatabaseInnerOptions::fork_pruning_block_offset()`] already.
    fn confirm_canonical_block(
        &mut self,
        best_number: BlockNumber,
        options: &ClientDatabaseInnerOptions,
    ) {
        // Blocks keep their `BlockDetails` in memory until they are confirmed here, and
        // `ChainInfo::header_with_details()` only returns them from memory. Block import needs them
        // for the parent of every block it imports. Fork blocks are only accepted above the fork
        // pruning block offset, so their parents are at most at it, which is exactly what is left
        // in memory:
        //
        // block offset                        block details
        // 0 ..= block_confirmation_depth - 2  in memory, fork blocks and their parents
        // block_confirmation_depth - 1        in memory, parents of the deepest fork blocks
        // block_confirmation_depth            dropped from memory here
        let block_offset = u64::from(options.block_confirmation_depth) as usize;

        let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
            // Nothing to confirm yet
            return;
        };

        // Mark the canonical block as confirmed
        let Some(canonical_block) = fork_blocks.first_mut() else {
            error!(
                %best_number,
                block_offset,
                "Have not found a canonical block to confirm, this is an implementation bug"
            );
            return;
        };

        replace_with_or_abort(canonical_block, |block| {
            #[expect(
                clippy::rest_pattern_accessible_field,
                reason = "Do not need other fields"
            )]
            match block {
                ClientDatabaseBlock::InMemory { .. } => {
                    // A write failure was already returned and is fatal, a dropped write is written
                    // again with the next new best block
                    debug!(
                        %best_number,
                        block_offset,
                        header = ?block.header(),
                        "Block to be confirmed is still in memory, because an earlier write of it \
                        failed or was dropped"
                    );
                    block
                }
                ClientDatabaseBlock::Persisted {
                    header,
                    block_details: _,
                    beacon_chain_block_details,
                    write_location,
                } => ClientDatabaseBlock::PersistedConfirmed {
                    header,
                    beacon_chain_block_details,
                    write_location,
                },
                ClientDatabaseBlock::PersistedConfirmed { .. } => {
                    error!(
                        %best_number,
                        block_offset,
                        header = ?block.header(),
                        "Block to be confirmed must not be confirmed yet, this is an \
                        implementation bug"
                    );
                    block
                }
            }
        });
    }

    /// Prune blocks other than the one at fork offset `0` at `block_offset` with their descendants
    fn prune_non_canonical_blocks(&mut self, block_offset: usize) {
        let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
            return;
        };

        let mut block_roots_to_prune = fork_blocks
            .drain(1..)
            .map(|block| *block.header().root())
            .collect::<Vec<_>>();
        let mut current_block_offset = block_offset;
        while !block_roots_to_prune.is_empty() {
            // Prune fork tips (if any)
            self.fork_tips
                .retain(|fork_tip| !block_roots_to_prune.contains(&fork_tip.root));

            // Prune removed block roots
            for block_root in &block_roots_to_prune {
                self.block_roots.remove(block_root);
            }

            // Block offset for direct descendants
            if let Some(next_block_offset) = current_block_offset.checked_sub(1) {
                current_block_offset = next_block_offset;
            } else {
                // Reached the tip
                break;
            }

            let fork_blocks = self
                .blocks
                .get_mut(current_block_offset)
                .expect("Lower block offset always exists; qed");

            // Collect descendants of pruned blocks to prune them next
            block_roots_to_prune = fork_blocks
                .drain_filter(|block| {
                    let header = block.header().header();

                    block_roots_to_prune.contains(&header.prefix.parent_root)
                })
                .map(|block| *block.header().root())
                .collect();
        }
    }
}

#[derive(Debug)]
struct SegmentHeadersCache {
    segment_headers_cache: Vec<SegmentHeader>,
}

impl SegmentHeadersCache {
    #[inline(always)]
    fn last_segment_header(&self) -> Option<SegmentHeader> {
        self.segment_headers_cache.last().copied()
    }

    #[inline(always)]
    fn max_local_segment_index(&self) -> Option<LocalSegmentIndex> {
        self.segment_headers_cache
            .last()
            .map(|segment_header| segment_header.index.as_inner())
    }

    #[inline(always)]
    fn get_segment_header(&self, local_segment_index: LocalSegmentIndex) -> Option<SegmentHeader> {
        self.segment_headers_cache
            .get(u64::from(local_segment_index) as usize)
            .copied()
    }

    /// Returns segment headers that [`Self::add_segment_headers()`] needs to add, skipping
    /// segment headers that are already present.
    ///
    /// Checks that segment indices of all of them follow the last segment header, without changing
    /// the cache.
    fn segment_headers_to_add(
        &self,
        mut segment_headers: Vec<SegmentHeader>,
    ) -> Result<Vec<SegmentHeader>, PersistSegmentHeadersError> {
        let mut maybe_last_local_segment_index = self.max_local_segment_index();

        if let Some(last_segment_index) = maybe_last_local_segment_index {
            // Skip already stored segment headers
            segment_headers
                .retain(|segment_header| segment_header.index.as_inner() > last_segment_index);
        }

        for segment_header in &segment_headers {
            let local_segment_index = segment_header.index.as_inner();
            if let Some(last_local_segment_index) = maybe_last_local_segment_index {
                if local_segment_index != last_local_segment_index + LocalSegmentIndex::ONE {
                    return Err(PersistSegmentHeadersError::MustFollowLastSegmentIndex {
                        local_segment_index,
                        last_local_segment_index,
                    });
                }
            } else if local_segment_index != LocalSegmentIndex::ZERO {
                return Err(PersistSegmentHeadersError::FirstSegmentIndexZero {
                    local_segment_index,
                });
            }

            maybe_last_local_segment_index.replace(local_segment_index);
        }

        Ok(segment_headers)
    }

    /// Add segment headers returned by [`Self::segment_headers_to_add()`], without changes to the
    /// cache in between
    fn add_segment_headers(&mut self, segment_headers: Vec<SegmentHeader>) {
        self.segment_headers_cache.extend(segment_headers);
    }
}

#[derive(Debug)]
struct SuperSegmentHeadersCache {
    super_segment_headers_cache: Vec<SuperSegmentHeader>,
}

impl SuperSegmentHeadersCache {
    #[inline(always)]
    fn last_super_segment_header(&self) -> Option<SuperSegmentHeader> {
        self.super_segment_headers_cache.last().copied()
    }

    #[inline]
    fn previous_super_segment_header(
        &self,
        target_block_number: BlockNumber,
    ) -> Option<SuperSegmentHeader> {
        let block_number = target_block_number.checked_sub(BlockNumber::ONE)?;
        let index = match self.super_segment_headers_cache.binary_search_by_key(
            &block_number,
            |super_segment_header| {
                super_segment_header
                    .target_beacon_chain_block_number
                    .as_inner()
            },
        ) {
            Ok(found_index) => found_index,
            Err(insert_index) => insert_index.checked_sub(1)?,
        };

        self.super_segment_headers_cache.get(index).copied()
    }

    #[inline(always)]
    fn get_super_segment_header(
        &self,
        local_segment_index: SuperSegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        self.super_segment_headers_cache
            .get(u64::from(local_segment_index) as usize)
            .copied()
    }

    #[inline(always)]
    fn get_super_segment_header_for_segment_index(
        &self,
        segment_index: SegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        let index = self
            .super_segment_headers_cache
            .binary_search_by_key(&segment_index, |super_segment_header| {
                super_segment_header.max_segment_index.as_inner()
            })
            .unwrap_or_else(|insert_index| insert_index);

        let super_segment_header = self.super_segment_headers_cache.get(index).copied()?;

        super_segment_header
            .segment_position(segment_index)
            .is_some()
            .then_some(super_segment_header)
    }

    /// Returns super segment headers that [`Self::add_super_segment_headers()`] needs to add,
    /// skipping super segment headers that are already present.
    ///
    /// Checks that super segment indices of all of them follow the last super segment header,
    /// without changing the cache.
    fn super_segment_headers_to_add(
        &self,
        mut super_segment_headers: Vec<SuperSegmentHeader>,
    ) -> Result<Vec<SuperSegmentHeader>, PersistSuperSegmentsError> {
        let mut maybe_last_super_segment_index = self
            .super_segment_headers_cache
            .last()
            .map(|header| header.index.as_inner());

        if let Some(last_super_segment_index) = maybe_last_super_segment_index {
            // Skip already stored super segment headers
            super_segment_headers.retain(|super_segment_header| {
                super_segment_header.index.as_inner() > last_super_segment_index
            });
        }

        for super_segment_header in &super_segment_headers {
            let super_segment_index = super_segment_header.index.as_inner();
            if let Some(last_super_segment_index) = maybe_last_super_segment_index {
                if super_segment_index != last_super_segment_index + SuperSegmentIndex::ONE {
                    return Err(PersistSuperSegmentsError::MustFollowLastSegmentIndex {
                        super_segment_index,
                        last_super_segment_index,
                    });
                }
            } else if super_segment_index != SuperSegmentIndex::ZERO {
                return Err(PersistSuperSegmentsError::FirstSegmentIndexZero {
                    super_segment_index,
                });
            }

            maybe_last_super_segment_index.replace(super_segment_index);
        }

        Ok(super_segment_headers)
    }

    /// Add super segment headers returned by [`Self::super_segment_headers_to_add()`], without
    /// changes to the cache in between
    fn add_super_segment_headers(&mut self, super_segment_headers: Vec<SuperSegmentHeader>) {
        self.super_segment_headers_cache
            .extend(super_segment_headers);
    }
}

/// Segment header or super segment header, which are written in pages of permanent page groups
trait PagedHeader: AnyBitPattern {
    /// Position among headers of this kind, from the first one
    fn position(&self) -> u64;

    /// Permanent storage item with a page of `headers`
    fn permanent_storage_item(headers: StorageItemSlice<Self>) -> StorageItemPermanent;

    /// Temporary storage item with `headers` after the last page
    fn temporary_storage_item(headers: StorageItemSlice<Self>) -> StorageItemTemporary;
}

impl PagedHeader for SegmentHeader {
    #[inline(always)]
    fn position(&self) -> u64 {
        u64::from(self.index.as_inner())
    }

    #[inline(always)]
    fn permanent_storage_item(headers: StorageItemSlice<Self>) -> StorageItemPermanent {
        StorageItemPermanent::SegmentHeaders(headers)
    }

    #[inline(always)]
    fn temporary_storage_item(headers: StorageItemSlice<Self>) -> StorageItemTemporary {
        StorageItemTemporary::SegmentHeaders(headers)
    }
}

impl PagedHeader for SuperSegmentHeader {
    #[inline(always)]
    fn position(&self) -> u64 {
        u64::from(self.index.as_inner())
    }

    #[inline(always)]
    fn permanent_storage_item(headers: StorageItemSlice<Self>) -> StorageItemPermanent {
        StorageItemPermanent::SuperSegmentHeaders(headers)
    }

    #[inline(always)]
    fn temporary_storage_item(headers: StorageItemSlice<Self>) -> StorageItemTemporary {
        StorageItemTemporary::SuperSegmentHeaders(headers)
    }
}

/// Pages of headers of one kind in permanent page groups
#[derive(Debug, Default)]
struct HeaderPages {
    /// The number of headers in pages, from the first header
    num_headers: usize,
}

impl HeaderPages {
    /// Check `headers` of a replayed storage item of `page_group_kind`, which must start right
    /// after the headers in pages. A permanent storage item must be a full page, its headers are in
    /// pages afterwards.
    fn check_read<Header>(
        &mut self,
        headers: &[Header],
        page_group_kind: PageGroupKind,
    ) -> Result<(), InvalidStorageItemError>
    where
        Header: PagedHeader,
    {
        let num_headers_per_page = StorageItemSlice::<Header>::NUM_ENTRIES_PER_PAGE;
        if page_group_kind == PageGroupKind::Permanent && headers.len() != num_headers_per_page {
            return Err(InvalidStorageItemError::HeaderPage {
                num_headers: headers.len(),
                num_headers_per_page,
            });
        }
        if let Some(first_header) = headers.first()
            && u64::try_from(self.num_headers) != Ok(first_header.position())
        {
            return Err(InvalidStorageItemError::HeadersAfterPages {
                first_header_position: first_header.position(),
                num_headers_in_pages: self.num_headers,
            });
        }
        if page_group_kind == PageGroupKind::Permanent {
            self.num_headers += num_headers_per_page;
        }

        Ok(())
    }

    /// Persist `new_headers` that follow `headers`: write every page they fill to permanent page
    /// groups, then the rest, if there is any, to temporary page groups.
    ///
    /// The number of headers in pages grows as soon as the write of a page is submitted, so a retry
    /// after this future is dropped doesn't write the page again, only its commit if that is still
    /// pending.
    async fn write<Header, StorageBackend>(
        &mut self,
        storage_backend_adapter: &mut StorageBackendAdapter<StorageBackend>,
        headers: &[Header],
        new_headers: &[Header],
    ) -> io::Result<()>
    where
        Header: PagedHeader,
        StorageBackend: ClientDatabaseStorageBackend,
    {
        // A commit left pending by a dropped future is written even if nothing else is
        storage_backend_adapter.write_pending_commit().await?;

        let num_headers_per_page = StorageItemSlice::<Header>::NUM_ENTRIES_PER_PAGE;
        let mut headers_after_pages = headers
            .iter()
            .chain(new_headers)
            .copied()
            .skip(self.num_headers);
        let chunks = iter::from_fn(|| {
            let chunk = headers_after_pages
                .by_ref()
                .take(num_headers_per_page)
                .collect::<Vec<_>>();
            (!chunk.is_empty()).then_some(chunk)
        });

        for entries in chunks {
            // Only the last chunk can be shorter than a page
            if entries.len() < num_headers_per_page {
                storage_backend_adapter
                    .write_storage_item(Header::temporary_storage_item(StorageItemSlice {
                        entries,
                    }))
                    .await?;
                continue;
            }

            let num_headers = &mut self.num_headers;
            storage_backend_adapter
                .write_storage_item_on_submitted(
                    Header::permanent_storage_item(StorageItemSlice { entries }),
                    || {
                        *num_headers += num_headers_per_page;
                    },
                )
                .await?;
        }

        Ok(())
    }
}

/// Storage backend adapter and the state that changes when writes are submitted rather than after
/// them
#[derive(Debug)]
struct Writer<StorageBackend> {
    storage_backend_adapter: StorageBackendAdapter<StorageBackend>,
    segment_header_pages: HeaderPages,
    super_segment_header_pages: HeaderPages,
}

// TODO: These are consensus state that belongs to beacon chain state, which a snap-syncing node
//  will download and verify against the state root of a block. Beacon chain state doesn't exist
//  yet, so for now such a node has no verifiable way to get them.
/// The highest local segment index of each shard included in super segments.
///
/// The number of shards is bounded and entries only ever increase.
#[derive(Debug, Default)]
struct ShardMaxLocalSegmentIndices {
    max_local_segment_indices: BTreeMap<ShardIndex, LocalSegmentIndex>,
    /// Shards from the least to the most recently written to the database
    write_order: VecDeque<ShardIndex>,
}

impl ShardMaxLocalSegmentIndices {
    /// Merge entries of a storage item written to the database, making them the most recently
    /// written
    fn add_written_entries(&mut self, entries: &[ShardMaxLocalSegmentIndex]) {
        for entry in entries {
            let ShardMaxLocalSegmentIndex {
                shard_index,
                local_segment_index,
            } = *entry;
            let local_segment_index = local_segment_index.as_inner();
            let max_local_segment_index = self
                .max_local_segment_indices
                .entry(shard_index)
                .or_insert(local_segment_index);
            *max_local_segment_index = (*max_local_segment_index).max(local_segment_index);
        }

        let written_shard_indices = entries
            .iter()
            .map(|entry| entry.shard_index)
            .collect::<HashSet<_>>();
        self.write_order
            .retain(|shard_index| !written_shard_indices.contains(shard_index));
        self.write_order
            .extend(entries.iter().map(|entry| entry.shard_index));
    }
}

// TODO: Hide implementation details
#[derive(Debug)]
struct State<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    data: StateData<Block>,
    segment_headers_cache: SegmentHeadersCache,
    super_segment_headers_cache: SuperSegmentHeadersCache,
    shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
    writer: AsyncRwLock<Writer<StorageBackend>>,
}

impl<Block, StorageBackend> State<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    #[inline(always)]
    fn best_tip(&self) -> &ForkTip {
        self.data
            .fork_tips
            .front()
            .expect("The best block is always present; qed")
    }

    #[inline(always)]
    fn best_block(&self) -> &ClientDatabaseBlock<Block> {
        self.data
            .blocks
            .front()
            .expect("The best block is always present; qed")
            .first()
            .expect("The best block is always present; qed")
    }

    /// Block at `ancestor_block_number` on the chain ending at `descendant_block_root`.
    ///
    /// If `ancestor_block_number` is the descendant's own number, the descendant is returned.
    /// Returns `None` if `ancestor_block_number` is higher than the descendant's number or if
    /// either block is not available.
    fn ancestor_block(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<&ClientDatabaseBlock<Block>> {
        let best_number = self.best_tip().number;

        let ancestor_block_offset =
            u64::from(best_number.checked_sub(ancestor_block_number)?) as usize;
        let ancestor_block_candidates = self.data.blocks.get(ancestor_block_offset)?;

        let descendant_block_number = *self.data.block_roots.get(descendant_block_root)?;
        if ancestor_block_number > descendant_block_number {
            return None;
        }
        let descendant_block_offset =
            u64::from(best_number.checked_sub(descendant_block_number)?) as usize;

        // Range of blocks where the first item is expected to contain a descendant
        let mut blocks_range_iter = self
            .data
            .blocks
            .iter()
            .enumerate()
            .skip(descendant_block_offset);

        let (_offset, descendant_block_candidates) = blocks_range_iter.next()?;
        let descendant_block = descendant_block_candidates
            .iter()
            .find(|block| &*block.header().root() == descendant_block_root)?;

        if ancestor_block_number == descendant_block_number {
            return Some(descendant_block);
        }

        // If there are no forks at this level, then this is the canonical chain and ancestor
        // block number we're looking for is the first block at the corresponding block number.
        // Similarly, if there is just a single ancestor candidate and descendant exists, it must be
        // the one we care about.
        if descendant_block_candidates.len() == 1 || ancestor_block_candidates.len() == 1 {
            return ancestor_block_candidates.first();
        }

        let mut parent_block_root = &descendant_block.header().header().prefix.parent_root;

        // Iterate over the blocks following descendant until ancestor is reached
        for (block_offset, parent_candidates) in blocks_range_iter {
            let parent_block = parent_candidates
                .iter()
                .find(|block| &*block.header().root() == parent_block_root)?;

            // When block offset matches, we found the block
            if block_offset == ancestor_block_offset {
                return Some(parent_block);
            }

            parent_block_root = &parent_block.header().header().prefix.parent_root;
        }

        None
    }
}

#[derive(Debug)]
struct BlockToPersist<'a, Block>
where
    Block: GenericOwnedBlock,
{
    block_offset: usize,
    fork_offset: usize,
    block: &'a Block,
    block_details: &'a BlockDetails,
}

#[derive(Debug)]
struct PersistedBlock {
    block_offset: usize,
    fork_offset: usize,
    write_location: WriteLocation,
}

#[derive(Debug)]
struct ClientDatabaseInnerOptions {
    block_confirmation_depth: BlockNumber,
    soft_confirmation_depth: BlockNumber,
    max_fork_tips: NonZeroUsize,
    max_fork_tip_distance: BlockNumber,
}

impl ClientDatabaseInnerOptions {
    /// Create options, checking that `block_confirmation_depth` is at least 2 and
    /// `soft_confirmation_depth` is smaller than `block_confirmation_depth`
    fn new(
        block_confirmation_depth: BlockNumber,
        soft_confirmation_depth: BlockNumber,
        max_fork_tips: NonZeroUsize,
        max_fork_tip_distance: BlockNumber,
    ) -> Result<Self, ClientDatabaseError> {
        if block_confirmation_depth < BlockNumber::from(2) {
            return Err(ClientDatabaseError::InvalidBlockConfirmationDepth);
        }

        if soft_confirmation_depth >= block_confirmation_depth {
            return Err(ClientDatabaseError::InvalidSoftConfirmationDepth);
        }

        Ok(Self {
            block_confirmation_depth,
            soft_confirmation_depth,
            max_fork_tips,
            max_fork_tip_distance,
        })
    }

    /// Block offset of the block that the next best block (block number `best_number + 1`)
    /// confirms, fork blocks are only accepted above it and other blocks there are pruned.
    ///
    /// With `block_confirmation_depth = 5` (see the block lifecycle in [`ClientDatabaseOptions`]):
    ///
    /// ```text
    /// block offset  block number  fork blocks
    ///            0  n             accepted
    ///            1  n - 1         accepted
    ///            2  n - 2         accepted
    ///            3  n - 3         accepted
    ///            4  n - 4         rejected, other blocks pruned,
    ///                             confirmed once n + 1 is imported
    /// ```
    #[inline(always)]
    fn fork_pruning_block_offset(&self) -> usize {
        let fork_pruning_block_offset = self
            .block_confirmation_depth
            .checked_sub(BlockNumber::ONE)
            .expect("Block confirmation depth is checked to be at least 2 in `Self::new()`; qed");

        u64::from(fork_pruning_block_offset) as usize
    }
}

#[derive(Debug)]
struct Inner<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    state: AsyncRwLock<State<Block, StorageBackend>>,
    options: ClientDatabaseInnerOptions,
}

/// State that [`ClientDatabase::open()`] reconstructs from storage items, with one method per
/// storage item, in the order they were written
struct Replay<'a, Block>
where
    Block: GenericOwnedBlock,
{
    options: &'a ClientDatabaseInnerOptions,
    state_data: StateData<Block>,
    segment_headers_cache: SegmentHeadersCache,
    segment_header_pages: HeaderPages,
    super_segment_headers_cache: SuperSegmentHeadersCache,
    super_segment_header_pages: HeaderPages,
    shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
}

impl<Block> Replay<'_, Block>
where
    Block: GenericOwnedBlock,
{
    fn add_block(
        &mut self,
        storage_item: StorageItemTemporaryBlock,
        page_offset: u32,
        num_pages: u32,
    ) -> Result<(), ClientDatabaseError> {
        let StorageItemTemporaryBlock {
            header,
            body,
            mmr_with_block,
            mut system_contract_states,
        } = storage_item;

        // Headers stay in memory for a long time and must not keep the memory of the whole page
        // group alive
        let header = Block::Header::from_buffer(header.into_standalone()).map_err(|_buffer| {
            ClientDatabaseError::InvalidStorageItem {
                storage_item: "block",
                page_offset,
                error: InvalidStorageItemError::BlockHeaderDecoding,
            }
        })?;
        let body = Block::Body::from_buffer(body).map_err(|_buffer| {
            ClientDatabaseError::InvalidStorageItem {
                storage_item: "block",
                page_offset,
                error: InvalidStorageItemError::BlockBodyDecoding,
            }
        })?;

        let block_root = *header.root();
        let block_number = header.header().prefix.number;

        // A block is written again when a future that wrote it was dropped before it was marked as
        // persisted, see `ClientDatabase::insert_new_best_block()`. Replaying it again would add
        // it as its own fork, pruning of which would also remove the original block with its
        // descendants.
        if self
            .state_data
            .block_roots
            .insert(block_root, block_number)
            .is_some()
        {
            return Ok(());
        }

        let maybe_best_number = self
            .state_data
            .blocks
            .front()
            .and_then(|block_forks| block_forks.first())
            .map(|best_block| {
                // Type inference is not working here for some reason
                let header: &Block::Header = best_block.header();

                header.header().prefix.number
            });

        let block_offset = if let Some(best_number) = maybe_best_number {
            if block_number <= best_number {
                u64::from(best_number - block_number) as usize
            } else {
                // The new best block must follow the previous best block
                if block_number - best_number != BlockNumber::ONE {
                    return Err(ClientDatabaseError::InvalidStorageItem {
                        storage_item: "block",
                        page_offset,
                        error: InvalidStorageItemError::BlockNumberAboveBestBlock {
                            block_number,
                            best_number,
                        },
                    });
                }

                self.state_data.blocks.push_front(SmallVec::new());
                // Will insert a new block at the front
                0
            }
        } else {
            self.state_data.blocks.push_front(SmallVec::new());
            // Will insert a new block at the front
            0
        };

        let Some(block_forks) = self.state_data.blocks.get_mut(block_offset) else {
            // Ignore the older block, other blocks at its height were already pruned anyway
            return Ok(());
        };

        // Contents stay in memory for a long time and must not keep the memory of the whole page
        // group alive
        let system_contract_states_mut = Arc::get_mut(&mut system_contract_states)
            .expect("Decoded above and not shared with anything yet; qed");
        for system_contract_state in system_contract_states_mut {
            system_contract_state.contents =
                mem::take(&mut system_contract_state.contents).into_standalone();
        }

        // Push a new block to the end of the list, we'll fix it up later
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBody>(&body)
            .map(|body| BeaconChainBlockDetails::from_body(body.body()));
        block_forks.push(ClientDatabaseBlock::Persisted {
            header,
            block_details: BlockDetails {
                mmr_with_block,
                system_contract_states,
            },
            beacon_chain_block_details,
            write_location: WriteLocation {
                page_offset,
                num_pages,
            },
        });

        // If a new block was inserted, prune forks and confirm a new canonical block to prune extra
        // in-memory information, like `ClientDatabase::insert_new_best_block()` does (see the
        // block lifecycle in `ClientDatabaseOptions`)
        if block_offset == 0 && block_forks.len() == 1 {
            // Deeper block offsets only have a single block, so ancestor walks stop there
            let fork_pruning_block_offset = self.options.fork_pruning_block_offset();

            // Block forks are in the order they were written in rather than in canonical order
            // here. Any block at a new highest block number descends from the only block that was
            // left at the fork pruning block offset when it was written, so the forks are adjusted
            // towards the block just read first.
            if self
                .state_data
                .blocks
                .get(fork_pruning_block_offset)
                .is_some_and(|block_forks| block_forks.len() > 1)
            {
                if !self.state_data.adjust_ancestor_block_forks(
                    block_root,
                    AncestorBlockForksWalk::UpToBlockOffset {
                        max_block_offset: fork_pruning_block_offset,
                    },
                ) {
                    return Err(ClientDatabaseError::FailedToAdjustAncestorBlockForks {
                        block_number,
                    });
                }

                self.state_data
                    .prune_non_canonical_blocks(fork_pruning_block_offset);
            }

            self.state_data
                .confirm_canonical_block(block_number, self.options);
        }

        Ok(())
    }

    /// Add segment headers of a storage item of `page_group_kind`, skipping the ones that are
    /// already present
    fn add_segment_headers(
        &mut self,
        storage_item: StorageItemSlice<SegmentHeader>,
        page_offset: u32,
        page_group_kind: PageGroupKind,
    ) -> Result<(), ClientDatabaseError> {
        self.segment_header_pages
            .check_read(&storage_item.entries, page_group_kind)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "segment headers",
                page_offset,
                error,
            })?;
        let segment_headers = self
            .segment_headers_cache
            .segment_headers_to_add(storage_item.entries)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "segment headers",
                page_offset,
                error: InvalidStorageItemError::SegmentHeaders { error },
            })?;
        self.segment_headers_cache
            .add_segment_headers(segment_headers);

        Ok(())
    }

    /// Add super segment headers of a storage item of `page_group_kind`, skipping the ones that are
    /// already present
    fn add_super_segment_headers(
        &mut self,
        storage_item: StorageItemSlice<SuperSegmentHeader>,
        page_offset: u32,
        page_group_kind: PageGroupKind,
    ) -> Result<(), ClientDatabaseError> {
        self.super_segment_header_pages
            .check_read(&storage_item.entries, page_group_kind)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "super segment headers",
                page_offset,
                error,
            })?;
        let super_segment_headers = self
            .super_segment_headers_cache
            .super_segment_headers_to_add(storage_item.entries)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "super segment headers",
                page_offset,
                error: InvalidStorageItemError::SuperSegmentHeaders { error },
            })?;
        self.super_segment_headers_cache
            .add_super_segment_headers(super_segment_headers);

        Ok(())
    }

    fn add_shard_max_local_segment_indices(
        &mut self,
        storage_item: StorageItemSlice<ShardMaxLocalSegmentIndex>,
    ) {
        self.shard_max_local_segment_indices
            .add_written_entries(&storage_item.entries);
    }
}

/// Client database
#[derive(Debug)]
pub struct ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    inner: Arc<Inner<Block, StorageBackend>>,
}

impl<Block, StorageBackend> Clone for ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

#[expect(clippy::empty_drop, reason = "Not implemented yet")]
impl<Block, StorageBackend> Drop for ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    fn drop(&mut self) {
        // TODO: Persist things that were not persisted yet to reduce the data loss on shutdown.
        //  Blocks must be written in the same order as in `Self::insert_new_best_block()`,
        //  `Self::open()` relies on it. A commit left pending by a dropped future has to be
        //  written too.
    }
}

impl<Block, StorageBackend> ChainInfo<Block> for ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    #[inline]
    fn best_root(&self) -> BlockRoot {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        self.inner.state.read_blocking().best_tip().root
    }

    #[inline]
    fn best_header(&self) -> Block::Header {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        self.inner
            .state
            .read_blocking()
            .best_block()
            .header()
            .clone()
    }

    #[inline]
    fn best_header_with_details(&self) -> (Block::Header, BlockDetails) {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();
        let best_block = state.best_block();
        (
            best_block.header().clone(),
            best_block
                .block_details()
                .expect("Always present for the best block; qed")
                .clone(),
        )
    }

    // TODO: Add fast path when `descendant_block_root` is the best block
    #[inline]
    fn ancestor_header(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<Block::Header> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .ancestor_block(ancestor_block_number, descendant_block_root)
            .map(|block| block.header().clone())
    }

    #[inline]
    fn header(&self, block_root: &BlockRoot) -> Option<Block::Header> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();
        let best_number = state.best_tip().number;

        let block_number = *state.data.block_roots.get(block_root)?;
        let block_offset = u64::from(best_number.checked_sub(block_number)?) as usize;
        let block_candidates = state.data.blocks.get(block_offset)?;

        block_candidates.iter().find_map(|block| {
            let header = block.header();

            if &*header.root() == block_root {
                Some(header.clone())
            } else {
                None
            }
        })
    }

    #[inline]
    fn header_with_details(&self, block_root: &BlockRoot) -> Option<(Block::Header, BlockDetails)> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();
        let best_number = state.best_tip().number;

        let block_number = *state.data.block_roots.get(block_root)?;
        let block_offset = u64::from(best_number.checked_sub(block_number)?) as usize;
        let block_candidates = state.data.blocks.get(block_offset)?;

        block_candidates.iter().find_map(|block| {
            let header = block.header();
            let block_details = block.block_details().cloned()?;

            if &*header.root() == block_root {
                Some((header.clone(), block_details))
            } else {
                None
            }
        })
    }

    #[inline]
    async fn block(&self, block_root: &BlockRoot) -> Result<Block, ReadBlockError> {
        let state = self.inner.state.read().await;
        let best_number = state.best_tip().number;

        let block_number = *state
            .data
            .block_roots
            .get(block_root)
            .ok_or(ReadBlockError::UnknownBlockRoot)?;
        let block_offset = u64::from(
            best_number
                .checked_sub(block_number)
                .expect("Known block roots always have valid block offset; qed"),
        ) as usize;
        let block_candidates = state
            .data
            .blocks
            .get(block_offset)
            .expect("Valid block offsets always have block entries; qed");

        for block_candidate in block_candidates {
            let header = block_candidate.header();

            if &*header.root() == block_root {
                return match block_candidate.full_block() {
                    FullBlock::InMemory(block) => Ok(block.clone()),
                    FullBlock::Persisted {
                        header,
                        write_location,
                    } => {
                        let writer = state.writer.read().await;

                        let storage_item = writer
                            .storage_backend_adapter
                            .read_storage_item::<StorageItemTemporary>(write_location)
                            .await?;

                        let StorageItemTemporary::Block(storage_item_block) = storage_item else {
                            return Err(ReadBlockError::StorageItemReadError {
                                error: io::Error::other("Storage item is not a block"),
                            });
                        };

                        let StorageItemTemporaryBlock {
                            header: _,
                            body,
                            mmr_with_block: _,
                            system_contract_states: _,
                        } = storage_item_block;

                        let body = Block::Body::from_buffer(body)
                            .map_err(|_buffer| ReadBlockError::FailedToDecode)?;

                        Block::from_parts(header.clone(), body)
                            .map_err(|_parts| ReadBlockError::FailedToDecode)
                    }
                };
            }
        }

        unreachable!("Known block root always has block candidate associated with it; qed")
    }

    #[inline]
    fn last_segment_header(&self) -> Option<SegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();
        state.segment_headers_cache.last_segment_header()
    }

    #[inline]
    fn get_segment_header(&self, segment_index: LocalSegmentIndex) -> Option<SegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .segment_headers_cache
            .get_segment_header(segment_index)
    }

    fn segment_headers_for_block(&self, block_number: BlockNumber) -> Vec<SegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        let Some(last_local_segment_index) = state.segment_headers_cache.max_local_segment_index()
        else {
            // Not initialized
            return Vec::new();
        };

        // Special case for the initial segment (for beacon chain genesis block)
        if Block::Block::SHARD_KIND == RealShardKind::BeaconChain
            && block_number == BlockNumber::ONE
        {
            // If there is a segment index present, and we store monotonically increasing segment
            // headers, then the first header exists
            return vec![
                state
                    .segment_headers_cache
                    .get_segment_header(LocalSegmentIndex::ZERO)
                    .expect("Segment headers are stored in monotonically increasing order; qed"),
            ];
        }

        if last_local_segment_index == LocalSegmentIndex::ZERO {
            // Genesis segment already included in block #1
            return Vec::new();
        }

        let mut current_local_segment_index = last_local_segment_index;
        loop {
            // If the current segment index present, and we store monotonically increasing segment
            // headers, then the current segment header exists as well.
            let current_segment_header = state
                .segment_headers_cache
                .get_segment_header(current_local_segment_index)
                .expect("Segment headers are stored in monotonically increasing order; qed");

            // The block immediately after the archived segment adding the confirmation depth
            let target_block_number = current_segment_header.last_archived_block.number()
                + BlockNumber::ONE
                + self.inner.options.block_confirmation_depth;
            if target_block_number == block_number {
                let mut headers_for_block = vec![current_segment_header];

                // Check block spanning multiple segments
                let last_archived_block_number = current_segment_header.last_archived_block.number;
                let mut local_segment_index = current_local_segment_index - LocalSegmentIndex::ONE;

                while let Some(segment_header) = state
                    .segment_headers_cache
                    .get_segment_header(local_segment_index)
                {
                    if segment_header.last_archived_block.number == last_archived_block_number {
                        headers_for_block.insert(0, segment_header);
                        local_segment_index -= LocalSegmentIndex::ONE;
                    } else {
                        break;
                    }
                }

                return headers_for_block;
            }

            // iterate segments further
            if target_block_number > block_number {
                // no need to check the initial segment
                if current_local_segment_index > LocalSegmentIndex::ONE {
                    current_local_segment_index -= LocalSegmentIndex::ONE;
                } else {
                    break;
                }
            } else {
                // No segment headers required
                return Vec::new();
            }
        }

        // No segment headers required
        Vec::new()
    }
}

impl<Block, StorageBackend> ChainInfoWrite<Block> for ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    async fn persist_block(
        &self,
        block: Block,
        block_details: BlockDetails,
    ) -> Result<PersistedBlockInfo, PersistBlockError> {
        let mut state = self.inner.state.write().await;
        let best_number = state.best_tip().number;

        let header = block.header().header();

        let block_number = header.prefix.number;
        let block_root = *header.root();

        // A known block would be stored again as a separate fork block, pruning of which would
        // also remove the original block
        if state.data.block_roots.contains_key(&block_root) {
            return Err(PersistBlockError::AlreadyKnown);
        }

        if best_number == BlockNumber::ZERO && block_number != BlockNumber::ONE {
            // Special case when syncing on top of the fresh database
            Self::insert_first_block(&mut state.data, block, block_details);

            return Ok(PersistedBlockInfo { is_new_best: true });
        }

        if block_number == best_number + BlockNumber::ONE {
            Self::insert_new_best_block(state, &self.inner, block, block_details).await?;

            return Ok(PersistedBlockInfo { is_new_best: true });
        }

        let block_offset = u64::from(
            best_number
                .checked_sub(block_number)
                .ok_or(PersistBlockError::MissingParent)?,
        ) as usize;

        // A fork block at the fork pruning block offset or deeper could only become a part of the
        // best chain with a reorg of at least `block_confirmation_depth` blocks (see the block
        // lifecycle in `ClientDatabaseOptions`)
        if block_offset >= self.inner.options.fork_pruning_block_offset() {
            return Err(PersistBlockError::OutsideAcceptableRange);
        }

        // The parent may have been pruned after block import checked it and before this write
        // lock was taken
        if !state
            .data
            .block_roots
            .contains_key(&header.prefix.parent_root)
        {
            return Err(PersistBlockError::MissingParent);
        }

        let state = &mut *state;

        let block_forks = state.data.blocks.get_mut(block_offset).ok_or_else(|| {
            error!(
                %block_number,
                %block_offset,
                "Block offset of the fork block is missing even though its parent is known, this \
                is an implementation bug"
            );

            PersistBlockError::OutsideAcceptableRange
        })?;

        for (index, fork_tip) in state.data.fork_tips.iter_mut().enumerate() {
            // Block's parent is no longer a fork tip, remove it
            if fork_tip.root == header.prefix.parent_root {
                state.data.fork_tips.remove(index);
                break;
            }
        }

        // Insert at position 1, which means the most recent tip, which doesn't correspond to
        // the best block
        state.data.fork_tips.insert(
            1,
            ForkTip {
                number: block_number,
                root: block_root,
            },
        );
        state.data.block_roots.insert(block_root, block_number);
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
            .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
        block_forks.push(ClientDatabaseBlock::InMemory {
            block,
            block_details,
            beacon_chain_block_details,
        });

        // Forks at or below soft confirmation depth are not persisted here, such forks are only
        // imported as part of a chain that is about to become the best chain and are persisted by
        // `Self::insert_new_best_block()` once it does

        state
            .data
            .prune_outdated_fork_tips(best_number, &self.inner.options);

        Ok(PersistedBlockInfo { is_new_best: false })
    }

    async fn persist_segment_headers(
        &self,
        segment_headers: Vec<SegmentHeader>,
    ) -> Result<(), PersistSegmentHeadersError> {
        // Upgradable read lock allows reads, while preventing segment headers modifications until
        // segment headers are added below
        // TODO: This assumes that the second guarantee in
        //  https://github.com/smol-rs/async-lock/issues/100 is satisfied for upgradable read locks
        //  too. If not, blocking read locks in other places will cause issues.
        let state = self.inner.state.upgradable_read().await;

        let segment_headers = state
            .segment_headers_cache
            .segment_headers_to_add(segment_headers)?;

        if segment_headers.is_empty() {
            return Ok(());
        }

        {
            let mut writer = state.writer.write().await;
            let writer = &mut *writer;
            writer
                .segment_header_pages
                .write(
                    &mut writer.storage_backend_adapter,
                    &state.segment_headers_cache.segment_headers_cache,
                    &segment_headers,
                )
                .await?;
        }

        // Segment headers are only added once their writes are submitted. If the future is dropped
        // before that, they are written again on retry rather than skipped as already present, and
        // segment headers that follow them are rejected rather than written after a missing
        // segment index. On retry, pages whose writes were submitted are not written again, but the
        // temporary storage item is, which `Self::open()` replays once.
        let mut state = RwLockUpgradableReadGuard::upgrade(state).await;
        state
            .segment_headers_cache
            .add_segment_headers(segment_headers);

        Ok(())
    }
}

impl<StorageBackend> BeaconChainInfo for ClientDatabase<OwnedBeaconChainBlock, StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    fn shard_segment_roots(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Result<Arc<[ShardSegmentRoot]>, ShardSegmentRootsError> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        let block = state
            .ancestor_block(ancestor_block_number, descendant_block_root)
            .ok_or(ShardSegmentRootsError::BlockMissing {
                block_number: ancestor_block_number,
            })?;

        Ok(Arc::clone(
            &block
                .beacon_chain_block_details()
                .as_ref()
                .expect("Always present in the beacon chain block; qed")
                .shard_segment_roots,
        ))
    }

    #[inline]
    fn last_super_segment_header(&self) -> Option<SuperSegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();
        state
            .super_segment_headers_cache
            .last_super_segment_header()
    }

    #[inline]
    fn previous_super_segment_header(
        &self,
        block_number: BlockNumber,
    ) -> Option<SuperSegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .super_segment_headers_cache
            .previous_super_segment_header(block_number)
    }

    #[inline]
    fn get_super_segment_header(
        &self,
        super_segment_index: SuperSegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .super_segment_headers_cache
            .get_super_segment_header(super_segment_index)
    }

    fn get_super_segment_header_for_segment_index(
        &self,
        segment_index: SegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .super_segment_headers_cache
            .get_super_segment_header_for_segment_index(segment_index)
    }

    #[inline]
    fn shard_max_local_segment_index(&self, shard_index: ShardIndex) -> Option<LocalSegmentIndex> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .shard_max_local_segment_indices
            .max_local_segment_indices
            .get(&shard_index)
            .copied()
    }
}

impl<StorageBackend> BeaconChainInfoWrite for ClientDatabase<OwnedBeaconChainBlock, StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    async fn persist_super_segments(
        &self,
        super_segments: &[SuperSegment],
    ) -> Result<bool, PersistSuperSegmentsError> {
        // Upgradable read lock allows reads, while preventing super segment headers and shard max
        // local segment indices modifications until they are updated below
        // TODO: This assumes that the second guarantee in
        //  https://github.com/smol-rs/async-lock/issues/100 is satisfied for upgradable read locks
        //  too. If not, blocking read locks in other places will cause issues.
        let state = self.inner.state.upgradable_read().await;

        let super_segment_headers = state
            .super_segment_headers_cache
            .super_segment_headers_to_add(
                super_segments
                    .iter()
                    .map(|super_segment| super_segment.header)
                    .collect(),
            )?;

        let Some(first_added_super_segment_index) = super_segment_headers
            .first()
            .map(|super_segment_header| super_segment_header.index.as_inner())
        else {
            return Ok(false);
        };

        let mut changed_entries = BTreeMap::<ShardIndex, LocalSegmentIndex>::new();
        // Super segments that were already present are skipped
        for super_segment in super_segments.iter().filter(|super_segment| {
            super_segment.header.index.as_inner() >= first_added_super_segment_index
        }) {
            for segment_root in super_segment.segment_roots.iter() {
                let ShardSegmentRootWithPosition {
                    shard_index,
                    segment_position: _,
                    local_segment_index,
                    segment_root: _,
                } = *segment_root;

                if state
                    .shard_max_local_segment_indices
                    .max_local_segment_indices
                    .get(&shard_index)
                    .is_none_or(|&max_local_segment_index| {
                        max_local_segment_index < local_segment_index
                    })
                {
                    let max_local_segment_index = changed_entries
                        .entry(shard_index)
                        .or_insert(local_segment_index);
                    *max_local_segment_index = (*max_local_segment_index).max(local_segment_index);
                }
            }
        }

        let maybe_shard_max_local_segment_indices = if changed_entries.is_empty() {
            None
        } else {
            let mut storage_item = StorageItemSlice {
                entries: changed_entries
                    .iter()
                    .map(
                        |(&shard_index, &local_segment_index)| ShardMaxLocalSegmentIndex {
                            shard_index,
                            local_segment_index: Unaligned::from(local_segment_index),
                        },
                    )
                    .collect(),
            };
            // The rest of the last page is filled with the least recently written other entries,
            // such that every entry is eventually written again and older page groups can be
            // pruned without losing anything
            let other_entries = state
                .shard_max_local_segment_indices
                .write_order
                .iter()
                .filter(|shard_index| !changed_entries.contains_key(shard_index))
                .take(storage_item.num_free_entries_in_last_page())
                .map(|&shard_index| {
                    let max_local_segment_index = state
                        .shard_max_local_segment_indices
                        .max_local_segment_indices
                        .get(&shard_index)
                        .copied()
                        .expect(
                            "Shards are added to the write order together with their entries; qed",
                        );

                    ShardMaxLocalSegmentIndex {
                        shard_index,
                        local_segment_index: Unaligned::from(max_local_segment_index),
                    }
                })
                .collect::<Vec<_>>();
            storage_item.entries.extend(other_entries);

            Some(storage_item.entries)
        };

        {
            let mut writer = state.writer.write().await;
            let writer = &mut *writer;

            // Written before super segment headers, so after a crash in between the map can only
            // be ahead for a super segment that will be persisted again when its block is imported
            // again. Pages of super segment headers are committed in the temporary log after this
            // storage item, so they are not replayed without it.
            // TODO: Every storage item takes at least a page, so combining small storage items
            //  like this one and the one with super segment headers into a single write would
            //  reduce write amplification, either as a storage item with more contents or as
            //  storage items nested in a single one, which could also hold next page group entries
            //  and commits
            if let Some(entries) = &maybe_shard_max_local_segment_indices {
                writer
                    .storage_backend_adapter
                    .write_storage_item(StorageItemTemporary::ShardMaxLocalSegmentIndices(
                        StorageItemSlice {
                            entries: entries.clone(),
                        },
                    ))
                    .await?;
            }

            writer
                .super_segment_header_pages
                .write(
                    &mut writer.storage_backend_adapter,
                    &state
                        .super_segment_headers_cache
                        .super_segment_headers_cache,
                    &super_segment_headers,
                )
                .await?;
        }

        // Super segment headers and shard max local segment indices are only updated once all
        // writes are submitted, like in `ChainInfoWrite::persist_segment_headers()`. Shard max
        // local segment indices that were written before a future was dropped are written again on
        // retry, which `Self::open()` merges.
        let mut state = RwLockUpgradableReadGuard::upgrade(state).await;
        if let Some(entries) = &maybe_shard_max_local_segment_indices {
            state
                .shard_max_local_segment_indices
                .add_written_entries(entries);
        }
        state
            .super_segment_headers_cache
            .add_super_segment_headers(super_segment_headers);

        Ok(true)
    }
}

impl<Block, StorageBackend> ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Open the existing database.
    ///
    /// NOTE: The database needs to be formatted with [`Self::format()`] before it can be used.
    ///
    /// Opening replays storage items in the order they were written. Every block read at a new
    /// highest block number is handled like a new best block: forks are adjusted towards it, other
    /// blocks at block offset `block_confirmation_depth - 1` are pruned, then the block at block
    /// offset `block_confirmation_depth` is confirmed (see the block lifecycle in
    /// [`ClientDatabaseOptions`]). The best block after opening is the last block written at the
    /// highest stored block number. It may be behind or on a different fork than the best block
    /// before shutdown, the node re-syncs from there.
    ///
    /// A database that stores another chain or was opened with another block confirmation depth
    /// before is not opened, see the chain parameters of the database in the crate documentation.
    pub async fn open<GBB>(
        options: ClientDatabaseOptions<GBB, StorageBackend>,
    ) -> Result<Self, ClientDatabaseError>
    where
        GBB: FnOnce() -> GenesisBlockBuilderResult<Block>,
    {
        let ClientDatabaseOptions {
            write_buffer_size,
            block_confirmation_depth,
            soft_confirmation_depth,
            max_fork_tips,
            max_fork_tip_distance,
            genesis_block_builder,
            storage_backend,
        } = options;
        let options = ClientDatabaseInnerOptions::new(
            block_confirmation_depth,
            soft_confirmation_depth,
            max_fork_tips,
            max_fork_tip_distance,
        )?;

        let GenesisBlockBuilderResult {
            block: genesis_block,
            system_contract_states: genesis_system_contract_states,
        } = genesis_block_builder();
        let chain_parameters = StorageItemPermanentChainParameters {
            genesis_root: *genesis_block.header().header().root(),
            block_confirmation_depth,
        };
        let mut has_chain_parameters = false;

        let mut replay = Replay {
            options: &options,
            state_data: StateData {
                fork_tips: VecDeque::new(),
                block_roots: HashMap::default(),
                blocks: VecDeque::new(),
            },
            segment_headers_cache: SegmentHeadersCache {
                segment_headers_cache: Vec::new(),
            },
            segment_header_pages: HeaderPages::default(),
            super_segment_headers_cache: SuperSegmentHeadersCache {
                super_segment_headers_cache: Vec::new(),
            },
            super_segment_header_pages: HeaderPages::default(),
            shard_max_local_segment_indices: ShardMaxLocalSegmentIndices::default(),
        };

        let storage_item_handler = |storage_item| match storage_item {
            ReplayedStorageItem::Permanent(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages: _,
            }) => match storage_item {
                StorageItemPermanent::PageGroupHeader(_)
                | StorageItemPermanent::NextPageGroup(_) => {
                    unreachable!("Logs handle page group headers and next page group entries; qed")
                }
                StorageItemPermanent::ChainParameters(stored_chain_parameters) => {
                    chain_parameters.check_stored(&stored_chain_parameters)?;
                    has_chain_parameters = true;
                    Ok(())
                }
                StorageItemPermanent::SegmentHeaders(storage_item) => {
                    replay.add_segment_headers(storage_item, page_offset, PageGroupKind::Permanent)
                }
                StorageItemPermanent::SuperSegmentHeaders(storage_item) => replay
                    .add_super_segment_headers(storage_item, page_offset, PageGroupKind::Permanent),
            },
            ReplayedStorageItem::Temporary(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages,
            }) => {
                // The chain parameters are committed first, so they are checked before anything
                // else is replayed
                if !has_chain_parameters {
                    return Err(
                        ClientDatabaseError::TemporaryStorageItemBeforeChainParameters {
                            page_offset,
                        },
                    );
                }

                match storage_item {
                    StorageItemTemporary::PageGroupHeader(_)
                    | StorageItemTemporary::NextPageGroup(_) => {
                        unreachable!(
                            "Logs handle page group headers and next page group entries; qed"
                        )
                    }
                    StorageItemTemporary::Commit(_) => {
                        unreachable!("Storage backend adapter handles commits; qed")
                    }
                    StorageItemTemporary::Block(storage_item) => {
                        replay.add_block(storage_item, page_offset, num_pages)
                    }
                    StorageItemTemporary::SegmentHeaders(storage_item) => replay
                        .add_segment_headers(storage_item, page_offset, PageGroupKind::Temporary),
                    StorageItemTemporary::SuperSegmentHeaders(storage_item) => replay
                        .add_super_segment_headers(
                            storage_item,
                            page_offset,
                            PageGroupKind::Temporary,
                        ),
                    StorageItemTemporary::ShardMaxLocalSegmentIndices(storage_item) => {
                        replay.add_shard_max_local_segment_indices(storage_item);
                        Ok(())
                    }
                }
            }
        };

        let mut storage_backend_adapter =
            StorageBackendAdapter::open(write_buffer_size, storage_item_handler, storage_backend)
                .await?;
        // A database without chain parameters is empty and starts with the genesis block below
        if !has_chain_parameters {
            storage_backend_adapter
                .write_storage_item(StorageItemPermanent::ChainParameters(chain_parameters))
                .await
                .map_err(|error| ClientDatabaseError::FailedToWriteChainParameters { error })?;
        }
        let Replay {
            options: _,
            mut state_data,
            segment_headers_cache,
            segment_header_pages,
            super_segment_headers_cache,
            super_segment_header_pages,
            shard_max_local_segment_indices,
        } = replay;

        // NOTE: Confirmation is not stored, a deep reorg right after opening may revert blocks that
        // were confirmed before shutdown, consumers like the archiver then fail loudly, as intended
        if let Some(best_block) = state_data.blocks.front().and_then(|block_forks| {
            // The best block is the last block written at the highest block number, block forks
            // are in the order they were written in
            block_forks.last()
        }) {
            // Type inference is not working here for some reason
            let header: &Block::Header = best_block.header();
            let header = header.header();
            let block_number = header.prefix.number;
            let block_root = *header.root();

            // Block forks are in the order they were written in, so all block offsets that may
            // have forks are adjusted
            if !state_data.adjust_ancestor_block_forks(
                block_root,
                AncestorBlockForksWalk::UpToBlockOffset {
                    max_block_offset: options.fork_pruning_block_offset(),
                },
            ) {
                return Err(ClientDatabaseError::FailedToAdjustAncestorBlockForks { block_number });
            }

            // Store the best block as the first and only fork tip
            state_data.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
        } else {
            // If the database is empty, initialize everything with the genesis block
            let block_number = genesis_block.header().header().prefix.number;
            let block_root = chain_parameters.genesis_root;

            state_data.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
            state_data.block_roots.insert(block_root, block_number);
            let beacon_chain_block_details =
                <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&genesis_block)
                    .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
            state_data
                .blocks
                .push_front(smallvec![ClientDatabaseBlock::InMemory {
                    block: genesis_block,
                    block_details: BlockDetails {
                        system_contract_states: genesis_system_contract_states,
                        mmr_with_block: Arc::new({
                            let mut mmr = BlockMerkleMountainRange::new();
                            mmr.add_leaf(&block_root);
                            mmr
                        })
                    },
                    beacon_chain_block_details,
                }]);
        }

        let state = State {
            data: state_data,
            segment_headers_cache,
            super_segment_headers_cache,
            shard_max_local_segment_indices,
            writer: AsyncRwLock::new(Writer {
                storage_backend_adapter,
                segment_header_pages,
                super_segment_header_pages,
            }),
        };

        let inner = Inner {
            state: AsyncRwLock::new(state),
            options,
        };

        Ok(Self {
            inner: Arc::new(inner),
        })
    }

    /// Format a new database
    pub async fn format(
        storage_backend: &StorageBackend,
        options: ClientDatabaseFormatOptions,
    ) -> Result<(), ClientDatabaseFormatError> {
        StorageBackendAdapter::format(storage_backend, options).await
    }

    fn insert_first_block(state: &mut StateData<Block>, block: Block, block_details: BlockDetails) {
        // If the database is empty, initialize everything with the genesis block
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();

        state.fork_tips.clear();
        state.fork_tips.push_front(ForkTip {
            number: block_number,
            root: block_root,
        });
        state.block_roots.clear();
        state.block_roots.insert(block_root, block_number);
        state.blocks.clear();
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
            .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
        state
            .blocks
            .push_front(smallvec![ClientDatabaseBlock::InMemory {
                block,
                block_details,
                beacon_chain_block_details,
            }]);
    }

    async fn insert_new_best_block(
        mut state: AsyncRwLockWriteGuard<'_, State<Block, StorageBackend>>,
        inner: &Inner<Block, StorageBackend>,
        block: Block,
        block_details: BlockDetails,
    ) -> Result<(), PersistBlockError> {
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();
        let parent_root = header.prefix.parent_root;

        // Adjust the relative order of forks to ensure the first index always corresponds to
        // ancestors of the new best block
        if !state
            .data
            .adjust_ancestor_block_forks(parent_root, AncestorBlockForksWalk::UntilCanonical)
        {
            return Err(PersistBlockError::MissingParent);
        }

        // Store new block in the state
        {
            for (index, fork_tip) in state.data.fork_tips.iter_mut().enumerate() {
                // Block's parent is no longer a fork tip, remove it
                if fork_tip.root == parent_root {
                    state.data.fork_tips.remove(index);
                    break;
                }
            }

            state.data.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
            state.data.block_roots.insert(block_root, block_number);
            let beacon_chain_block_details =
                <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
                    .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
            state
                .data
                .blocks
                .push_front(smallvec![ClientDatabaseBlock::InMemory {
                    block,
                    block_details: block_details.clone(),
                    beacon_chain_block_details,
                }]);
        }

        let options = &inner.options;

        // The new best block shifted all block offsets by one, other blocks that reached the fork
        // pruning block offset could only become a part of the best chain with a reorg of
        // `block_confirmation_depth` blocks now (see the block lifecycle in
        // `ClientDatabaseOptions`)
        state
            .data
            .prune_non_canonical_blocks(options.fork_pruning_block_offset());
        state.data.confirm_canonical_block(block_number, options);
        state.data.prune_outdated_fork_tips(block_number, options);

        // Convert write lock into upgradable read lock to allow reads, while preventing concurrent
        // block modifications
        // TODO: This assumes both guarantees in https://github.com/smol-rs/async-lock/issues/100
        //  are satisfied. If not, blocking read locks in other places will cause issues.
        let state = AsyncRwLockWriteGuard::downgrade_to_upgradable(state);

        let mut blocks_to_persist = Vec::new();
        for block_offset in u64::from(options.soft_confirmation_depth) as usize.. {
            let Some(fork_blocks) = state.data.blocks.get(block_offset) else {
                break;
            };

            let len_before = blocks_to_persist.len();
            fork_blocks
                .iter()
                .enumerate()
                .filter_map(|(fork_offset, client_database_block)| {
                    #[expect(
                        clippy::rest_pattern_accessible_field,
                        reason = "Do not need other fields"
                    )]
                    match client_database_block {
                        ClientDatabaseBlock::InMemory {
                            block,
                            block_details,
                            beacon_chain_block_details: _,
                        } => Some(BlockToPersist {
                            block_offset,
                            fork_offset,
                            block,
                            block_details,
                        }),
                        ClientDatabaseBlock::Persisted { .. }
                        | ClientDatabaseBlock::PersistedConfirmed { .. } => {
                            // Already persisted
                            None
                        }
                    }
                })
                .collect_into(&mut blocks_to_persist);

            if blocks_to_persist.len() == len_before {
                break;
            }
        }

        // Persist blocks from older to newer: the deepest block offset first and within each block
        // offset the canonical block at fork offset `0` last. The scan above stops at the first
        // block offset without blocks to persist, so a block is never written before its parent.
        // `Self::open()` relies on this order.
        let mut persisted_blocks = Vec::with_capacity(blocks_to_persist.len());
        {
            let mut writer = state.writer.write().await;

            for block_to_persist in blocks_to_persist.into_iter().rev() {
                let BlockToPersist {
                    block_offset,
                    fork_offset,
                    block,
                    block_details,
                } = block_to_persist;

                let write_location = writer
                    .storage_backend_adapter
                    .write_storage_item(StorageItemTemporary::Block(StorageItemTemporaryBlock {
                        header: block.header().buffer().clone(),
                        body: block.body().buffer().clone(),
                        mmr_with_block: Arc::clone(&block_details.mmr_with_block),
                        system_contract_states: Arc::clone(&block_details.system_contract_states),
                    }))
                    .await?;

                persisted_blocks.push(PersistedBlock {
                    block_offset,
                    fork_offset,
                    write_location,
                });
            }
        }

        // Convert blocks to persisted. A future dropped before this leaves blocks in memory, which
        // are written again with the next new best block, including blocks whose write was
        // submitted already. `Self::open()` replays such blocks once.
        let mut state = RwLockUpgradableReadGuard::upgrade(state).await;
        for persisted_block in persisted_blocks {
            let PersistedBlock {
                block_offset,
                fork_offset,
                write_location,
            } = persisted_block;

            let block = state
                .data
                .blocks
                .get_mut(block_offset)
                .expect("Still holding the same lock since last check; qed")
                .get_mut(fork_offset)
                .expect("Still holding the same lock since last check; qed");

            replace_with_or_abort(block, |block| {
                if let ClientDatabaseBlock::InMemory {
                    block,
                    block_details,
                    beacon_chain_block_details,
                } = block
                {
                    let (header, _body) = block.split();

                    ClientDatabaseBlock::Persisted {
                        header,
                        block_details,
                        beacon_chain_block_details,
                        write_location,
                    }
                } else {
                    unreachable!("Still holding the same lock since last check; qed");
                }
            });
        }

        // TODO: Prune blocks that are no longer necessary
        // TODO: Prune unused page groups here or elsewhere? Page groups that contain blocks whose
        //  block number is within `block_confirmation_depth` of the highest stored block number
        //  must not be freed, `Self::open()` needs them to prune forks and find the canonical
        //  blocks to confirm. Once older page groups are freed, block numbers below that window
        //  may only have forks that are not ancestors of the best block left, `Self::open()`
        //  currently confirms such a fork and needs to drop it instead. Add a test for this
        //  together with freeing, it also pins the bound of
        //  `AncestorBlockForksWalk::UpToBlockOffset`: an unbounded walk fails to find the
        //  canonical ancestor at such a block number. Freeing must also carry forward what
        //  permanent page groups don't hold, like headers after the last page and the highest
        //  local segment indices of shards.

        Ok(())
    }
}
