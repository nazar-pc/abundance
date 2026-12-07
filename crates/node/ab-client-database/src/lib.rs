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
//! Page groups of each kind form an append-only log. A page group holds storage items, each
//! occupying whole pages: a page group header first, then storage items in the order they were
//! written. The last page is left for a "next page group" storage item, which names the page group
//! the log continues in. Every storage item holds its sequence number and a link to the previous
//! storage item of the log, so the log can only be read in the order it was written.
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
//! The block lifecycle in [`ClientDatabaseOptions`] describes which blocks are kept in memory and
//! when they are written to disk. The oldest block in memory is the base block. It is checked with
//! every new best block, but the worker is only notified of it once it is persisted and then each
//! time it moves to another page group, so about once per page group. The new base block takes
//! effect when the next temporary page group header is written.
//! Each temporary page group header records the base block and the last committed permanent storage
//! item at that time. Writing it frees the temporary page groups in front of the page group of the
//! base block. Some storage items in them are still needed, so the worker writes them again before
//! it sets the new base block: the highest local segment indices of shards last written in front of
//! the base block, and the segment headers and super segment headers after the last page. The
//! latter take less than a page each, so they are simply written again every time.
//!
//! The permanent log always starts with the first page group, since permanent page groups are never
//! freed. The temporary log starts in the page group of the base block recorded in a temporary page
//! group header, or in the first temporary page group if it records none.
//! [`ClientDatabase::open()`] reads the first page of every page group and tries temporary page
//! group headers newest first: it replays from the base block each one records, and accepts the
//! first one the temporary log reaches. The permanent log is replayed up to the permanent storage
//! item recorded in the first temporary page group header of the temporary log. Then both logs are
//! replayed together, one page group of each at a time, and the state in memory is reconstructed
//! from their storage items. Page groups on neither log are free. Writing continues after the last
//! storage item of the temporary log and the last committed permanent storage item, overwriting
//! whatever is left there. The base block recorded in the accepted temporary page group header
//! counts as the last one the worker was notified of. Replay starts at it, and the storage items
//! written again when it was set come after it in the log.
//!
//! ## Worker
//!
//! [`ClientDatabase::open()`] returns a [`ClientDatabaseWorker`] together with the database, which
//! the caller runs. The worker is the only writer, it writes tasks one at a time, in the order they
//! were sent.
//!
//! [`ClientDatabaseWorker`]: worker::ClientDatabaseWorker
//!
//! A method that writes updates the state in memory and sends a task to the worker without
//! awaiting anything in between, so a dropped future either changed nothing or its task is written
//! completely. A block stays in memory until its write finishes.
//!
//! The worker returns once all database handles are dropped and everything sent to it is written,
//! or once a write failed. After that, methods that write return `Unavailable` errors.
//!
//! ## Design constraints
//!
//! Disk usage is fixed by the size of the storage backend, so the space the database needs has an
//! upper bound that follows from protocol parameters, and storage is reused one page group at a
//! time.
//!
//! RAM usage has an upper bound too, which matters as much as disk usage, since a node participates
//! in several shards, each with its own database instance on the same storage. Only blocks that
//! consensus, the archiver and other nodes still need are kept in memory, the most recent of them
//! with their details (see the retention horizon in [`ClientDatabaseOptions`]). A new fork is only
//! supposed to start being imported if it is going to become the new best block, which limits how
//! many forks are in memory.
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
//! the best block before shutdown. Headers after the last page are written again with later
//! storage items, [`ClientDatabase::open()`] replays them once. Only the highest local segment
//! indices of shards that changed are written, [`ClientDatabase::open()`] merges them. A known
//! block is never written again, so a block that continues the log a second time is an error.
//!
//! A freed page group is reused only once writes to it finished. A temporary page group header may
//! still reach the disk while writes in front of it are lost. The temporary log then starts at the
//! base block recorded in an older temporary page group header, which may need page groups that are
//! free already. So freed page groups must not be reused soon after being freed, and the ones freed
//! longest ago are reused first, also after reopening. Still, they stay intact long enough only
//! with plenty of free page groups, which the size of the storage backend has to account for.
//!
//! Storage backend read and write errors are fatal by design: if the storage backend fails, the
//! node is broken and can't make progress anyway, so it is expected to stop. Nothing tries to
//! recover from such errors (for example, the worker returns after a write failed), and there is no
//! need to add recovery logic.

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
mod storage_item;
#[cfg(test)]
mod test_utils;
#[cfg(test)]
mod tests;
pub mod worker;

use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::{PageGroupKind, PagedHeader};
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::log_stream::StorageItemHandlerArg;
use crate::storage_backend_adapter::{StorageBackendAdapter, WriteLocation};
use crate::worker::{BlockToWrite, ClientDatabaseWorker, NewBase, Task};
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
use ab_io_type::unaligned::Unaligned;
use async_lock::RwLock as AsyncRwLock;
use rand::rngs::SysError;
use replace_with::replace_with_or_abort;
use smallvec::{SmallVec, smallvec};
use std::any::Any;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::num::{NonZeroU8, NonZeroU32, NonZeroU64, NonZeroUsize};
use std::pin::{Pin, pin};
use std::task::Poll;
use std::{future, io, mem};
use tokio::sync::{mpsc, oneshot};
use tracing::error;
use triomphe::Arc;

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
///      5  n - 5   rejected   yes       no          confirmed <- block_confirmation_depth,
///                                                  once written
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
/// `soft_confirmation_depth` are written to disk. A block whose write hasn't finished yet is
/// confirmed once the worker marks it as persisted. Block details of confirmed blocks are only left
/// on disk, [`ChainInfo::header_with_details()`] doesn't return them.
///
/// Blocks below the retention horizon are dropped from memory and can't be read anymore. The
/// retention horizon keeps the blocks that consensus looks up and the blocks the archiver needs to
/// recreate the `retained_segments` segments up to the one it resumes from, also when a crash
/// leaves the best block of the reopened database lower. Dropping stops at a block that is not
/// written yet or is still referenced (see [`ChainInfo`]).
#[derive(Debug, Copy, Clone)]
#[expect(unevaluated_default_field_value, reason = "Intentional")]
pub struct ClientDatabaseOptions<GBB, StorageBackend> {
    /// Write buffer size.
    ///
    /// Each write occupies an entry of the write buffer until it finishes, so this bounds the
    /// number of writes in flight. Larger buffer allows buffering more async writes for improved
    /// responsiveness but requires more RAM. Zero buffer size means all writes must be completed
    /// before returning from the operation that triggered it. Non-zero buffer means writes can
    /// happen in the background.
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
    /// Shard confirmation depth, the value of `ConsensusConstants::shard_confirmation_depth`.
    ///
    /// The beacon chain looks up segment roots of other shards in its blocks that deep, so blocks
    /// within that depth are kept.
    pub shard_confirmation_depth: BlockNumber,
    /// Solution range retarget interval, the value of `ConsensusConstants::retarget_interval`.
    ///
    /// Consensus looks up headers that far back, so blocks within that depth are kept.
    pub retarget_interval: BlockNumber,
    /// Entropy injection interval, the value of
    /// `PotConsensusConstants::entropy_injection_interval`.
    ///
    /// Together with `entropy_injection_lookback_depth`, it determines how far back consensus looks
    /// up headers for entropy, so blocks within that depth are kept.
    pub entropy_injection_interval: BlockNumber,
    /// Entropy injection lookback depth, the value of
    /// `PotConsensusConstants::entropy_injection_lookback_depth`.
    ///
    /// See `entropy_injection_interval`.
    pub entropy_injection_lookback_depth: NonZeroU8,
    /// Shard rotation interval, the value of `ConsensusConstants::shard_rotation_interval`.
    ///
    /// Together with `shard_rotation_delay`, it determines how far back consensus looks up headers
    /// for shard assignment, so blocks within that depth are kept.
    pub shard_rotation_interval: BlockNumber,
    /// Shard rotation delay, the value of `ConsensusConstants::shard_rotation_delay`.
    ///
    /// See `shard_rotation_interval`.
    pub shard_rotation_delay: BlockNumber,
    /// Number of segments up to the one the archiver resumes from whose blocks are kept
    pub retained_segments: NonZeroU64,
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
    /// Block is already known, a known block is never written again
    #[error("Block {block_root} is already known")]
    BlockAlreadyKnown {
        /// Root of the block in the storage item
        block_root: BlockRoot,
    },
    /// Block number must be one higher than the number of its parent
    #[error("Block {block_number} must be one higher than its parent {parent_number}")]
    BlockNumberDoesNotFollowParent {
        /// Number of the block in the storage item
        block_number: BlockNumber,
        /// Number of the parent block
        parent_number: BlockNumber,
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

/// How far [`BlockTree::adjust_ancestor_block_forks()`] walks towards older blocks
#[derive(Debug, Copy, Clone)]
enum AncestorBlockForksWalk {
    /// Stop at the first ancestor that is already at fork offset `0`, relies on the invariant
    /// documented on [`BlockTree::blocks`]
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
    Persisted { write_location: WriteLocation },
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
/// A block starts [`Self::InMemory`]. Once it is soft-confirmed (see
/// [`ClientDatabaseOptions::soft_confirmation_depth`]), it is sent to the worker and is
/// [`Self::Writing`] until its write finishes, then it is [`Self::Persisted`]. Later, at block
/// offset `block_confirmation_depth` (see the block lifecycle in [`ClientDatabaseOptions`]), it is
/// [`Self::PersistedConfirmed`] and its [`BlockDetails`] are dropped from memory, they are only
/// left on disk. Below the retention horizon (see [`ClientDatabaseOptions`]), it is dropped from
/// memory entirely.
#[derive(Debug)]
enum ClientDatabaseBlock<Block>
where
    Block: GenericOwnedBlock,
{
    /// Block is stored in memory and wasn't sent to the worker
    InMemory {
        block: Block,
        block_details: BlockDetails,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
    },
    /// Block is stored in memory and was sent to the worker, its write didn't finish yet
    Writing {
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
            Self::InMemory { block, .. } | Self::Writing { block, .. } => block.header(),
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
            Self::InMemory { block, .. } | Self::Writing { block, .. } => {
                FullBlock::InMemory(block)
            }
            Self::Persisted { write_location, .. }
            | Self::PersistedConfirmed { write_location, .. } => FullBlock::Persisted {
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
            Self::InMemory { block_details, .. }
            | Self::Writing { block_details, .. }
            | Self::Persisted { block_details, .. } => Some(block_details),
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
            | Self::Writing {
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

/// Tree of blocks in memory, from the oldest block to the best block and the tips of other forks
#[derive(Debug)]
struct BlockTree<Block>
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
    /// The last block that [`Self::drop_blocks_below()`] stopped at because it was still
    /// referenced, only used to log the error once per block
    referenced_block_below_horizon: Option<BlockRoot>,
}

impl<Block> Default for BlockTree<Block>
where
    Block: GenericOwnedBlock,
{
    fn default() -> Self {
        Self {
            fork_tips: VecDeque::new(),
            block_roots: HashMap::default(),
            blocks: VecDeque::new(),
            referenced_block_below_horizon: None,
        }
    }
}

impl<Block> BlockTree<Block>
where
    Block: GenericOwnedBlock,
{
    /// Fork tip of the best block
    #[inline(always)]
    fn best_tip(&self) -> &ForkTip {
        self.fork_tips
            .front()
            .expect("The best block is always present; qed")
    }

    /// The best block
    #[inline(always)]
    fn best_block(&self) -> &ClientDatabaseBlock<Block> {
        self.blocks
            .front()
            .expect("The best block is always present; qed")
            .first()
            .expect("The best block is always present; qed")
    }

    /// Block with `block_root`
    fn block(&self, block_root: &BlockRoot) -> Option<&ClientDatabaseBlock<Block>> {
        let block_number = *self.block_roots.get(block_root)?;
        let block_offset = self
            .best_tip()
            .number
            .checked_sub(block_number)
            .expect("Known block roots always have valid block offset; qed");

        let block = usize::try_from(u64::from(block_offset))
            .ok()
            .and_then(|block_offset| self.blocks.get(block_offset))
            .expect("Valid block offsets always have block entries; qed")
            .iter()
            .find(|block_candidate| *block_candidate.header().root() == *block_root)
            .expect("Known block root always has block candidate associated with it; qed");

        Some(block)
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
        let ancestor_block_candidates = self.blocks.get(ancestor_block_offset)?;

        let descendant_block_number = *self.block_roots.get(descendant_block_root)?;
        if ancestor_block_number > descendant_block_number {
            return None;
        }
        let descendant_block_offset =
            u64::from(best_number.checked_sub(descendant_block_number)?) as usize;

        // Range of blocks where the first item is expected to contain a descendant
        let mut blocks_range_iter = self.blocks.iter().enumerate().skip(descendant_block_offset);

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

    /// Whether the block with `block_root` is in memory
    #[inline(always)]
    fn contains(&self, block_root: &BlockRoot) -> bool {
        self.block_roots.contains_key(block_root)
    }

    /// The oldest block on the best chain
    #[inline(always)]
    fn oldest_block(&self) -> Option<&ClientDatabaseBlock<Block>> {
        self.blocks.back()?.first()
    }

    /// Replace all blocks with `block`, which becomes the best block and the only fork tip
    fn insert_first_block(&mut self, block: Block, block_details: BlockDetails) {
        // If the database is empty, initialize everything with the genesis block
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();

        self.fork_tips.clear();
        self.fork_tips.push_front(ForkTip {
            number: block_number,
            root: block_root,
        });
        self.block_roots.clear();
        self.block_roots.insert(block_root, block_number);
        self.blocks.clear();
        self.referenced_block_below_horizon = None;
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
            .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
        self.blocks
            .push_front(smallvec![ClientDatabaseBlock::InMemory {
                block,
                block_details,
                beacon_chain_block_details,
            }]);
    }

    /// Insert `block` as the new best block, then prune and confirm blocks (see the block lifecycle
    /// in [`ClientDatabaseOptions`]) and prune outdated fork tips
    fn insert_new_best_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), PersistBlockError> {
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();
        let parent_root = header.prefix.parent_root;

        // Adjust the relative order of forks to ensure the first index always corresponds to
        // ancestors of the new best block
        if !self.adjust_ancestor_block_forks(parent_root, AncestorBlockForksWalk::UntilCanonical) {
            return Err(PersistBlockError::MissingParent);
        }

        // Store new block in the state
        {
            for (index, fork_tip) in self.fork_tips.iter_mut().enumerate() {
                // Block's parent is no longer a fork tip, remove it
                if fork_tip.root == parent_root {
                    self.fork_tips.remove(index);
                    break;
                }
            }

            self.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
            self.block_roots.insert(block_root, block_number);
            let beacon_chain_block_details =
                <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
                    .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
            self.blocks
                .push_front(smallvec![ClientDatabaseBlock::InMemory {
                    block,
                    block_details,
                    beacon_chain_block_details,
                }]);
        }

        // The new best block shifted all block offsets by one, other blocks that reached the fork
        // pruning block offset could only become a part of the best chain with a reorg of
        // `block_confirmation_depth` blocks now (see the block lifecycle in
        // `ClientDatabaseOptions`)
        self.prune_non_canonical_blocks(options.fork_pruning_block_offset());
        self.confirm_canonical_block(block_number, options);
        self.prune_outdated_fork_tips(block_number, options);

        Ok(())
    }

    /// Insert `block`, which is not the new best block, as a fork block
    fn insert_fork_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), PersistBlockError> {
        let best_number = self.best_tip().number;
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();

        let block_offset = u64::from(
            best_number
                .checked_sub(block_number)
                .ok_or(PersistBlockError::MissingParent)?,
        ) as usize;

        // A fork block at the fork pruning block offset or deeper could only become a part of the
        // best chain with a reorg of at least `block_confirmation_depth` blocks (see the block
        // lifecycle in `ClientDatabaseOptions`)
        if block_offset >= options.fork_pruning_block_offset() {
            return Err(PersistBlockError::OutsideAcceptableRange);
        }

        // The parent may have been pruned after block import checked it and before this write
        // lock was taken
        if !self.block_roots.contains_key(&header.prefix.parent_root) {
            return Err(PersistBlockError::MissingParent);
        }

        let block_forks = self.blocks.get_mut(block_offset).ok_or_else(|| {
            error!(
                %block_number,
                %block_offset,
                "Block offset of the fork block is missing even though its parent is known, this \
                is an implementation bug"
            );

            PersistBlockError::OutsideAcceptableRange
        })?;

        for (index, fork_tip) in self.fork_tips.iter_mut().enumerate() {
            // Block's parent is no longer a fork tip, remove it
            if fork_tip.root == header.prefix.parent_root {
                self.fork_tips.remove(index);
                break;
            }
        }

        // Insert at position 1, which means the most recent tip, which doesn't correspond to
        // the best block
        self.fork_tips.insert(
            1,
            ForkTip {
                number: block_number,
                root: block_root,
            },
        );
        self.block_roots.insert(block_root, block_number);
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
            .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
        block_forks.push(ClientDatabaseBlock::InMemory {
            block,
            block_details,
            beacon_chain_block_details,
        });

        // Forks at or below soft confirmation depth are not persisted here, such forks are only
        // imported as part of a chain that is about to become the best chain and are persisted by
        // `State::insert_new_best_block()` once it does

        self.prune_outdated_fork_tips(best_number, options);

        Ok(())
    }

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

            // Blocks that are already persisted or being written
            #[expect(
                clippy::rest_pattern_accessible_field,
                reason = "Do not care about fields"
            )]
            match block {
                ClientDatabaseBlock::InMemory { .. } => {
                    // Prune
                }
                ClientDatabaseBlock::Writing { .. }
                | ClientDatabaseBlock::Persisted { .. }
                | ClientDatabaseBlock::PersistedConfirmed { .. } => {
                    // On disk or about to be, keep it in memory for later, but prune the tip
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
                ClientDatabaseBlock::InMemory { .. } | ClientDatabaseBlock::Writing { .. } => {
                    // Not persisted yet, the worker confirms it once its write finishes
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

    /// Confirmed block number, `None` without blocks or if no block is confirmed yet
    fn confirmed_number(&self, block_confirmation_depth: BlockNumber) -> Option<BlockNumber> {
        self.blocks
            .front()?
            .first()?
            .header()
            .header()
            .prefix
            .number
            .checked_sub(block_confirmation_depth)
    }

    /// Drop blocks with block numbers below `retention_horizon`, oldest first.
    ///
    /// Stops at a block that is not written yet or is still referenced, reporting the latter as an
    /// error.
    ///
    /// `retention_horizon` must not be above the best block number, so the best block is kept.
    fn drop_blocks_below(&mut self, retention_horizon: BlockNumber) {
        while let Some(block_forks) = self.blocks.back() {
            let Some(oldest_block) = block_forks.first() else {
                break;
            };
            if oldest_block.header().header().prefix.number >= retention_horizon {
                break;
            }

            for block in block_forks {
                #[expect(
                    clippy::rest_pattern_accessible_field,
                    reason = "Do not need other fields"
                )]
                if matches!(
                    block,
                    ClientDatabaseBlock::InMemory { .. } | ClientDatabaseBlock::Writing { .. }
                ) {
                    return;
                }

                let header = block.header();
                // More than one instance means something somewhere is using this block
                if header.ref_count() > 1 {
                    let block_root = *header.root();
                    if self.referenced_block_below_horizon != Some(block_root) {
                        error!(
                            block_number = %header.header().prefix.number,
                            %block_root,
                            %retention_horizon,
                            "Block below the retention horizon is still referenced, this is an \
                            implementation bug"
                        );
                        self.referenced_block_below_horizon = Some(block_root);
                    }
                    return;
                }
            }

            for block in self
                .blocks
                .pop_back()
                .expect("Checked to be present above; qed")
            {
                self.block_roots.remove(&*block.header().root());
            }
        }
    }

    /// Add a block replayed from `write_location`, keeping only the starting block and its
    /// descendants (see [`ClientDatabase::open()`])
    fn add_replayed_block(
        &mut self,
        header: Block::Header,
        block_details: BlockDetails,
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
        write_location: WriteLocation,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), ClientDatabaseError> {
        let page_offset = write_location.page_offset;
        let block_root = *header.root();
        let block_number = header.header().prefix.number;
        let parent_root = header.header().prefix.parent_root;

        // Replaying a block again would add it as its own fork, pruning of which would also remove
        // the original block with its descendants
        if self.block_roots.contains_key(&block_root) {
            return Err(ClientDatabaseError::InvalidStorageItem {
                storage_item: "block",
                page_offset,
                error: InvalidStorageItemError::BlockAlreadyKnown { block_root },
            });
        }

        let mut maybe_best_number = self
            .blocks
            .front()
            .and_then(|block_forks| block_forks.first())
            .map(|best_block| {
                // Type inference is not working here for some reason
                let header: &Block::Header = best_block.header();

                header.header().prefix.number
            });

        // A block other than block 1 replaces block 0, like in `ClientDatabase::persist_block()`
        // when syncing on top of a fresh database
        if maybe_best_number == Some(BlockNumber::ZERO) && block_number != BlockNumber::ONE {
            self.blocks.clear();
            self.block_roots.clear();
            maybe_best_number = None;
        }

        let block_offset = if let Some(best_number) = maybe_best_number {
            // Only descendants of the starting block are kept
            let Some(&parent_number) = self.block_roots.get(&parent_root) else {
                return Ok(());
            };
            if block_number != parent_number + BlockNumber::ONE {
                return Err(ClientDatabaseError::InvalidStorageItem {
                    storage_item: "block",
                    page_offset,
                    error: InvalidStorageItemError::BlockNumberDoesNotFollowParent {
                        block_number,
                        parent_number,
                    },
                });
            }

            if let Some(block_offset) = best_number.checked_sub(block_number) {
                usize::try_from(u64::from(block_offset))
                    .expect("Smaller than the block offset of the parent in memory; qed")
            } else {
                self.blocks.push_front(SmallVec::new());
                // Will insert a new block at the front
                0
            }
        } else {
            // The starting block
            self.blocks.push_front(SmallVec::new());
            // Will insert a new block at the front
            0
        };

        let block_forks = self
            .blocks
            .get_mut(block_offset)
            .expect("Parent is one block offset deeper or it was just added; qed");
        self.block_roots.insert(block_root, block_number);

        // Push a new block to the end of the list, we'll fix it up later
        block_forks.push(ClientDatabaseBlock::Persisted {
            header,
            block_details,
            beacon_chain_block_details,
            write_location,
        });

        // If a new block was inserted, prune forks and confirm a new canonical block to prune extra
        // in-memory information, like `Self::insert_new_best_block()` does (see the block
        // lifecycle in `ClientDatabaseOptions`)
        if block_offset == 0 && block_forks.len() == 1 {
            // Deeper block offsets only have a single block, so ancestor walks stop there
            let fork_pruning_block_offset = options.fork_pruning_block_offset();

            // Block forks are in the order they were kept in rather than in canonical order
            // here. Any block at a new highest block number descends from the only block that was
            // left at the fork pruning block offset when it was written, so the forks are adjusted
            // towards the block just read first.
            if self
                .blocks
                .get(fork_pruning_block_offset)
                .is_some_and(|block_forks| block_forks.len() > 1)
            {
                if !self.adjust_ancestor_block_forks(
                    block_root,
                    AncestorBlockForksWalk::UpToBlockOffset {
                        max_block_offset: fork_pruning_block_offset,
                    },
                ) {
                    return Err(ClientDatabaseError::FailedToAdjustAncestorBlockForks {
                        block_number,
                    });
                }

                self.prune_non_canonical_blocks(fork_pruning_block_offset);
            }

            self.confirm_canonical_block(block_number, options);
        }

        Ok(())
    }

    /// Finish replay (see [`ClientDatabase::open()`]): adjust forks towards the best block, the
    /// last block kept at the highest block number, and make it the only fork tip, or start with
    /// `genesis_block` if no block was kept
    fn finish_replay(
        &mut self,
        genesis_block: Block,
        genesis_system_contract_states: Arc<[ContractSlotState]>,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), ClientDatabaseError> {
        // NOTE: Confirmation is not stored, a deep reorg right after opening may revert blocks that
        // were confirmed before shutdown, consumers like the archiver then fail loudly, as intended
        if let Some(best_block) = self.blocks.front().and_then(|block_forks| {
            // The best block is the last block kept at the highest block number, block forks are
            // in the order they were kept in
            block_forks.last()
        }) {
            // Type inference is not working here for some reason
            let header: &Block::Header = best_block.header();
            let header = header.header();
            let block_number = header.prefix.number;
            let block_root = *header.root();

            // Block forks are in the order they were kept in, so all block offsets that may have
            // forks are adjusted
            if !self.adjust_ancestor_block_forks(
                block_root,
                AncestorBlockForksWalk::UpToBlockOffset {
                    max_block_offset: options.fork_pruning_block_offset(),
                },
            ) {
                return Err(ClientDatabaseError::FailedToAdjustAncestorBlockForks { block_number });
            }

            // Store the best block as the first and only fork tip
            self.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
        } else {
            // If the database is empty, initialize everything with the genesis block
            let header = genesis_block.header().header();
            let block_number = header.prefix.number;
            let block_root = *header.root();

            self.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
            self.block_roots.insert(block_root, block_number);
            let beacon_chain_block_details =
                <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&genesis_block)
                    .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
            self.blocks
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

        Ok(())
    }

    /// Move blocks in memory from block offset `soft_confirmation_depth` on to
    /// [`ClientDatabaseBlock::Writing`], up to the first block offset without such blocks, and
    /// return them in the order they are written
    fn start_writing_blocks(&mut self, soft_confirmation_depth: BlockNumber) -> Vec<BlockToWrite> {
        let mut blocks_to_write = Vec::new();
        for block_offset in u64::from(soft_confirmation_depth) as usize.. {
            let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
                break;
            };

            let len_before = blocks_to_write.len();
            for fork_block in fork_blocks.iter_mut() {
                replace_with_or_abort(fork_block, |fork_block| {
                    let ClientDatabaseBlock::InMemory {
                        block,
                        block_details,
                        beacon_chain_block_details,
                    } = fork_block
                    else {
                        return fork_block;
                    };

                    blocks_to_write.push(BlockToWrite::new(&block, &block_details));
                    ClientDatabaseBlock::Writing {
                        block,
                        block_details,
                        beacon_chain_block_details,
                    }
                });
            }

            if blocks_to_write.len() == len_before {
                break;
            }
        }

        // Blocks are written from older to newer: the deepest block offset first and within each
        // block offset the canonical block at fork offset `0` last. The scan above stops at the
        // first block offset without blocks to write, so a block is never written before its
        // parent. `ClientDatabase::open()` relies on this order.
        blocks_to_write.reverse();

        blocks_to_write
    }

    /// Mark the block with `block_root` at `block_number` as persisted at `write_location` once its
    /// write finished. At block offset `block_confirmation_depth` and deeper it is confirmed right
    /// away, since [`Self::confirm_canonical_block()`] skipped it while it was in memory.
    ///
    /// Does nothing if the block was pruned in the meantime.
    fn persist_written_block(
        &mut self,
        block_root: &BlockRoot,
        block_number: BlockNumber,
        write_location: WriteLocation,
        block_confirmation_depth: BlockNumber,
    ) {
        let Some(block_offset) = self.best_tip().number.checked_sub(block_number) else {
            return;
        };
        let is_confirmed = block_offset >= block_confirmation_depth;
        let Some(block) = usize::try_from(u64::from(block_offset))
            .ok()
            .and_then(|block_offset| self.blocks.get_mut(block_offset))
            .and_then(|fork_blocks| {
                fork_blocks
                    .iter_mut()
                    .find(|fork_block| *fork_block.header().root() == *block_root)
            })
        else {
            return;
        };

        replace_with_or_abort(block, |block| {
            let ClientDatabaseBlock::Writing {
                block,
                block_details,
                beacon_chain_block_details,
            } = block
            else {
                return block;
            };
            let (header, _body) = block.split();

            if is_confirmed {
                ClientDatabaseBlock::PersistedConfirmed {
                    header,
                    beacon_chain_block_details,
                    write_location,
                }
            } else {
                ClientDatabaseBlock::Persisted {
                    header,
                    block_details,
                    beacon_chain_block_details,
                    write_location,
                }
            }
        });
    }

    /// Blocks by block offset and fork offset
    #[cfg(test)]
    fn blocks(&self) -> &VecDeque<SmallVec<[ClientDatabaseBlock<Block>; 2]>> {
        &self.blocks
    }

    /// Fork tips, the best block first
    #[cfg(test)]
    fn fork_tips(&self) -> &VecDeque<ForkTip> {
        &self.fork_tips
    }

    /// Block with `block_root`, for tests that change it directly
    #[cfg(test)]
    fn block_mut(&mut self, block_root: &BlockRoot) -> Option<&mut ClientDatabaseBlock<Block>> {
        self.blocks
            .iter_mut()
            .flatten()
            .find(|block| *block.header().root() == *block_root)
    }
}

#[derive(Debug, Default)]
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

    /// Segment headers after the last full page
    #[inline(always)]
    fn segment_headers_after_last_page(&self) -> &[SegmentHeader] {
        self.segment_headers_cache
            .as_chunks::<{ StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE }>()
            .1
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
    /// cache in between.
    ///
    /// Returns segment headers from the first one that wasn't in a full page yet, including the
    /// added ones.
    fn add_segment_headers(&mut self, segment_headers: &[SegmentHeader]) -> &[SegmentHeader] {
        let num_old_segment_headers = self.segment_headers_cache.len();
        self.segment_headers_cache
            .extend_from_slice(segment_headers);
        let num_segment_headers_per_page = StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE;
        self.segment_headers_cache
            .get(
                num_old_segment_headers / num_segment_headers_per_page
                    * num_segment_headers_per_page..,
            )
            .expect("Starts at most at the number of old segment headers; qed")
    }

    /// The last archived block of the segment `retained_segments` segments before the one the
    /// archiver resumes from, which is the newest segment whose last archived block is at most
    /// `max_resume_block_number`. Blocks from the returned one on are enough to recreate the
    /// `retained_segments` segments up to that one.
    ///
    /// Returns block number `0` if there is no such segment, so that everything is kept.
    fn retained_segments_start(
        &self,
        max_resume_block_number: BlockNumber,
        retained_segments: NonZeroU64,
    ) -> BlockNumber {
        // Usually the last segment header or the one before it
        let Some(resume_segment_position) =
            self.segment_headers_cache
                .iter()
                .rposition(|segment_header| {
                    segment_header.last_archived_block.number() <= max_resume_block_number
                })
        else {
            return BlockNumber::ZERO;
        };

        usize::try_from(retained_segments.get())
            .ok()
            .and_then(|num_segments_before| {
                resume_segment_position.checked_sub(num_segments_before)
            })
            .and_then(|position| self.segment_headers_cache.get(position))
            .map_or(BlockNumber::ZERO, |segment_header| {
                segment_header.last_archived_block.number()
            })
    }

    /// All segment headers
    #[cfg(test)]
    fn segment_headers(&self) -> &[SegmentHeader] {
        &self.segment_headers_cache
    }
}

#[derive(Debug, Default)]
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

    /// Super segment headers after the last full page
    #[inline(always)]
    fn super_segment_headers_after_last_page(&self) -> &[SuperSegmentHeader] {
        self.super_segment_headers_cache
            .as_chunks::<{ StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE }>()
            .1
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
    /// changes to the cache in between.
    ///
    /// Returns super segment headers from the first one that wasn't in a full page yet, including
    /// the added ones.
    fn add_super_segment_headers(
        &mut self,
        super_segment_headers: &[SuperSegmentHeader],
    ) -> &[SuperSegmentHeader] {
        let num_old_super_segment_headers = self.super_segment_headers_cache.len();
        self.super_segment_headers_cache
            .extend_from_slice(super_segment_headers);
        let num_super_segment_headers_per_page =
            StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE;
        self.super_segment_headers_cache
            .get(
                num_old_super_segment_headers / num_super_segment_headers_per_page
                    * num_super_segment_headers_per_page..,
            )
            .expect("Starts at most at the number of old super segment headers; qed")
    }

    /// All super segment headers
    #[cfg(test)]
    fn super_segment_headers(&self) -> &[SuperSegmentHeader] {
        &self.super_segment_headers_cache
    }
}

/// Pages of headers of one kind in permanent page groups that [`ClientDatabase::open()`] replayed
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
}

/// The highest local segment index of a shard
#[derive(Debug, Copy, Clone)]
struct MaxLocalSegmentIndex {
    local_segment_index: LocalSegmentIndex,
    /// Confirmed block number at the latest write of the entry, `None` if no block was confirmed
    /// yet, see [`State::new_base()`]
    maybe_confirmed_number: Option<BlockNumber>,
}

// TODO: These are consensus state that belongs to beacon chain state, which a snap-syncing node
//  will download and verify against the state root of a block. Beacon chain state doesn't exist
//  yet, so for now such a node has no verifiable way to get them.
/// The highest local segment index of each shard included in super segments.
///
/// The number of shards is bounded and entries only ever increase.
#[derive(Debug, Default)]
struct ShardMaxLocalSegmentIndices {
    max_local_segment_indices: BTreeMap<ShardIndex, MaxLocalSegmentIndex>,
}

impl ShardMaxLocalSegmentIndices {
    /// The highest local segment index of the shard with `shard_index`
    #[inline(always)]
    fn max_local_segment_index(&self, shard_index: ShardIndex) -> Option<LocalSegmentIndex> {
        self.max_local_segment_indices
            .get(&shard_index)
            .map(|max_local_segment_index| max_local_segment_index.local_segment_index)
    }

    /// Merge `entries` written at confirmed block number `maybe_confirmed_number`, keeping the
    /// highest local segment index of each shard
    fn add_entries<Entries>(
        &mut self,
        entries: Entries,
        maybe_confirmed_number: Option<BlockNumber>,
    ) where
        Entries: IntoIterator<Item = (ShardIndex, LocalSegmentIndex)>,
    {
        for (shard_index, local_segment_index) in entries {
            let max_local_segment_index = self
                .max_local_segment_indices
                .entry(shard_index)
                .or_insert(MaxLocalSegmentIndex {
                    local_segment_index,
                    maybe_confirmed_number,
                });
            max_local_segment_index.local_segment_index = max_local_segment_index
                .local_segment_index
                .max(local_segment_index);
            max_local_segment_index.maybe_confirmed_number = maybe_confirmed_number;
        }
    }

    /// Record the highest local segment indices of shards in segment roots of `super_segments`,
    /// written at confirmed block number `maybe_confirmed_number`.
    ///
    /// Returns the entries that changed, `None` if none changed.
    fn add_super_segments<'a, SuperSegments>(
        &mut self,
        super_segments: SuperSegments,
        maybe_confirmed_number: Option<BlockNumber>,
    ) -> Option<Vec<ShardMaxLocalSegmentIndex>>
    where
        SuperSegments: IntoIterator<Item = &'a SuperSegment>,
    {
        let mut changed_entries = BTreeMap::<ShardIndex, LocalSegmentIndex>::new();
        for super_segment in super_segments {
            for segment_root in super_segment.segment_roots.iter() {
                let ShardSegmentRootWithPosition {
                    shard_index,
                    segment_position: _,
                    local_segment_index,
                    segment_root: _,
                } = *segment_root;

                if self
                    .max_local_segment_index(shard_index)
                    .is_none_or(|max_local_segment_index| {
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

        let maybe_shard_max_local_segment_indices = (!changed_entries.is_empty()).then(|| {
            changed_entries
                .iter()
                .map(
                    |(&shard_index, &local_segment_index)| ShardMaxLocalSegmentIndex {
                        shard_index,
                        local_segment_index: Unaligned::from(local_segment_index),
                    },
                )
                .collect()
        });

        self.add_entries(changed_entries, maybe_confirmed_number);

        maybe_shard_max_local_segment_indices
    }

    /// Record that entries last written at a confirmed block number below `base_number` are
    /// written again at confirmed block number `maybe_confirmed_number`, and return them
    fn record_entries_written_again(
        &mut self,
        base_number: BlockNumber,
        maybe_confirmed_number: Option<BlockNumber>,
    ) -> Vec<ShardMaxLocalSegmentIndex> {
        let mut entries = Vec::new();
        for (&shard_index, max_local_segment_index) in &mut self.max_local_segment_indices {
            if max_local_segment_index.maybe_confirmed_number < Some(base_number) {
                max_local_segment_index.maybe_confirmed_number = maybe_confirmed_number;
                entries.push(ShardMaxLocalSegmentIndex {
                    shard_index,
                    local_segment_index: Unaligned::from(
                        max_local_segment_index.local_segment_index,
                    ),
                });
            }
        }

        entries
    }

    /// The highest local segment indices of all shards
    #[cfg(test)]
    fn max_local_segment_indices(&self) -> &BTreeMap<ShardIndex, MaxLocalSegmentIndex> {
        &self.max_local_segment_indices
    }
}

/// Storage items to write for new super segments
#[derive(Debug)]
struct SuperSegmentsToWrite {
    /// The highest local segment indices of shards that changed, `None` if none changed
    shard_max_local_segment_indices: Option<Vec<ShardMaxLocalSegmentIndex>>,
    /// Super segment headers from the first one that isn't in a full page yet, including new ones
    super_segment_headers: Vec<SuperSegmentHeader>,
}

// TODO: Hide implementation details
#[derive(Debug)]
struct State<Block>
where
    Block: GenericOwnedBlock,
{
    block_tree: BlockTree<Block>,
    segment_headers_cache: SegmentHeadersCache,
    super_segment_headers_cache: SuperSegmentHeadersCache,
    shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
    /// The number of pages in a page group
    page_group_size: u32,
    /// Page group of the base block last sent to the worker. After opening, the page group of the
    /// base block recorded in the accepted temporary page group header, `None` if it records none.
    maybe_base_page_group_index: Option<u32>,
}

impl<Block> State<Block>
where
    Block: GenericOwnedBlock,
{
    /// Replace all blocks with `block`, see [`BlockTree::insert_first_block()`]
    fn insert_first_block(&mut self, block: Block, block_details: BlockDetails) {
        self.block_tree.insert_first_block(block, block_details);
    }

    /// Insert `block` as the new best block, see [`BlockTree::insert_new_best_block()`].
    ///
    /// Drops blocks below the retention horizon. Returns the base block if it moved to another page
    /// group (see [`Self::new_base()`]) and blocks to write (see the block lifecycle in
    /// [`ClientDatabaseOptions`]).
    fn insert_new_best_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(Option<NewBase>, Vec<BlockToWrite>), PersistBlockError> {
        let block_number = block.header().header().prefix.number;
        self.block_tree
            .insert_new_best_block(block, block_details, options)?;

        // The retention horizon also holds when a crash leaves the best block of the reopened
        // database up to `reopen_slack` lower, and the archiver resumes from a confirmed block
        let reopen_slack = options.reopen_slack();
        let blocks_horizon = block_number
            .saturating_sub(options.lookback_depth(Block::Block::SHARD_KIND))
            .saturating_sub(reopen_slack);
        let segments_horizon = self.segment_headers_cache.retained_segments_start(
            block_number
                .saturating_sub(reopen_slack)
                .saturating_sub(options.block_confirmation_depth),
            options.retained_segments,
        );
        self.block_tree
            .drop_blocks_below(blocks_horizon.min(segments_horizon));
        let maybe_new_base = self.new_base(options.block_confirmation_depth);

        let blocks_to_write = self
            .block_tree
            .start_writing_blocks(options.soft_confirmation_depth);

        Ok((maybe_new_base, blocks_to_write))
    }

    /// Insert `block`, which is not the new best block, as a fork block, see
    /// [`BlockTree::insert_fork_block()`]
    fn insert_fork_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), PersistBlockError> {
        self.block_tree
            .insert_fork_block(block, block_details, options)
    }

    /// Record the oldest block as the base block sent to the worker and return it with the storage
    /// items to write again before it is set (see the crate documentation).
    ///
    /// Called with every new best block, returns `None` while the oldest block is not persisted or
    /// is in the page group of the last base block (see `maybe_base_page_group_index`).
    ///
    /// The highest local segment indices of shards written again record the current confirmed
    /// block number. A confirmed block was sent to the worker already, and no new block appears at
    /// its number. So an entry written at a confirmed block number at or above the base block's
    /// number was written after the base block. Only the other entries are written again.
    fn new_base(&mut self, block_confirmation_depth: BlockNumber) -> Option<NewBase> {
        let base_block = self.block_tree.oldest_block()?;
        let base_number = base_block.header().header().prefix.number;
        let FullBlock::Persisted {
            write_location: base_write_location,
        } = base_block.full_block()
        else {
            return None;
        };
        let base_page_group_index = base_write_location.page_offset / self.page_group_size;
        if self.maybe_base_page_group_index == Some(base_page_group_index) {
            return None;
        }
        self.maybe_base_page_group_index = Some(base_page_group_index);

        let maybe_confirmed_number = self.block_tree.confirmed_number(block_confirmation_depth);

        Some(NewBase {
            shard_max_local_segment_indices: self
                .shard_max_local_segment_indices
                .record_entries_written_again(base_number, maybe_confirmed_number),
            segment_headers: self
                .segment_headers_cache
                .segment_headers_after_last_page()
                .to_vec(),
            super_segment_headers: self
                .super_segment_headers_cache
                .super_segment_headers_after_last_page()
                .to_vec(),
            page_offset: base_write_location.page_offset,
        })
    }

    /// Mark the block with `block_root` at `block_number` as persisted at `write_location` once its
    /// write finished, see [`BlockTree::persist_written_block()`]
    fn persist_written_block(
        &mut self,
        block_root: &BlockRoot,
        block_number: BlockNumber,
        write_location: WriteLocation,
        block_confirmation_depth: BlockNumber,
    ) {
        self.block_tree.persist_written_block(
            block_root,
            block_number,
            write_location,
            block_confirmation_depth,
        );
    }

    /// Add segment headers among `segment_headers` that follow the last segment header, skipping
    /// the ones that are already present.
    ///
    /// Returns segment headers to write: from the first one that isn't in a full page yet,
    /// including the added ones, none if no segment headers were added.
    fn add_segment_headers(
        &mut self,
        segment_headers: Vec<SegmentHeader>,
    ) -> Result<Vec<SegmentHeader>, PersistSegmentHeadersError> {
        let segment_headers = self
            .segment_headers_cache
            .segment_headers_to_add(segment_headers)?;

        if segment_headers.is_empty() {
            return Ok(Vec::new());
        }

        Ok(self
            .segment_headers_cache
            .add_segment_headers(&segment_headers)
            .to_vec())
    }

    /// Add super segment headers of `super_segments` that follow the last super segment header,
    /// skipping the ones that are already present, and merge the highest local segment indices of
    /// shards in the added super segments at the current confirmed block number.
    ///
    /// Returns storage items to write, `None` if no super segment headers were added.
    fn add_super_segments(
        &mut self,
        super_segments: &[SuperSegment],
        block_confirmation_depth: BlockNumber,
    ) -> Result<Option<SuperSegmentsToWrite>, PersistSuperSegmentsError> {
        let super_segment_headers = self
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
            return Ok(None);
        };

        let maybe_confirmed_number = self.block_tree.confirmed_number(block_confirmation_depth);
        // Super segments that were already present are skipped
        let maybe_shard_max_local_segment_indices =
            self.shard_max_local_segment_indices.add_super_segments(
                super_segments.iter().filter(|super_segment| {
                    super_segment.header.index.as_inner() >= first_added_super_segment_index
                }),
                maybe_confirmed_number,
            );
        let super_segment_headers = self
            .super_segment_headers_cache
            .add_super_segment_headers(&super_segment_headers)
            .to_vec();

        Ok(Some(SuperSegmentsToWrite {
            shard_max_local_segment_indices: maybe_shard_max_local_segment_indices,
            super_segment_headers,
        }))
    }

    /// The block tree, for tests that change it directly
    #[cfg(test)]
    fn block_tree_mut(&mut self) -> &mut BlockTree<Block> {
        &mut self.block_tree
    }

    /// Forget the base block last sent to the worker, so [`Self::new_base()`] returns the oldest
    /// block once it is persisted
    #[cfg(test)]
    fn forget_base_block(&mut self) {
        self.maybe_base_page_group_index = None;
    }
}

#[derive(Debug)]
struct ClientDatabaseInnerOptions {
    write_buffer_size: usize,
    block_confirmation_depth: BlockNumber,
    shard_confirmation_depth: BlockNumber,
    retarget_interval: BlockNumber,
    entropy_injection_interval: BlockNumber,
    entropy_injection_lookback_depth: NonZeroU8,
    shard_rotation_interval: BlockNumber,
    shard_rotation_delay: BlockNumber,
    retained_segments: NonZeroU64,
    soft_confirmation_depth: BlockNumber,
    max_fork_tips: NonZeroUsize,
    max_fork_tip_distance: BlockNumber,
}

impl ClientDatabaseInnerOptions {
    /// Create options from `options`, checking that `block_confirmation_depth` is at least 2 and
    /// `soft_confirmation_depth` is smaller than `block_confirmation_depth`
    fn new<GBB, StorageBackend>(
        options: &ClientDatabaseOptions<GBB, StorageBackend>,
    ) -> Result<Self, ClientDatabaseError> {
        let ClientDatabaseOptions {
            write_buffer_size,
            block_confirmation_depth,
            shard_confirmation_depth,
            retarget_interval,
            entropy_injection_interval,
            entropy_injection_lookback_depth,
            shard_rotation_interval,
            shard_rotation_delay,
            retained_segments,
            soft_confirmation_depth,
            max_fork_tips,
            max_fork_tip_distance,
            genesis_block_builder: _,
            storage_backend: _,
        } = *options;

        if block_confirmation_depth < BlockNumber::from(2) {
            return Err(ClientDatabaseError::InvalidBlockConfirmationDepth);
        }

        if soft_confirmation_depth >= block_confirmation_depth {
            return Err(ClientDatabaseError::InvalidSoftConfirmationDepth);
        }

        Ok(Self {
            write_buffer_size,
            block_confirmation_depth,
            shard_confirmation_depth,
            retarget_interval,
            entropy_injection_interval,
            entropy_injection_lookback_depth,
            shard_rotation_interval,
            shard_rotation_delay,
            retained_segments,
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

    /// The deepest block offset from the best block at which consensus looks up blocks of a shard
    /// of `shard_kind`, at least `block_confirmation_depth`, where blocks are confirmed:
    ///
    /// ```text
    /// headers:
    ///     block_confirmation_depth - 2 + max(
    ///         retarget_interval,
    ///         entropy_injection_interval * entropy_injection_lookback_depth,
    ///         shard_rotation_delay + shard_rotation_interval - 1,
    ///     )
    /// shard segment roots included in beacon chain blocks:
    ///     2 * block_confirmation_depth + shard_confirmation_depth - 2
    /// ```
    ///
    /// Only the beacon chain looks up shard segment roots, since it derives super segments from
    /// them. `block_confirmation_depth - 2` is the deepest block offset where a fork block can be
    /// imported, and it looks blocks up from its parent.
    fn lookback_depth(&self, shard_kind: RealShardKind) -> BlockNumber {
        // Saturating math keeps everything when values are too large, like a retention horizon
        // that saturates at block number `0`
        let block_confirmation_depth = u64::from(self.block_confirmation_depth);
        let fork_parent_block_offset = block_confirmation_depth
            .checked_sub(2)
            .expect("Block confirmation depth is checked to be at least 2 in `Self::new()`; qed");
        let header_lookback_depth = fork_parent_block_offset.saturating_add(
            u64::from(self.retarget_interval)
                .max(
                    u64::from(self.entropy_injection_interval)
                        .saturating_mul(u64::from(self.entropy_injection_lookback_depth.get())),
                )
                .max(
                    u64::from(self.shard_rotation_delay)
                        .saturating_add(u64::from(self.shard_rotation_interval))
                        .saturating_sub(1),
                ),
        );
        let mut lookback_depth = header_lookback_depth.max(block_confirmation_depth);

        if shard_kind == RealShardKind::BeaconChain {
            let shard_segment_roots_lookback_depth = block_confirmation_depth
                .saturating_mul(2)
                .saturating_add(u64::from(self.shard_confirmation_depth))
                .saturating_sub(2);
            lookback_depth = lookback_depth.max(shard_segment_roots_lookback_depth);
        }

        BlockNumber::from(lookback_depth)
    }

    /// How much lower the best block of a database reopened after a crash can be.
    ///
    /// Blocks above block offset `soft_confirmation_depth` are not written yet, at most
    /// `max(write_buffer_size, 1)` writes are in flight, and every new best block writes at least
    /// one storage item.
    fn reopen_slack(&self) -> BlockNumber {
        let max_writes_in_flight = u64::try_from(self.write_buffer_size.max(1))
            .expect("`usize` is at most 64 bits on supported platforms; qed");

        self.soft_confirmation_depth
            .saturating_add(BlockNumber::from(max_writes_in_flight))
    }
}

#[derive(Debug)]
struct Inner<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    state: Arc<AsyncRwLock<State<Block>>>,
    /// Storage backend that persisted blocks are read from, the worker writes to its clone
    storage_backend: StorageBackend,
    /// Sender of tasks to the worker.
    ///
    /// Methods that write reserve a permit before they lock the state and send their task with it
    /// under the state lock, so tasks are in the channel in the order of state updates.
    task_sender: mpsc::Sender<Task>,
    options: ClientDatabaseInnerOptions,
}

impl<Block, StorageBackend> Inner<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    /// Wait until the worker scheduled all writes of a task, returns `false` if it returned before
    /// that.
    ///
    /// A task sent after the worker returned stays in the channel, so the channel is checked too.
    async fn task_scheduled(&self, mut scheduled_receiver: oneshot::Receiver<()>) -> bool {
        let mut closed = pin!(self.task_sender.closed());

        future::poll_fn(|context| {
            if let Poll::Ready(result) = Pin::new(&mut scheduled_receiver).poll(context) {
                return Poll::Ready(result.is_ok());
            }
            if closed.as_mut().poll(context).is_ready() {
                // The worker may have sent the notification before returning, polling can still
                // return pending due to the cooperative scheduling budget of the runtime
                return Poll::Ready(scheduled_receiver.try_recv().is_ok());
            }

            Poll::Pending
        })
        .await
    }
}

/// State that [`ClientDatabase::open()`] reconstructs from storage items, which
/// [`Self::add_storage_item()`] adds in the order they were written
struct Replay<'a, Block>
where
    Block: GenericOwnedBlock,
{
    options: &'a ClientDatabaseInnerOptions,
    /// Chain parameters the database is opened with
    chain_parameters: StorageItemPermanentChainParameters,
    /// Whether stored chain parameters were replayed, which match `chain_parameters` then
    has_chain_parameters: bool,
    block_tree: BlockTree<Block>,
    segment_headers_cache: SegmentHeadersCache,
    segment_header_pages: HeaderPages,
    super_segment_headers_cache: SuperSegmentHeadersCache,
    super_segment_header_pages: HeaderPages,
    shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
}

impl<'a, Block> Replay<'a, Block>
where
    Block: GenericOwnedBlock,
{
    /// Nothing replayed yet, for a database opened with `chain_parameters`
    fn new(
        options: &'a ClientDatabaseInnerOptions,
        chain_parameters: StorageItemPermanentChainParameters,
    ) -> Self {
        Self {
            options,
            chain_parameters,
            has_chain_parameters: false,
            block_tree: BlockTree::default(),
            segment_headers_cache: SegmentHeadersCache::default(),
            segment_header_pages: HeaderPages::default(),
            super_segment_headers_cache: SuperSegmentHeadersCache::default(),
            super_segment_header_pages: HeaderPages::default(),
            shard_max_local_segment_indices: ShardMaxLocalSegmentIndices::default(),
        }
    }

    /// Whether stored chain parameters were replayed, a database without them is empty
    fn has_chain_parameters(&self) -> bool {
        self.has_chain_parameters
    }

    /// Add a block, see [`BlockTree::add_replayed_block()`]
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

        // Contents stay in memory for a long time and must not keep the memory of the whole page
        // group alive
        let system_contract_states_mut = Arc::get_mut(&mut system_contract_states)
            .expect("Decoded above and not shared with anything yet; qed");
        for system_contract_state in system_contract_states_mut {
            system_contract_state.contents =
                mem::take(&mut system_contract_state.contents).into_standalone();
        }

        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBody>(&body)
            .map(|body| BeaconChainBlockDetails::from_body(body.body()));

        self.block_tree.add_replayed_block(
            header,
            BlockDetails {
                mmr_with_block,
                system_contract_states,
            },
            beacon_chain_block_details,
            WriteLocation {
                page_offset,
                num_pages,
            },
            self.options,
        )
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
            .add_segment_headers(&segment_headers);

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
            .add_super_segment_headers(&super_segment_headers);

        Ok(())
    }

    /// Add the highest local segment indices of shards of a storage item. Blocks are written behind
    /// the best block, so the confirmed block number at the write of the entries was at least the
    /// best block number replayed so far minus `block_confirmation_depth`.
    fn add_shard_max_local_segment_indices(
        &mut self,
        storage_item: StorageItemSlice<ShardMaxLocalSegmentIndex>,
    ) {
        let maybe_confirmed_number = self
            .block_tree
            .confirmed_number(self.options.block_confirmation_depth);
        self.shard_max_local_segment_indices.add_entries(
            storage_item
                .entries
                .iter()
                .map(|entry| (entry.shard_index, entry.local_segment_index.as_inner())),
            maybe_confirmed_number,
        );
    }

    /// Add a storage item that [`ClientDatabase::open()`] replays.
    ///
    /// Stored chain parameters must match the ones the database is opened with, and temporary
    /// storage items must follow them.
    fn add_storage_item(
        &mut self,
        storage_item: ReplayedStorageItem,
    ) -> Result<(), ClientDatabaseError> {
        match storage_item {
            ReplayedStorageItem::Start => {
                *self = Self::new(self.options, self.chain_parameters);
                Ok(())
            }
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
                    self.chain_parameters
                        .check_stored(&stored_chain_parameters)?;
                    self.has_chain_parameters = true;
                    Ok(())
                }
                StorageItemPermanent::SegmentHeaders(storage_item) => {
                    self.add_segment_headers(storage_item, page_offset, PageGroupKind::Permanent)
                }
                StorageItemPermanent::SuperSegmentHeaders(storage_item) => self
                    .add_super_segment_headers(storage_item, page_offset, PageGroupKind::Permanent),
            },
            ReplayedStorageItem::Temporary(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages,
            }) => {
                // The chain parameters are committed first, so they are checked before anything
                // else is replayed
                if !self.has_chain_parameters {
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
                        self.add_block(storage_item, page_offset, num_pages)
                    }
                    StorageItemTemporary::SegmentHeaders(storage_item) => self.add_segment_headers(
                        storage_item,
                        page_offset,
                        PageGroupKind::Temporary,
                    ),
                    StorageItemTemporary::SuperSegmentHeaders(storage_item) => self
                        .add_super_segment_headers(
                            storage_item,
                            page_offset,
                            PageGroupKind::Temporary,
                        ),
                    StorageItemTemporary::ShardMaxLocalSegmentIndices(storage_item) => {
                        self.add_shard_max_local_segment_indices(storage_item);
                        Ok(())
                    }
                }
            }
        }
    }

    /// Finish replay (see [`BlockTree::finish_replay()`]) and create the state of a database with
    /// `page_group_size` and the base block at `maybe_base_page_offset`
    fn into_state(
        self,
        genesis_block: Block,
        genesis_system_contract_states: Arc<[ContractSlotState]>,
        page_group_size: u32,
        maybe_base_page_offset: Option<u32>,
    ) -> Result<State<Block>, ClientDatabaseError> {
        let Self {
            options,
            chain_parameters: _,
            has_chain_parameters: _,
            mut block_tree,
            segment_headers_cache,
            segment_header_pages: _,
            super_segment_headers_cache,
            super_segment_header_pages: _,
            shard_max_local_segment_indices,
        } = self;

        block_tree.finish_replay(genesis_block, genesis_system_contract_states, options)?;

        Ok(State {
            block_tree,
            segment_headers_cache,
            super_segment_headers_cache,
            shard_max_local_segment_indices,
            page_group_size,
            maybe_base_page_group_index: maybe_base_page_offset
                .map(|base_page_offset| base_page_offset / page_group_size),
        })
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

impl<Block, StorageBackend> ChainInfo<Block> for ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    #[inline]
    fn best_root(&self) -> BlockRoot {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        self.inner.state.read_blocking().block_tree.best_tip().root
    }

    #[inline]
    fn best_header(&self) -> Block::Header {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        self.inner
            .state
            .read_blocking()
            .block_tree
            .best_block()
            .header()
            .clone()
    }

    #[inline]
    fn best_header_with_details(&self) -> (Block::Header, BlockDetails) {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();
        let best_block = state.block_tree.best_block();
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
            .block_tree
            .ancestor_block(ancestor_block_number, descendant_block_root)
            .map(|block| block.header().clone())
    }

    #[inline]
    fn header(&self, block_root: &BlockRoot) -> Option<Block::Header> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        state
            .block_tree
            .block(block_root)
            .map(|block| block.header().clone())
    }

    #[inline]
    fn header_with_details(&self, block_root: &BlockRoot) -> Option<(Block::Header, BlockDetails)> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        let state = self.inner.state.read_blocking();

        let block = state.block_tree.block(block_root)?;
        let block_details = block.block_details().cloned()?;

        Some((block.header().clone(), block_details))
    }

    #[inline]
    async fn block(&self, block_root: &BlockRoot) -> Result<Block, ReadBlockError> {
        // The read lock is released during the disk read, so block import isn't blocked by it, and
        // the block is looked up again afterwards rather than holding its header, which would keep
        // it from being dropped below the retention horizon
        let write_location = match self
            .inner
            .state
            .read()
            .await
            .block_tree
            .block(block_root)
            .ok_or(ReadBlockError::UnknownBlockRoot)?
            .full_block()
        {
            FullBlock::InMemory(block) => {
                return Ok(block.clone());
            }
            FullBlock::Persisted { write_location } => write_location,
        };

        // Blocks are only persisted once their writes finished, so the storage backend has them
        let read_result = StorageBackendAdapter::read_storage_item::<StorageItemTemporary>(
            &self.inner.storage_backend,
            write_location,
        )
        .await;

        // The block may have been dropped during the read
        let header = self
            .inner
            .state
            .read()
            .await
            .block_tree
            .block(block_root)
            .ok_or(ReadBlockError::UnknownBlockRoot)?
            .header()
            .clone();

        let StorageItemTemporary::Block(storage_item_block) = read_result? else {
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

        let body =
            Block::Body::from_buffer(body).map_err(|_buffer| ReadBlockError::FailedToDecode)?;

        Block::from_parts(header, body).map_err(|_parts| ReadBlockError::FailedToDecode)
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
        let permit = self
            .inner
            .task_sender
            .reserve()
            .await
            .map_err(|_error| PersistBlockError::Unavailable)?;
        let mut state = self.inner.state.write().await;
        let best_number = state.block_tree.best_tip().number;

        let header = block.header().header();

        let block_number = header.prefix.number;
        let block_root = *header.root();

        // A known block would be stored again as a separate fork block, pruning of which would
        // also remove the original block
        if state.block_tree.contains(&block_root) {
            return Err(PersistBlockError::AlreadyKnown);
        }

        if best_number == BlockNumber::ZERO && block_number != BlockNumber::ONE {
            // Special case when syncing on top of the fresh database
            state.insert_first_block(block, block_details);

            return Ok(PersistedBlockInfo { is_new_best: true });
        }

        if block_number == best_number + BlockNumber::ONE {
            let (maybe_new_base, blocks) =
                state.insert_new_best_block(block, block_details, &self.inner.options)?;

            if maybe_new_base.is_some() || !blocks.is_empty() {
                let (scheduled_sender, scheduled_receiver) = oneshot::channel();
                permit.send(Task::Blocks {
                    maybe_new_base,
                    blocks,
                    scheduled_sender,
                });
                drop(state);

                if !self.inner.task_scheduled(scheduled_receiver).await {
                    return Err(PersistBlockError::Unavailable);
                }
            }

            return Ok(PersistedBlockInfo { is_new_best: true });
        }

        state.insert_fork_block(block, block_details, &self.inner.options)?;

        Ok(PersistedBlockInfo { is_new_best: false })
    }

    async fn persist_segment_headers(
        &self,
        segment_headers: Vec<SegmentHeader>,
    ) -> Result<(), PersistSegmentHeadersError> {
        let permit = self
            .inner
            .task_sender
            .reserve()
            .await
            .map_err(|_error| PersistSegmentHeadersError::Unavailable)?;
        let mut state = self.inner.state.write().await;

        let segment_headers = state.add_segment_headers(segment_headers)?;

        if segment_headers.is_empty() {
            return Ok(());
        }

        let (scheduled_sender, scheduled_receiver) = oneshot::channel();
        permit.send(Task::SegmentHeaders {
            segment_headers,
            scheduled_sender,
        });
        drop(state);

        if !self.inner.task_scheduled(scheduled_receiver).await {
            return Err(PersistSegmentHeadersError::Unavailable);
        }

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
            .block_tree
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
            .max_local_segment_index(shard_index)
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
        let permit = self
            .inner
            .task_sender
            .reserve()
            .await
            .map_err(|_error| PersistSuperSegmentsError::Unavailable)?;
        let mut state = self.inner.state.write().await;

        let Some(SuperSegmentsToWrite {
            shard_max_local_segment_indices,
            super_segment_headers,
        }) = state
            .add_super_segments(super_segments, self.inner.options.block_confirmation_depth)?
        else {
            return Ok(false);
        };

        let (scheduled_sender, scheduled_receiver) = oneshot::channel();
        permit.send(Task::SuperSegments {
            shard_max_local_segment_indices,
            super_segment_headers,
            scheduled_sender,
        });
        drop(state);

        if !self.inner.task_scheduled(scheduled_receiver).await {
            return Err(PersistSuperSegmentsError::Unavailable);
        }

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
    /// Opening replays storage items in the order they were written, from where the temporary log
    /// starts (see the crate documentation). The starting block is the base block recorded in the
    /// accepted temporary page group header, or the first block replayed if it records none. Only
    /// the starting block and its descendants are kept, other blocks are skipped. While block 0 is
    /// the best block, a block other than block 1 replaces it as the starting block, like
    /// persisting that block did, also when block 0 is the base block.
    ///
    /// If the temporary log can't start at any temporary page group header (see the crate
    /// documentation), the database starts empty with a warning: the chain parameters are written
    /// again, the permanent log starts over, and the node re-syncs.
    ///
    /// Every block kept at a new highest block number is handled like a new best block: forks are
    /// adjusted towards it, other blocks at block offset `block_confirmation_depth - 1` are pruned,
    /// then the block at block offset `block_confirmation_depth` is confirmed (see the block
    /// lifecycle in [`ClientDatabaseOptions`]). Blocks below the retention horizon are only dropped
    /// once the next new best block is imported. The best block after opening is the last block
    /// kept at the highest block number. It may be behind or on a different fork than the best
    /// block before shutdown, the node re-syncs from there.
    ///
    /// A database that stores another chain or was opened with another block confirmation depth
    /// before is not opened, see the chain parameters of the database in the crate documentation.
    ///
    /// Returns the database with its worker, which the caller has to run with
    /// [`ClientDatabaseWorker::run()`], see the crate documentation.
    pub async fn open<GBB>(
        options: ClientDatabaseOptions<GBB, StorageBackend>,
    ) -> Result<(Self, ClientDatabaseWorker<Block, StorageBackend>), ClientDatabaseError>
    where
        StorageBackend: Clone,
        GBB: FnOnce() -> GenesisBlockBuilderResult<Block>,
    {
        let inner_options = ClientDatabaseInnerOptions::new(&options)?;
        let ClientDatabaseOptions {
            write_buffer_size,
            block_confirmation_depth,
            shard_confirmation_depth: _,
            retarget_interval: _,
            entropy_injection_interval: _,
            entropy_injection_lookback_depth: _,
            shard_rotation_interval: _,
            shard_rotation_delay: _,
            retained_segments: _,
            soft_confirmation_depth: _,
            max_fork_tips: _,
            max_fork_tip_distance: _,
            genesis_block_builder,
            storage_backend,
        } = options;

        let GenesisBlockBuilderResult {
            block: genesis_block,
            system_contract_states: genesis_system_contract_states,
        } = genesis_block_builder();
        let chain_parameters = StorageItemPermanentChainParameters {
            genesis_root: *genesis_block.header().header().root(),
            block_confirmation_depth,
        };
        let mut replay = Replay::new(&inner_options, chain_parameters);

        let mut storage_backend_adapter = StorageBackendAdapter::open(
            write_buffer_size,
            |storage_item| replay.add_storage_item(storage_item),
            storage_backend.clone(),
        )
        .await?;
        // A database without chain parameters is empty and starts with the genesis block below
        if !replay.has_chain_parameters() {
            storage_backend_adapter
                .write_storage_item(StorageItemPermanent::ChainParameters(chain_parameters))
                .await
                .map_err(|error| ClientDatabaseError::FailedToWriteChainParameters { error })?;
        }
        let state = Arc::new(AsyncRwLock::new(replay.into_state(
            genesis_block,
            genesis_system_contract_states,
            storage_backend_adapter.page_group_size(),
            storage_backend_adapter.base_page_offset(),
        )?));
        let (task_sender, task_receiver) = mpsc::channel(1);

        let worker = ClientDatabaseWorker::new(
            Arc::clone(&state),
            inner_options.block_confirmation_depth,
            storage_backend_adapter,
            task_receiver,
        );

        let inner = Inner {
            state,
            storage_backend,
            task_sender,
            options: inner_options,
        };

        Ok((
            Self {
                inner: Arc::new(inner),
            },
            worker,
        ))
    }

    /// Format a new database
    pub async fn format(
        storage_backend: &StorageBackend,
        options: ClientDatabaseFormatOptions,
    ) -> Result<(), ClientDatabaseFormatError> {
        StorageBackendAdapter::format(storage_backend, options).await
    }
}
