//! Client database of the beacon chain and the shards a node runs. They share one storage backend.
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
//! groups are never freed while their database instance is open. So data only goes there in whole
//! pages, like segment headers once there are enough of them, or once per database, like the chain
//! parameters of the beacon chain. Temporary page groups store blocks and everything else until it
//! becomes outdated or moves to permanent page groups, and are freed whole once nothing in them is
//! needed anymore. A database instance starts with one permanent and one temporary page group.
//!
//! Page groups of each kind form an append-only log. A page group holds storage items, each
//! occupying whole pages: a page group header first, then storage items in the order they were
//! written. The last page is left for a "next page group" storage item, which names the page group
//! the log continues in. Every storage item holds its sequence number and a link to the previous
//! storage item of the log, so the log can only be read in the order it was written.
//!
//! Every temporary storage item records the link to the last permanent storage item written in
//! front of it, which commits that permanent storage item and the ones before it. This effectively
//! determines the end of the permanent log and allows replaying both in the original write order
//! without extra complexity. Permanent storage items written after the last temporary storage item
//! are not committed: [`ClientDatabase::open()`] ignores them, and later writes overwrite them.
//!
//! The first permanent storage item of the beacon chain after the header holds the chain parameters
//! of the database: the root of the genesis block of the beacon chain and the block confirmation
//! depth, which must stay the same (see [`ClientDatabaseOptions`]). [`ClientDatabase::open()`]
//! writes them when the database doesn't have them, and otherwise refuses to open the database with
//! other values before anything else is replayed. Other shards store none (see [Shards](#shards)).
//!
//! Segment headers and super segment headers are all kept in memory. Each page they fill is written
//! to permanent page groups once. Full pages from one persist go into as few storage items as
//! possible. Each storage item takes the rest of the permanent page group, or fewer pages if fewer
//! are left. So no page is left unused at the end of a permanent page group. The headers after the
//! last page go to a temporary storage item, together with the highest local segment indices of
//! shards that changed. The next temporary storage item, usually that one, commits the pages
//! written in front of it.
//!
//! The block lifecycle in [`ClientDatabaseOptions`] describes which blocks are kept in memory and
//! when they are written to disk. The oldest block in memory is the base block. It is checked with
//! every new best block, but the worker is only notified of it once it is persisted and then each
//! time it moves to another page group, so about once per page group. The new base block takes
//! effect when the next temporary page group header is written.
//! Each temporary page group header records the base block at that time, and the number of pages of
//! orphaned blocks in the previous temporary page group (see the block lifecycle in
//! [`ClientDatabaseOptions`]). Writing it frees the temporary page groups in front of the page
//! group of the base block. Some of their contents are still needed, so the worker writes them
//! again as one temporary storage item before it sets the new base block: the highest local segment
//! indices of shards last written in front of the base block, and the segment headers and super
//! segment headers after the last page. The latter take less than a page each, so they are simply
//! written again every time.
//!
//! Every page group header records the shard whose log the page group is on and a global header
//! index. Sequence numbers order storage items within a log, global header indices order page group
//! headers across logs.
//!
//! Every page group header records the page group the permanent log of its shard starts in. The
//! permanent log of the beacon chain starts with the first page group, which holds the page group
//! header that defines the database. A temporary page group header also records the page group its
//! temporary log starts in: the page group of the base block, or the page group the log was started
//! in when there is no base block.
//!
//! [`ClientDatabase::open()`] reads the first page of every page group. It tries temporary page
//! group headers newest first by global header index. It skips a header in these cases:
//! * The base block is outside the page group the temporary log starts in.
//! * A page group where a log starts was reused after the header was written. That page group must
//!   still hold a page group header of the same shard and page group kind with a lower global
//!   header index. The tried page group itself counts for the temporary log.
//! * The page group header where the permanent log starts doesn't have sequence number 0, or links
//!   to a previous storage item.
//!
//! Otherwise it replays both logs from the page groups the header records. Blocks in front of the
//! base block are skipped. The first header the temporary log reaches is accepted. If none is, both
//! logs start empty.
//!
//! Both logs are replayed together: every temporary storage item comes after the permanent storage
//! items it commits. If the permanent log doesn't reach the one it records, both logs end in front
//! of it. The state in memory is reconstructed from their storage items. Page groups on neither log
//! are free. Orphaned blocks in the page group the temporary log ends in are counted again from the
//! blocks replayed there. Writing continues after the last storage item of the temporary log and
//! the last committed permanent storage item, overwriting whatever is left there. The base block
//! recorded in the accepted temporary page group header counts as the last one the worker was
//! notified of. Replay starts at it, and the storage item written again when it was set comes after
//! it in the log.
//!
//! The newest temporary page group header of a closed shard (see [Shards](#shards)) records where
//! its logs start. Replay falls back to older temporary page group headers after a crash, so the
//! temporary page group headers from that start on count too. A page group of the shard is stale if
//! its global header index is lower than the one of every page group where these headers record
//! that the log of its kind starts. Starts where a log can't start anymore don't count. A stale
//! page group was freed by the shard while it was open, or left by an earlier instance of the
//! shard. Stale page groups are plain free. So are page groups of a shard without a temporary page
//! group header, which has nothing to replay, and page groups whose page group header names an
//! invalid or phantom shard.
//!
//! ## Worker
//!
//! [`ClientDatabase::open()`] returns a [`ClientDatabaseWorker`] together with the database, which
//! the caller runs. The worker is the only writer of the storage backend, for every database
//! instance on it. Each instance sends tasks to the worker over its own channel. The worker writes
//! tasks one at a time. It writes the tasks of each instance in the order they were sent, and takes
//! instances in turn.
//!
//! [`ClientDatabaseWorker`]: worker::ClientDatabaseWorker
//!
//! A method that writes updates the state in memory and sends a task to the worker without
//! awaiting anything in between, so a dropped future either changed nothing or its task is written
//! completely. A block stays in memory until its write finishes.
//!
//! The worker returns once no database instance is left (see [Closing](#closing)) and everything
//! sent to it is written. Blocks that weren't sent to it yet are lost, like after a crash. Writing
//! them on shutdown would make the size of the database depend on the number of restarts, and the
//! node may stop the worker before the last database handle is dropped anyway. They are synced
//! again after a restart.
//!
//! If a write fails, the worker returns early, and from then on methods that write return
//! `Unavailable` errors.
//!
//! ## Shards
//!
//! [`ClientDatabase::open()`] returns the database instance of the beacon chain. Intermediate
//! shards are opened from it with [`ClientDatabase::open_intermediate_shard()`]. Leaf shards are
//! opened from their intermediate shard with [`ClientDatabase::open_leaf_shard()`]. All database
//! instances share the storage backend and the worker. A child holds a handle of its parent, so all
//! handles of a parent are dropped only after the ones of its children.
//!
//! ### Closing
//!
//! A database instance closes once all its handles are dropped. The worker writes the tasks still
//! in its channel, then moves its page groups to the back of the free page groups, tagged with its
//! shard. Temporary page groups go first, then permanent ones, newest first within each kind. Its
//! logs stay on disk until these page groups are reused, so the shard can be opened again with
//! whatever is left of them. Nothing is written when a database instance closes, so a crash right
//! after changes nothing.
//!
//! The beacon chain closes only when the node stops, and its page groups are not freed then.
//!
//! [`ClientDatabase::open()`] handles the logs of every other shard it finds the same way: their
//! page groups go to the back of the free page groups, tagged with their shard, and the shards are
//! listed in [`OpenedClientDatabase::closed_shards`].
//!
//! ### Opening
//!
//! A shard is opened the same way whether it is new or closed:
//!
//! 1. The worker first finishes closing database instances whose handles were all dropped, so a
//!    shard dropped just before can be opened again.
//! 2. The worker refuses the shard if the shard is open already, or if it doesn't fit. Every
//!    database instance claims the page groups of its minimum size, or the page groups it holds if
//!    there are more. A shard fits if its claim and the claims of all open database instances
//!    together don't exceed the page groups of the storage backend. So no database instance runs
//!    out of free page groups.
//! 3. It waits for writes to the shard's page groups to finish, then takes them out of the free
//!    page groups and hands them to the caller. No other database instance writes them while the
//!    caller replays them.
//! 4. The caller replays them like [`ClientDatabase::open()`] replays the beacon chain, except that
//!    replay only enters these page groups, and shards store no chain parameters.
//! 5. Page groups that are not on the replayed logs go to the front of the free page groups. If
//!    nothing was replayed, the shard starts with empty logs in two free page groups. The page
//!    group header of the permanent log is written right away. Replay needs it where temporary page
//!    group headers say the permanent log starts.
//!
//! If opening is cancelled or replay fails, the taken page groups return to the back of the free
//! page groups, still tagged with the shard.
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
//! the best block before shutdown. That includes a best block set to a lower one (see
//! [`ChainInfoWrite::set_best_block()`]), so whoever opens a shard has to check its blocks again.
//! Written blocks record the best block number though, so forks still can't revert blocks that were
//! final before shutdown. Headers after the last page are written again with later storage items,
//! [`ClientDatabase::open()`] replays them once. Only the highest local segment indices of shards
//! that changed are written, [`ClientDatabase::open()`] merges them. A known block is never written
//! again, so a block that continues the log a second time is an error.
//!
//! A crash can lose a write while a temporary page group header written after it reaches the disk.
//! [`ClientDatabase::open()`] then starts from an older temporary page group header, whose base
//! block may be in page groups that the newer one freed. So a freed page group is only reused once
//! every write up to the temporary page group header that freed it finished. Free page groups are
//! reused in the order they were freed, also after reopening.
//!
//! Storage backend read and write errors are fatal by design: if the storage backend fails, the
//! node is broken and can't make progress anyway, so it is expected to stop. Nothing tries to
//! recover from such errors (for example, the worker returns after a write failed), and there is no
//! need to add recovery logic.
//!
//! ## Size
//!
//! [`ClientDatabase::open()`] refuses a storage backend smaller than the minimum size, which
//! follows from [`ClientDatabaseOptions`] and the page group size (see
//! [`ClientDatabase::min_num_pages()`]). More space is allowed.
//!
//! The minimum size is the sum of:
//! * Permanent page groups for the chain parameters and super segment headers of history up to
//!   `upper_bound_global_history_size` (beacon chain only), and for segment headers of history up
//!   to `upper_bound_history_size`.
//! * Temporary page groups for the blocks within the retention horizon. It keeps whichever reaches
//!   further back:
//!   * the blocks consensus looks up, each assumed to be of `max_block_size`;
//!   * the blocks of the retained segments. Their total size is at most the size of those segments,
//!     but every block takes whole pages, so they are counted as blocks of the size that wastes the
//!     most space.
//! * Temporary page groups for segment headers and super segments written along with those blocks.
//! * Temporary page groups for orphaned blocks: `orphaned_blocks_budget`, plus
//!   `block_confirmation_depth - soft_confirmation_depth - 1` blocks of `max_block_size`. Blocks
//!   written once confirmed after the budget is exceeded can take that extra space.
//! * Three more temporary page groups: the page group of the base block, the page group being
//!   filled, and the next page group, which is taken before the base block moves and frees older
//!   ones.
//!
//! Not every page of a page group is usable: page group headers, next page group entries, unused
//! space at the end of a page group, and the storage item written again when the base block moves
//! result in additional overhead and are accounted for.

#![feature(
    const_convert,
    const_trait_impl,
    default_field_values,
    iter_collect_into,
    mut_restriction,
    try_blocks
)]

mod page_group;
mod size;
mod state;
pub mod storage_backend;
mod storage_backend_adapter;
mod storage_item;
#[cfg(test)]
mod test_utils;
#[cfg(test)]
mod tests;
pub mod worker;

use crate::page_group::page_group_header::DatabaseParameters;
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::size::MinSize;
use crate::state::block_tree::FullBlock;
use crate::state::replay::Replay;
use crate::state::{State, SuperSegmentsToWrite};
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::{
    Logs, StorageBackendAdapter, read_database_parameters, replay_closed_logs,
};
use crate::worker::{ClientDatabaseWorker, InstanceState, Task};
use ab_client_api::{
    BeaconChainInfo, BeaconChainInfoWrite, BlockDetails, ChainInfo, ChainInfoWrite,
    ContractSlotState, PersistBlockError, PersistSegmentHeadersError, PersistSuperSegmentsError,
    PersistedBlockInfo, ReadBlockError, SetBestBlockError, ShardSegmentRoot,
    ShardSegmentRootsError,
};
use ab_core_primitives::block::body::owned::GenericOwnedBlockBody;
use ab_core_primitives::block::header::GenericBlockHeader;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{
    GenericOwnedBlock, OwnedBeaconChainBlock, OwnedIntermediateShardBlock, OwnedLeafShardBlock,
};
use ab_core_primitives::block::{BlockNumber, BlockRoot, GenericBlock};
use ab_core_primitives::segments::{
    HistorySize, LocalSegmentIndex, RecordedHistorySegment, SegmentHeader, SegmentIndex,
    SuperSegment, SuperSegmentHeader, SuperSegmentIndex,
};
use ab_core_primitives::shard::{RealShardKind, ShardIndex};
use async_lock::RwLock as AsyncRwLock;
use cast_as::CastFrom;
use rand::rngs::SysError;
use std::any::Any;
use std::num::{NonZeroU8, NonZeroU32, NonZeroU64, NonZeroUsize};
use std::pin::{Pin, pin};
use std::sync::Arc as StdArc;
use std::task::Poll;
use std::{future, io};
use tokio::sync::{mpsc, oneshot};
use triomphe::Arc;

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
/// The best block can also be set to a lower one (see [`ChainInfoWrite::set_best_block()`]), down
/// to block offset `block_confirmation_depth - 1`. Blocks above it stay as a fork, and block
/// offsets are counted from the highest block instead of the best one until a new block is higher
/// than both. So blocks that are confirmed or can't change stay so.
///
/// At most one block per height stays canonical. A block written at a height that already has a
/// written block is counted as orphaned. It counts the pages of the largest block written at that
/// height, itself included. It is counted in the temporary page group it is written to, until that
/// page group is freed. Before blocks are written at `soft_confirmation_depth`, the orphaned
/// blocks this would add are counted too. If the total exceeds `orphaned_blocks_budget`, blocks
/// are only written at block offset `block_confirmation_depth`, once confirmed.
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
    /// Beacon chain consensus looks up headers two intervals back, so beacon chain blocks within that
    /// depth are kept.
    pub retarget_interval: BlockNumber,
    /// Entropy injection interval, the value of
    /// `PotConsensusConstants::entropy_injection_interval`.
    ///
    /// Together with `entropy_injection_lookback_depth`, it determines how far back beacon chain
    /// consensus looks up headers for entropy, so beacon chain blocks within that depth are kept.
    pub entropy_injection_interval: BlockNumber,
    /// Entropy injection lookback depth, the value of
    /// `PotConsensusConstants::entropy_injection_lookback_depth`.
    ///
    /// See `entropy_injection_interval`.
    pub entropy_injection_lookback_depth: NonZeroU8,
    /// Shard rotation interval, the value of `ConsensusConstants::shard_rotation_interval`.
    ///
    /// Together with `shard_rotation_delay`, it determines how far back beacon chain consensus looks
    /// up headers for shard assignment, so beacon chain blocks within that depth are kept.
    pub shard_rotation_interval: BlockNumber,
    /// Shard rotation delay, the value of `ConsensusConstants::shard_rotation_delay`.
    ///
    /// See `shard_rotation_interval`.
    pub shard_rotation_delay: BlockNumber,
    /// Number of segments up to the one the archiver resumes from whose blocks are kept
    pub retained_segments: NonZeroU64,
    /// Max block size in bytes, the largest block that block verification accepts.
    ///
    /// The beacon chain needs a reference value known upfront, since its database is opened before
    /// the beacon chain can be queried. The minimum size of the database depends on it (see the
    /// crate documentation). Clamped to the sizes of the smallest and the largest encodable block.
    pub max_block_size: u32,
    /// Expected upper bound of the size of blockchain history of each shard, the same value for
    /// every shard.
    ///
    /// The database keeps segment headers of the whole history, so the minimum size of the database
    /// depends on it (see the crate documentation).
    pub upper_bound_history_size: HistorySize,
    /// Expected upper bound of the size of blockchain history of all shards together.
    ///
    /// Only the beacon chain uses it, since only the beacon chain writes super segments and the
    /// highest local segment indices of shards. Each super segment confirms at least one new segment
    /// of some shard, so there are no more super segments than segments of all shards together.
    /// The minimum size of the database depends on it (see the crate documentation).
    pub upper_bound_global_history_size: HistorySize,
    /// Space in bytes that orphaned blocks may take in temporary page groups.
    ///
    /// Every block written at a height beyond the first is counted as orphaned. While orphaned
    /// blocks would take more than this, blocks are only written once they are confirmed (see the
    /// block lifecycle in [`ClientDatabaseOptions`]). With a larger budget, blocks keep being
    /// written at `soft_confirmation_depth` through more reorgs. The minimum size of the database
    /// depends on it (see the crate documentation).
    pub orphaned_blocks_budget: u64,
    /// Size of a segment of recorded history in bytes, [`RecordedHistorySegment::SIZE`] unless a
    /// smaller fake value is used for testing purposes.
    ///
    /// The minimum size of the database depends on it (see the crate documentation).
    pub segment_size: NonZeroU64 =
        NonZeroU64::new(u64::cast_from(RecordedHistorySegment::SIZE)).expect("Not zero; qed"),
    /// Soft confirmation depth for blocks.
    ///
    /// Doesn't prevent forking on the consensus level but makes it extremely unlikely.
    ///
    /// This parameter determines how many blocks are retained in memory before being written to
    /// disk. Writing discarded blocks to disk is a waste of resources, so they are retained in
    /// memory before being soft-confirmed and written to disk for longer-term storage.
    ///
    /// Blocks are usually persisted as soon as they reach this depth, see the block lifecycle in
    /// [`ClientDatabaseOptions`]. More recent blocks are lost when the node shuts down or crashes
    /// and are synced again after a restart (see the crate documentation for why).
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

/// Options for [`ClientDatabase::open_intermediate_shard()`] and
/// [`ClientDatabase::open_leaf_shard()`].
///
/// The other options are the ones of the beacon chain (see [`ClientDatabaseOptions`]).
#[derive(Debug, Copy, Clone)]
pub struct ClientDatabaseShardOptions<GBB> {
    /// Max block size in bytes: the largest block of the shard that block verification accepts.
    /// Beacon chain state determines it.
    ///
    /// The minimum size of the database instance depends on it (see the crate documentation).
    /// Clamped to the sizes of the smallest and the largest encodable block.
    pub max_block_size: u32,
    // TODO: Shards start from beacon chain state, so their first block could probably be inserted
    //  directly instead
    /// Genesis block builder of the shard, see [`ClientDatabaseOptions::genesis_block_builder`].
    ///
    /// Shards store no chain parameters, so nothing checks that the database instance of the shard
    /// stores the chain of this genesis block.
    pub genesis_block_builder: GBB,
}

/// What [`ClientDatabase::open()`] returns: the database instance of the beacon chain, the worker
/// and the closed shards
#[derive(Debug)]
pub struct OpenedClientDatabase<StorageBackend> {
    /// Database instance of the beacon chain
    pub beacon_chain: ClientDatabase<OwnedBeaconChainBlock, StorageBackend>,
    /// Worker of all database instances on the storage backend, which the caller has to run with
    /// [`ClientDatabaseWorker::run()`]
    pub worker: ClientDatabaseWorker<StorageBackend>,
    /// Shards with closed logs and no open database instance, the one written most recently first.
    ///
    /// The order is approximate, it only changes when a shard starts writing to another page
    /// group. A leaf shard may be listed without its intermediate shard, if page groups of the
    /// latter were reused.
    ///
    /// Page groups of closed shards are reused in turn with other free page groups, so shards
    /// whose data is still useful should be opened soon.
    pub closed_shards: Vec<ShardIndex>,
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
    /// The number of bits for new shard segments doesn't match the block body
    #[error("{num_bytes} bytes with bits for new shard segments don't match the block body")]
    NewShardSegmentsBits {
        /// The number of bytes in the storage item
        num_bytes: usize,
    },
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
    /// A permanent storage item of headers doesn't hold one or more full pages
    #[error("{num_headers} headers must fill one or more pages of {num_headers_per_page} headers")]
    HeaderPage {
        /// The number of headers in the storage item
        num_headers: usize,
        /// The number of headers that fit into a page
        num_headers_per_page: usize,
    },
    /// Chain parameters in a log of a shard other than the beacon chain. Only the beacon chain
    /// stores them.
    #[error("Only the beacon chain stores chain parameters")]
    ShardChainParameters,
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
    /// First page group belongs to a shard other than the beacon chain
    #[error("First page group belongs to shard {shard_index} rather than the beacon chain")]
    NonBeaconChainFirstPageGroup {
        /// Shard index in the page group header of the first page group
        shard_index: ShardIndex,
    },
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
    /// Page group is too small for the largest storage item and the storage item that is written
    /// again when the base block moves
    #[error(
        "Page group size {page_group_size} is too small, must be at least {min_page_group_size} \
        pages"
    )]
    PageGroupTooSmallForStorageItems {
        /// Page group size in pages
        page_group_size: u32,
        /// The smallest page group size in pages
        min_page_group_size: u32,
    },
    /// The minimum size of the database doesn't fit into a storage backend
    #[error("The minimum size of the database doesn't fit into a storage backend")]
    MinSizeOverflow,
    /// Shard can't be opened from this database instance: it is not an intermediate shard opened
    /// from the beacon chain or a leaf shard of the intermediate shard it is opened from (see
    /// [`ClientDatabase::open_intermediate_shard()`] and [`ClientDatabase::open_leaf_shard()`])
    #[error("Shard {shard_index} is not a child shard")]
    NotChildShard {
        /// Shard index
        shard_index: ShardIndex,
    },
    /// Shard already has an open database instance, which stays open while any of its handles is
    /// alive
    #[error("Shard {shard_index} is already open")]
    ShardAlreadyOpen {
        /// Shard index
        shard_index: ShardIndex,
    },
    /// The database instance of the shard doesn't fit next to the open ones, see the crate
    /// documentation
    #[error(
        "Shard needs {num_shard_page_groups} page groups, {num_claimed_page_groups} of \
        {num_page_groups} page groups are claimed already"
    )]
    InsufficientCapacity {
        /// The number of page groups of the storage backend
        num_page_groups: u32,
        /// The number of page groups that database instances claim
        num_claimed_page_groups: u32,
        /// The number of page groups that the database instance of the shard would claim
        num_shard_page_groups: u32,
    },
    /// Worker returned, see [`ClientDatabaseWorker::run()`]
    #[error("Worker returned")]
    WorkerStopped,
    /// Storage backend is smaller than the minimum size of the database
    #[error(
        "Storage backend has {num_pages} pages, the database needs at least {min_num_pages}: \
        {num_permanent_page_groups} permanent and {num_temporary_page_groups} temporary page groups"
    )]
    StorageBackendTooSmall {
        /// Number of pages in the storage backend
        num_pages: u32,
        /// The minimum number of pages of the database
        min_num_pages: u32,
        /// The number of permanent page groups of the minimum size
        num_permanent_page_groups: u32,
        /// The number of temporary page groups of the minimum size
        num_temporary_page_groups: u32,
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

#[derive(Debug, Clone)]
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
    max_block_size: u32,
    upper_bound_history_size: HistorySize,
    upper_bound_global_history_size: HistorySize,
    orphaned_blocks_budget: u64,
    segment_size: NonZeroU64,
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
            max_block_size,
            upper_bound_history_size,
            upper_bound_global_history_size,
            orphaned_blocks_budget,
            segment_size,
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
            max_block_size,
            upper_bound_history_size,
            upper_bound_global_history_size,
            orphaned_blocks_budget,
            segment_size,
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

        usize::cast_from(u64::from(fork_pruning_block_offset))
    }

    /// The deepest block offset from the best block at which consensus looks up blocks of a shard
    /// of `shard_kind`.
    ///
    /// Intermediate and leaf shards look up blocks down to `block_confirmation_depth`, where blocks
    /// are confirmed. Retarget, entropy injection and shard rotation use parameters that only
    /// beacon chain headers carry.
    ///
    /// The beacon chain looks up headers, and shard segment roots that its blocks include:
    ///
    /// ```text
    /// headers:
    ///     block_confirmation_depth - 2 + max(
    ///         2 * retarget_interval,
    ///         entropy_injection_interval * entropy_injection_lookback_depth,
    ///         shard_rotation_delay + shard_rotation_interval - 1,
    ///     )
    /// shard segment roots included in beacon chain blocks:
    ///     2 * block_confirmation_depth + shard_confirmation_depth - 2
    /// ```
    ///
    /// `block_confirmation_depth - 2` is the deepest block offset where a fork block can be
    /// imported, and it looks blocks up from its parent. The shard segment roots lookback is at
    /// least `block_confirmation_depth`, since `block_confirmation_depth` is at least 2.
    fn lookback_depth(&self, shard_kind: RealShardKind) -> BlockNumber {
        if shard_kind != RealShardKind::BeaconChain {
            return self.block_confirmation_depth;
        }

        // Saturating math keeps everything when values are too large, like a retention horizon
        // that saturates at block number `0`
        let block_confirmation_depth = u64::from(self.block_confirmation_depth);
        let fork_parent_block_offset = block_confirmation_depth
            .checked_sub(2)
            .expect("Block confirmation depth is checked to be at least 2 in `Self::new()`; qed");
        let header_lookback_depth = fork_parent_block_offset.saturating_add(
            u64::from(self.retarget_interval)
                .saturating_mul(2)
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
        let shard_segment_roots_lookback_depth = block_confirmation_depth
            .saturating_mul(2)
            .saturating_add(u64::from(self.shard_confirmation_depth))
            .saturating_sub(2);

        BlockNumber::from(header_lookback_depth.max(shard_segment_roots_lookback_depth))
    }

    /// How much lower the best block of a database reopened after a crash can be while blocks above
    /// block offset `writing_depth` are not written yet.
    ///
    /// At most `max(write_buffer_size, 1)` writes are in flight, and every new best block writes at
    /// least one storage item.
    fn reopen_slack(&self, writing_depth: BlockNumber) -> BlockNumber {
        let max_writes_in_flight = u64::cast_from(self.write_buffer_size.max(1));

        writing_depth.saturating_add(BlockNumber::from(max_writes_in_flight))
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
    shard_index: ShardIndex,
    database_parameters: DatabaseParameters,
    /// Database instance of the parent shard, `None` for the beacon chain.
    ///
    /// Holding it keeps the parent open until this instance is dropped.
    _parent: Option<StdArc<dyn Any + Send + Sync>>,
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

/// Client database
#[derive(Debug)]
pub struct ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    inner: StdArc<Inner<Block, StorageBackend>>,
}

impl<Block, StorageBackend> Clone for ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    fn clone(&self) -> Self {
        Self {
            inner: StdArc::clone(&self.inner),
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
    fn fork_tip_headers(&self) -> Vec<Block::Header> {
        // Blocking read lock is fine because where a write lock is only taken for a short time and
        // most locks are read locks
        self.inner
            .state
            .read_blocking()
            .block_tree
            .blocks_without_descendants()
            .map(|block| block.header().clone())
            .collect()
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
            best_number: _,
            header: _,
            body,
            mmr_with_block: _,
            new_shard_segments_bits: _,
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

        // Genesis segment of the beacon chain is included in block #1 above, other shards include
        // their first segment like any other segment
        let first_local_segment_index = if Block::Block::SHARD_KIND == RealShardKind::BeaconChain {
            LocalSegmentIndex::ONE
        } else {
            LocalSegmentIndex::ZERO
        };
        if last_local_segment_index < first_local_segment_index {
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
                let mut local_segment_index = current_local_segment_index;

                while let Some(previous_local_segment_index) =
                    local_segment_index.checked_sub(LocalSegmentIndex::ONE)
                    && let Some(segment_header) = state
                        .segment_headers_cache
                        .get_segment_header(previous_local_segment_index)
                    && segment_header.last_archived_block.number == last_archived_block_number
                {
                    headers_for_block.insert(0, segment_header);
                    local_segment_index = previous_local_segment_index;
                }

                return headers_for_block;
            }

            // iterate segments further
            if target_block_number > block_number {
                if current_local_segment_index > first_local_segment_index {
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
        let highest_number = state.block_tree.highest_number();

        let header = block.header().header();

        let block_number = header.prefix.number;
        let block_root = *header.root();

        // A known block would be stored again as a separate fork block, pruning of which would
        // also remove the original block
        if state.block_tree.contains(&block_root) {
            return Err(PersistBlockError::AlreadyKnown);
        }

        // TODO: A database instance with blocks can only continue from them one by one. A shard
        //  that is opened again after a long time needs a way to start over with Snap sync, since
        //  other nodes don't have the blocks in between anymore
        if highest_number == BlockNumber::ZERO && block_number != BlockNumber::ONE {
            // Special case when syncing on top of the fresh database
            state.insert_first_block(block, block_details);

            return Ok(PersistedBlockInfo { is_new_best: true });
        }

        // The heaviest chain is the best one, and the first one of the same weight stays the best
        // one. The solution range only depends on confirmed blocks, so for forks that are accepted
        // here the heaviest chain is the longest one, and there is no need to know the weight.
        if block_number == highest_number + BlockNumber::ONE {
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

        let is_new_best = state.insert_fork_block(block, block_details, &self.inner.options)?;

        Ok(PersistedBlockInfo { is_new_best })
    }

    async fn set_best_block(&self, block_root: &BlockRoot) -> Result<(), SetBestBlockError> {
        self.inner
            .state
            .write()
            .await
            .set_best_block(block_root, &self.inner.options)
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
        permit.send(Task::Segments {
            shard_max_local_segment_indices: Vec::new(),
            segment_headers,
            super_segment_headers: Vec::new(),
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
        permit.send(Task::Segments {
            shard_max_local_segment_indices,
            segment_headers: Vec::new(),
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
{
    /// The minimum number of pages of a storage backend that [`Self::open()`] accepts with
    /// `options`, once it is formatted with page groups of `page_group_size` pages.
    ///
    /// See the [size section of the crate documentation](crate#size) for what it consists of.
    ///
    /// Returns an error if options are invalid, a page group is too small for the largest storage
    /// item, or the minimum doesn't fit into a storage backend.
    pub fn min_num_pages<GBB>(
        options: &ClientDatabaseOptions<GBB, StorageBackend>,
        page_group_size: NonZeroU32,
    ) -> Result<u32, ClientDatabaseError> {
        let inner_options = ClientDatabaseInnerOptions::new(options)?;

        Ok(MinSize::new::<Block>(&inner_options, page_group_size.get())?.num_pages)
    }
}

impl<StorageBackend> ClientDatabase<OwnedBeaconChainBlock, StorageBackend>
where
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
    /// documentation), the database starts empty with an error logged: the chain parameters are
    /// written again, the permanent log starts over, and the node re-syncs.
    ///
    /// Every block kept at a new highest block number is handled like a new best block: forks are
    /// adjusted towards it, other blocks at block offset `block_confirmation_depth - 1` are pruned,
    /// then the block at block offset `block_confirmation_depth` is confirmed (see the block
    /// lifecycle in [`ClientDatabaseOptions`]). Blocks below the retention horizon are only dropped
    /// once the next new best block is imported. The best block after opening is the last block
    /// kept at the highest block number. It may be behind or on a different fork than the best
    /// block before shutdown, the node re-syncs from there.
    ///
    /// Every block records the best block number when it is written. Opening takes the highest one
    /// recorded by a block that was the highest replayed block when it was read. Blocks at block
    /// offset `block_confirmation_depth - 1` and deeper from that number are final: other blocks
    /// there are pruned, and fork blocks there are rejected. So a reorg can't revert blocks
    /// confirmed before shutdown.
    ///
    /// A database that stores another chain or was opened with another block confirmation depth
    /// before is not opened, see the chain parameters of the database in the crate documentation.
    /// A database whose storage backend is smaller than [`Self::min_num_pages()`] is not opened
    /// either.
    ///
    /// Only the logs of the beacon chain are replayed. Logs of other shards that are found are
    /// closed (see the crate documentation).
    ///
    /// Returns the database with its worker, which the caller has to run with
    /// [`ClientDatabaseWorker::run()`], see the crate documentation.
    pub async fn open<GBB>(
        options: ClientDatabaseOptions<GBB, StorageBackend>,
    ) -> Result<OpenedClientDatabase<StorageBackend>, ClientDatabaseError>
    where
        StorageBackend: Clone,
        GBB: FnOnce() -> GenesisBlockBuilderResult<OwnedBeaconChainBlock>,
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
            max_block_size: _,
            upper_bound_history_size: _,
            upper_bound_global_history_size: _,
            orphaned_blocks_budget: _,
            segment_size: _,
            soft_confirmation_depth: _,
            max_fork_tips: _,
            max_fork_tip_distance: _,
            genesis_block_builder,
            storage_backend,
        } = options;

        let database_parameters = read_database_parameters(&storage_backend).await?;
        let min_size = MinSize::new::<OwnedBeaconChainBlock>(
            &inner_options,
            database_parameters.page_group_size,
        )?;
        let num_pages = storage_backend.num_pages();
        if num_pages < min_size.num_pages {
            return Err(ClientDatabaseError::StorageBackendTooSmall {
                num_pages,
                min_num_pages: min_size.num_pages,
                num_permanent_page_groups: min_size.num_permanent_page_groups,
                num_temporary_page_groups: min_size.num_temporary_page_groups,
            });
        }

        let GenesisBlockBuilderResult {
            block: genesis_block,
            system_contract_states: genesis_system_contract_states,
        } = genesis_block_builder();
        let chain_parameters = StorageItemPermanentChainParameters {
            genesis_root: *genesis_block.header().header().root(),
            block_confirmation_depth,
        };
        let mut replay = Replay::new(
            &inner_options,
            Some(chain_parameters),
            database_parameters.page_group_size,
        );

        let (mut storage_backend_adapter, mut logs) = StorageBackendAdapter::open(
            database_parameters,
            write_buffer_size,
            |storage_item| replay.add_storage_item(storage_item),
            storage_backend.clone(),
        )
        .await?;
        // Writing continues in the page group the temporary log ends in, with the orphaned blocks
        // replayed there
        logs.add_orphaned_pages(
            replay.num_orphaned_pages_in(logs.last_temporary_page_group_index()),
        );
        // A database without chain parameters is empty and starts with the genesis block below
        if !replay.has_chain_parameters() {
            storage_backend_adapter
                .write_permanent_storage_item(
                    &mut logs,
                    StorageItemPermanent::ChainParameters(chain_parameters),
                )
                .await
                .map_err(|error| ClientDatabaseError::FailedToWriteChainParameters { error })?;
        }
        let closed_shards = storage_backend_adapter.closed_shards();
        let state = Arc::new(AsyncRwLock::new(replay.into_state(
            genesis_block,
            genesis_system_contract_states,
            logs.base_page_offset(),
            logs.num_orphaned_pages(),
        )?));
        let (task_sender, task_receiver) = mpsc::channel(1);

        let worker = ClientDatabaseWorker::new(
            storage_backend_adapter,
            inner_options.block_confirmation_depth,
            InstanceState::BeaconChain(Arc::clone(&state)),
            logs,
            task_receiver,
            min_size.num_page_groups(),
        );

        let inner = Inner {
            state,
            storage_backend,
            task_sender,
            options: inner_options,
            shard_index: ShardIndex::BEACON_CHAIN,
            database_parameters,
            _parent: None,
        };

        Ok(OpenedClientDatabase {
            beacon_chain: Self {
                inner: StdArc::new(inner),
            },
            worker,
            closed_shards,
        })
    }

    /// Open the database instance of intermediate shard `shard_index` on the storage backend of
    /// the beacon chain, see the crate documentation.
    ///
    /// Returns an error if `shard_index` is not an intermediate shard, if the shard is already
    /// open, or if its database instance doesn't fit. If the returned future is dropped before it
    /// finishes, the shard stays closed.
    ///
    /// The shard stays open, and its space stays taken, until all handles of the returned database
    /// instance are dropped, including the ones held by leaf shards that were opened from it. There
    /// is no way to get a handle from a leaf shard, so keep one for as long as it is needed.
    pub async fn open_intermediate_shard<GBB>(
        &self,
        shard_index: ShardIndex,
        options: ClientDatabaseShardOptions<GBB>,
    ) -> Result<ClientDatabase<OwnedIntermediateShardBlock, StorageBackend>, ClientDatabaseError>
    where
        StorageBackend: Clone,
        GBB: FnOnce() -> GenesisBlockBuilderResult<OwnedIntermediateShardBlock>,
    {
        if !shard_index.is_intermediate_shard() {
            return Err(ClientDatabaseError::NotChildShard { shard_index });
        }

        self.open_child(shard_index, options, InstanceState::IntermediateShard)
            .await
    }
}

impl<StorageBackend> ClientDatabase<OwnedIntermediateShardBlock, StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Open the database instance of leaf shard `shard_index`, a child shard of this intermediate
    /// shard, on the same storage backend.
    ///
    /// See [`ClientDatabase::open_intermediate_shard()`], which works the same way.
    pub async fn open_leaf_shard<GBB>(
        &self,
        shard_index: ShardIndex,
        options: ClientDatabaseShardOptions<GBB>,
    ) -> Result<ClientDatabase<OwnedLeafShardBlock, StorageBackend>, ClientDatabaseError>
    where
        StorageBackend: Clone,
        GBB: FnOnce() -> GenesisBlockBuilderResult<OwnedLeafShardBlock>,
    {
        if !shard_index.is_child_of(self.inner.shard_index) {
            return Err(ClientDatabaseError::NotChildShard { shard_index });
        }

        self.open_child(shard_index, options, InstanceState::LeafShard)
            .await
    }
}

impl<Block, StorageBackend> ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend + Clone,
{
    /// Open the database instance of `shard_index`, a child shard of this one, with `options`.
    /// `instance_state` wraps the state of the instance for the worker.
    ///
    /// The worker takes the page groups of the closed logs of the shard, and this method replays
    /// them. If the returned future is dropped or replay fails, the channel of the child closes.
    /// The worker then returns the taken page groups to the shard.
    async fn open_child<ChildBlock, GBB>(
        &self,
        shard_index: ShardIndex,
        options: ClientDatabaseShardOptions<GBB>,
        instance_state: fn(Arc<AsyncRwLock<State<ChildBlock>>>) -> InstanceState,
    ) -> Result<ClientDatabase<ChildBlock, StorageBackend>, ClientDatabaseError>
    where
        ChildBlock: GenericOwnedBlock,
        GBB: FnOnce() -> GenesisBlockBuilderResult<ChildBlock>,
    {
        let ClientDatabaseShardOptions {
            max_block_size,
            genesis_block_builder,
        } = options;
        let inner_options = ClientDatabaseInnerOptions {
            max_block_size,
            ..self.inner.options.clone()
        };
        let database_parameters = self.inner.database_parameters;
        let min_size =
            MinSize::new::<ChildBlock>(&inner_options, database_parameters.page_group_size)?;

        let (task_sender, task_receiver) = mpsc::channel(1);
        let (reply_sender, reply_receiver) = oneshot::channel();
        self.inner
            .task_sender
            .send(Task::OpenShard {
                shard_index,
                num_min_page_groups: min_size.num_page_groups(),
                task_receiver,
                reply_sender,
            })
            .await
            .map_err(|_error| ClientDatabaseError::WorkerStopped)?;
        let taken_page_groups = reply_receiver
            .await
            .map_err(|_cancelled| ClientDatabaseError::WorkerStopped)??;

        let GenesisBlockBuilderResult {
            block: genesis_block,
            system_contract_states: genesis_system_contract_states,
        } = genesis_block_builder();

        let mut replay = Replay::new(&inner_options, None, database_parameters.page_group_size);
        let mut maybe_logs = replay_closed_logs(
            &self.inner.storage_backend,
            database_parameters,
            shard_index,
            &taken_page_groups,
            |storage_item| replay.add_storage_item(storage_item),
        )
        .await?;
        // Writing continues in the page group the temporary log ends in, with the orphaned blocks
        // replayed there
        if let Some(logs) = &mut maybe_logs {
            logs.add_orphaned_pages(
                replay.num_orphaned_pages_in(logs.last_temporary_page_group_index()),
            );
        }

        let state = Arc::new(AsyncRwLock::new(replay.into_state(
            genesis_block,
            genesis_system_contract_states,
            maybe_logs.as_ref().and_then(Logs::base_page_offset),
            maybe_logs.as_ref().map_or(0, Logs::num_orphaned_pages),
        )?));

        task_sender
            .send(Task::Attach {
                maybe_logs,
                state: instance_state(Arc::clone(&state)),
            })
            .await
            .map_err(|_error| ClientDatabaseError::WorkerStopped)?;

        let parent = StdArc::clone(&self.inner);
        let inner = Inner {
            state,
            storage_backend: self.inner.storage_backend.clone(),
            task_sender,
            options: inner_options,
            shard_index,
            database_parameters,
            _parent: Some(parent),
        };

        Ok(ClientDatabase {
            inner: StdArc::new(inner),
        })
    }
}

impl<Block, StorageBackend> ClientDatabase<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Format a new database
    pub async fn format(
        storage_backend: &StorageBackend,
        options: ClientDatabaseFormatOptions,
    ) -> Result<(), ClientDatabaseFormatError> {
        StorageBackendAdapter::format(storage_backend, options).await
    }
}
