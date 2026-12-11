use crate::page_group::page_group_header::DatabaseParameters;
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::storage_backend::{
    ClientDatabaseStorageBackend, OwnedPages, SharedPages, StorageBackendError,
};
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::log_stream::StorageItemHandlerArg;
use crate::storage_backend_adapter::{
    Logs, StorageBackendAdapter, WriteLocation, read_database_parameters,
};
use crate::storage_item::fields::{AppendingFieldsWriter, FieldsWriter};
use crate::worker::ClientDatabaseWorkerError;
use crate::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatOptions, ClientDatabaseInnerOptions,
    ClientDatabaseOptions, ClientDatabaseShardOptions, GenesisBlockBuilderResult,
    OpenedClientDatabase,
};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_aligned_buffer::alignment::Align16;
use ab_client_api::{BlockDetails, ChainInfo, ChainInfoWrite, PersistBlockError};
use ab_core_primitives::block::body::owned::{
    OwnedIntermediateShardBlockInfo, OwnedLeafShardBlockInfo,
};
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::header::{
    BlockHeaderBeaconChainInfo, BlockHeaderConsensusInfo, BlockHeaderEd25519Seal,
    BlockHeaderFixedConsensusParameters, BlockHeaderPrefix, BlockHeaderSeal,
    OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::{
    GenericOwnedBlock, OwnedBeaconChainBlock, OwnedBeaconChainBlockBuilder,
    OwnedIntermediateShardBlock, OwnedLeafShardBlock,
};
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::ed25519::{Ed25519PublicKey, Ed25519Signature};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, SlotNumber};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, HistorySize, LastArchivedBlock, LocalSegmentIndex, SegmentHeader,
    SegmentIndex, SegmentPosition, SegmentRoot, ShardSegmentRootWithPosition, SuperSegment,
    SuperSegmentHeader, SuperSegmentIndex, SuperSegmentRoot,
};
use ab_core_primitives::shard::{NumShards, ShardIndex};
use ab_core_primitives::solutions::{Solution, SolutionRange};
use ab_core_primitives::trees::BlockMerkleMountainRange;
use futures::channel::oneshot;
use futures::executor;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::num::{NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64, NonZeroUsize};
use std::ops::RangeInclusive;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::task::{Context, Waker};
use std::{fmt, future, io, mem};
use triomphe::Arc;

const NUM_PAGES: u32 = 4096;
pub(crate) const PAGE_GROUP_SIZE: NonZeroU32 = NonZeroU32::new(256).unwrap();

thread_local! {
    /// Workers of databases opened on this thread, see [`block_on()`]
    static WORKERS: RefCell<Vec<Pin<Box<dyn Future<Output = ()>>>>> =
        const { RefCell::new(Vec::new()) };
    /// Error of the last worker that failed on this thread, see [`take_worker_error()`]
    static WORKER_ERROR: RefCell<Option<ClientDatabaseWorkerError>> = const { RefCell::new(None) };
}

/// Poll workers of databases opened on this thread with `context` and remove the ones that
/// returned
fn poll_workers(context: &mut Context<'_>) {
    WORKERS.with_borrow_mut(|workers| {
        workers.retain_mut(|worker| worker.as_mut().poll(context).is_pending());
    });
}

/// Run `future` to completion on this thread, together with workers of databases opened on it
pub(crate) fn block_on<Fut>(future: Fut) -> Fut::Output
where
    Fut: Future,
{
    let mut future = pin!(future);
    executor::block_on(future::poll_fn(|context| {
        poll_workers(context);
        future.as_mut().poll(context)
    }))
}

/// Run workers of databases opened on this thread until each of them waits for something
pub(crate) fn run_workers() {
    poll_workers(&mut Context::from_waker(Waker::noop()));
}

/// Take the error of the last worker that failed on this thread
pub(crate) fn take_worker_error() -> Option<ClientDatabaseWorkerError> {
    WORKER_ERROR.take()
}

/// How a read or write scheduled with [`MemoryStorageBackend::fail_read()`] or
/// [`MemoryStorageBackend::fail_write()`] fails
#[derive(Debug, Copy, Clone)]
pub(crate) enum Fault {
    /// The request finishes with an I/O error
    Error,
    /// The request is cancelled, its result is never sent
    Cancel,
    /// The write finishes successfully, but only its first `num_pages` pages reach the pages, as
    /// if the process was killed before all of it reached the disk. With zero pages the write is
    /// lost entirely.
    ///
    /// Reads are not torn.
    Tear {
        /// Number of pages that reach the pages
        num_pages: u32,
    },
    /// Only this write is held back, as if it were still in flight.
    ///
    /// Reads are not held this way.
    Hold,
}

/// Fault of a read or write that is scheduled after a number of requests, clones share the same
/// schedule
#[derive(Default, Clone)]
struct ScheduledFault {
    /// Number of requests that still succeed before the fault and the fault itself
    inner: Arc<Mutex<Option<(usize, Fault)>>>,
}

impl ScheduledFault {
    /// Schedule `fault` after `num_requests` more requests, replacing a previously scheduled fault
    fn set(&self, num_requests: usize, fault: Fault) {
        *self.inner.lock().unwrap() = Some((num_requests, fault));
    }

    /// Count a new request, returns the fault if it fails
    fn take(&self) -> Option<Fault> {
        let mut inner = self.inner.lock().unwrap();
        let (remaining_requests, fault) = inner.as_mut()?;
        let Some(new_remaining_requests) = remaining_requests.checked_sub(1) else {
            let fault = *fault;
            inner.take();
            return Some(fault);
        };
        *remaining_requests = new_remaining_requests;

        None
    }
}

/// Write that is held back by [`MemoryStorageBackend::hold_writes()`] or [`Fault::Hold`]
struct HeldWrite {
    buffer: SharedPages,
    offset: u32,
    /// Number of pages of `buffer` that reach the pages
    num_pages: u32,
    sender: oneshot::Sender<(Result<(), StorageBackendError>, SharedPages)>,
}

/// Read that is held back by [`MemoryStorageBackend::hold_reads()`]
struct HeldRead {
    buffer: OwnedPages,
    num_pages: u32,
    offset: u32,
    sender: oneshot::Sender<(Result<(), StorageBackendError>, OwnedPages)>,
}

/// In-memory storage backend, clones share the same pages, so a database can be reopened on them
/// after the previous instance was dropped.
///
/// Only pages that were written are stored, other pages read as zeroes. So a storage backend can be
/// much larger than what tests write to it.
#[derive(Clone)]
pub(crate) struct MemoryStorageBackend {
    /// The number of pages of the storage backend
    num_pages: u32,
    /// Contents of the pages that were written, keyed by page offset
    pages: Arc<Mutex<BTreeMap<u32, Box<[u8; OwnedPages::ALIGN as usize]>>>>,
    /// Page offset and number of pages of each write so far, see [`Self::writes()`]
    writes: Arc<Mutex<Vec<(u32, u32)>>>,
    /// Number of writes that still reach the pages, `None` means unlimited
    remaining_writes: Arc<Mutex<Option<usize>>>,
    /// Writes that neither reached the pages nor finished yet
    held_writes: Arc<Mutex<Vec<HeldWrite>>>,
    /// Whether new writes are held, see [`Self::hold_writes()`]
    is_holding_writes: Arc<AtomicBool>,
    /// Reads that didn't finish yet, `None` means reads are not held
    held_reads: Arc<Mutex<Option<Vec<HeldRead>>>>,
    /// Read that fails, see [`Self::fail_read()`]
    read_fault: ScheduledFault,
    /// Write that fails, see [`Self::fail_write()`]
    write_fault: ScheduledFault,
}

impl fmt::Debug for MemoryStorageBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryStorageBackend")
            .finish_non_exhaustive()
    }
}

impl ClientDatabaseStorageBackend for MemoryStorageBackend {
    fn num_pages(&self) -> u32 {
        self.num_pages
    }

    fn read(
        &self,
        buffer: OwnedPages,
        num_pages: u32,
        offset: u32,
    ) -> oneshot::Receiver<(Result<(), StorageBackendError>, OwnedPages)> {
        let (sender, receiver) = oneshot::channel();

        if let Some(fault) = self.read_fault.take() {
            match fault {
                Fault::Error => {
                    sender
                        .send((Err(io::Error::other("Read failed").into()), buffer))
                        .unwrap();
                }
                Fault::Cancel => drop(sender),
                Fault::Tear { num_pages: _ } => panic!("Reads are not torn"),
                Fault::Hold => panic!("Reads are not held this way"),
            }
            return receiver;
        }

        if let Some(held_reads) = self.held_reads.lock().unwrap().as_mut() {
            held_reads.push(HeldRead {
                buffer,
                num_pages,
                offset,
                sender,
            });
        } else {
            sender
                .send(self.read_now(buffer, num_pages, offset))
                .unwrap();
        }

        receiver
    }

    fn write(
        &self,
        buffer: SharedPages,
        offset: u32,
    ) -> oneshot::Receiver<(Result<(), StorageBackendError>, SharedPages)> {
        let (sender, receiver) = oneshot::channel();
        assert!(buffer.len().is_multiple_of(SharedPages::ALIGN));
        self.writes
            .lock()
            .unwrap()
            .push((offset, buffer.len() / SharedPages::ALIGN));

        let fault = self.write_fault.take();
        let num_pages = match fault {
            Some(Fault::Error) => {
                sender
                    .send((Err(io::Error::other("Write failed").into()), buffer))
                    .unwrap();
                return receiver;
            }
            Some(Fault::Cancel) => {
                return receiver;
            }
            Some(Fault::Tear { num_pages }) => num_pages,
            Some(Fault::Hold) | None => buffer.len() / SharedPages::ALIGN,
        };

        if matches!(fault, Some(Fault::Hold)) || self.is_holding_writes.load(Ordering::Relaxed) {
            self.held_writes.lock().unwrap().push(HeldWrite {
                buffer,
                offset,
                num_pages,
                sender,
            });
        } else {
            sender
                .send(self.write_now(buffer, offset, num_pages))
                .unwrap();
        }

        receiver
    }
}

impl MemoryStorageBackend {
    /// Create a new formatted storage backend
    pub(crate) fn new() -> Self {
        Self::with_size(NUM_PAGES, PAGE_GROUP_SIZE)
    }

    /// Create a new storage backend of the minimum size of a database with [`database_options()`]
    /// formatted with `page_group_size`
    pub(crate) fn with_min_size(page_group_size: NonZeroU32) -> Self {
        Self::with_size(
            min_num_pages(&database_options(&()), page_group_size),
            page_group_size,
        )
    }

    /// Create a new storage backend of `num_pages` pages that is not formatted
    pub(crate) fn new_unformatted(num_pages: u32) -> Self {
        Self {
            num_pages,
            pages: Arc::default(),
            writes: Arc::default(),
            remaining_writes: Arc::default(),
            held_writes: Arc::default(),
            is_holding_writes: Arc::default(),
            held_reads: Arc::default(),
            read_fault: ScheduledFault::default(),
            write_fault: ScheduledFault::default(),
        }
    }

    /// Create a new storage backend of `num_pages` pages formatted with `page_group_size`.
    ///
    /// With page groups of a few pages, a few storage items are enough to start new page groups and
    /// to run out of them.
    pub(crate) fn with_size(num_pages: u32, page_group_size: NonZeroU32) -> Self {
        let storage_backend = Self::new_unformatted(num_pages);

        block_on(ClientDatabase::<OwnedBeaconChainBlock, Self>::format(
            &storage_backend,
            ClientDatabaseFormatOptions {
                page_group_size,
                force: true,
            },
        ))
        .unwrap();

        storage_backend
    }

    /// Page offset and number of pages of each write so far, including the ones that failed and
    /// the one of formatting
    pub(crate) fn writes(&self) -> Vec<(u32, u32)> {
        self.writes.lock().unwrap().clone()
    }

    /// Fail the read after `num_reads` more reads with `fault`, other reads succeed
    pub(crate) fn fail_read(&self, num_reads: usize, fault: Fault) {
        self.read_fault.set(num_reads, fault);
    }

    /// Fail the write after `num_writes` more writes with `fault`, other writes succeed
    pub(crate) fn fail_write(&self, num_writes: usize, fault: Fault) {
        self.write_fault.set(num_writes, fault);
    }

    /// Flip all bits of the byte at `byte_offset` in the page at `page_offset`
    pub(crate) fn flip_byte(&self, page_offset: u32, byte_offset: u32) {
        assert!(page_offset < self.num_pages);
        let mut pages = self.pages.lock().unwrap();
        let page = pages.entry(page_offset).or_insert_with(|| Box::new([0; _]));
        page[byte_offset as usize] ^= u8::MAX;
    }

    /// Only let `num_writes` more writes reach the pages and silently drop the rest, `None` lets
    /// all writes through again
    pub(crate) fn limit_writes(&self, num_writes: Option<usize>) {
        *self.remaining_writes.lock().unwrap() = num_writes;
    }

    /// Hold back writes until [`Self::release_writes()`] or [`Self::fail_held_writes()`], as if
    /// they were still in flight
    pub(crate) fn hold_writes(&self) {
        self.is_holding_writes.store(true, Ordering::Relaxed);
    }

    /// Let held writes reach the pages in the order they were submitted in and stop holding writes.
    ///
    /// Writes reach the pages even if nothing receives their results anymore.
    pub(crate) fn release_writes(&self) {
        self.is_holding_writes.store(false, Ordering::Relaxed);
        let held_writes = mem::take(&mut *self.held_writes.lock().unwrap());
        for HeldWrite {
            buffer,
            offset,
            num_pages,
            sender,
        } in held_writes
        {
            drop(sender.send(self.write_now(buffer, offset, num_pages)));
        }
    }

    /// Fail held writes without them reaching the pages and stop holding writes
    pub(crate) fn fail_held_writes(&self) {
        self.is_holding_writes.store(false, Ordering::Relaxed);
        let held_writes = mem::take(&mut *self.held_writes.lock().unwrap());
        for HeldWrite {
            buffer,
            offset: _,
            num_pages: _,
            sender,
        } in held_writes
        {
            sender
                .send((Err(io::Error::other("Write failed").into()), buffer))
                .unwrap();
        }
    }

    /// Hold back reads until [`Self::release_reads()`], as if they were still in flight
    pub(crate) fn hold_reads(&self) {
        self.held_reads.lock().unwrap().get_or_insert_default();
    }

    /// Finish held reads and stop holding reads
    pub(crate) fn release_reads(&self) {
        let held_reads = self.held_reads.lock().unwrap().take().unwrap_or_default();
        for HeldRead {
            buffer,
            num_pages,
            offset,
            sender,
        } in held_reads
        {
            drop(sender.send(self.read_now(buffer, num_pages, offset)));
        }
    }

    /// Read `num_pages` pages at `offset` into `buffer`
    fn read_now(
        &self,
        mut buffer: OwnedPages,
        num_pages: u32,
        offset: u32,
    ) -> (Result<(), StorageBackendError>, OwnedPages) {
        buffer.truncate(0);
        if u64::from(offset) + u64::from(num_pages) > u64::from(self.num_pages) {
            return (Err(io::Error::other("Read out of bounds").into()), buffer);
        }

        let pages = self.pages.lock().unwrap();
        let result = buffer
            .try_ensure_capacity(num_pages * OwnedPages::ALIGN)
            .and_then(|()| {
                (offset..offset + num_pages).try_for_each(|page_offset| {
                    let page = pages.get(&page_offset).map_or(&[0; _], |page| &**page);
                    buffer.append(page)
                })
            })
            .map_err(StorageBackendError::from);

        (result, buffer)
    }

    /// Write the first `num_pages` pages of `buffer` at `offset`
    fn write_now(
        &self,
        buffer: SharedPages,
        offset: u32,
        num_pages: u32,
    ) -> (Result<(), StorageBackendError>, SharedPages) {
        if let Some(remaining_writes) = self.remaining_writes.lock().unwrap().as_mut() {
            let Some(new_remaining_writes) = remaining_writes.checked_sub(1) else {
                // Lost as if the process was killed before the write reached the disk
                return (Ok(()), buffer);
            };
            *remaining_writes = new_remaining_writes;
        }

        let buffer_num_pages = buffer.len() / SharedPages::ALIGN;
        if u64::from(offset) + u64::from(buffer_num_pages) > u64::from(self.num_pages) {
            return (Err(io::Error::other("Write out of bounds").into()), buffer);
        }

        let mut pages = self.pages.lock().unwrap();
        let (buffer_pages, _remainder) = buffer.as_chunks();
        for (page_offset, page) in (offset..).zip(buffer_pages.iter().take(num_pages as usize)) {
            pages.insert(page_offset, Box::new(*page));
        }

        (Ok(()), buffer)
    }
}

pub(crate) type Database = ClientDatabase<OwnedBeaconChainBlock, MemoryStorageBackend>;
pub(crate) type IntermediateShardDatabase =
    ClientDatabase<OwnedIntermediateShardBlock, MemoryStorageBackend>;
pub(crate) type LeafShardDatabase = ClientDatabase<OwnedLeafShardBlock, MemoryStorageBackend>;

fn consensus_info() -> BlockHeaderConsensusInfo {
    BlockHeaderConsensusInfo {
        slot: SlotNumber::ZERO,
        proof_of_time: PotOutput::default(),
        future_proof_of_time: PotOutput::default(),
        solution: Solution::genesis_solution(),
    }
}

fn seal() -> BlockHeaderEd25519Seal {
    BlockHeaderEd25519Seal {
        public_key: Ed25519PublicKey::default(),
        signature: Ed25519Signature::default(),
    }
}

/// Beacon chain block with the body of `block_builder`, `salt` makes blocks with the same number,
/// parent and body unique
fn beacon_chain_block_with_body(
    block_builder: OwnedBeaconChainBlockBuilder,
    number: u64,
    parent_root: BlockRoot,
    salt: u64,
) -> OwnedBeaconChainBlock {
    block_builder
        .with_header(
            &BlockHeaderPrefix {
                number: BlockNumber::from(number),
                shard_index: ShardIndex::BEACON_CHAIN,
                padding_0: [0; _],
                timestamp: BlockTimestamp::from_millis(salt),
                parent_root,
                mmr_root: Blake3Hash::default(),
            },
            Blake3Hash::default(),
            &consensus_info(),
            &OwnedBlockHeaderConsensusParameters {
                fixed_parameters: BlockHeaderFixedConsensusParameters {
                    solution_range: SolutionRange::from_pieces(1000, (1, 10)),
                    slot_iterations: NonZeroU32::new(256).unwrap(),
                    num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
                },
                super_segment_root: None,
                next_solution_range: None,
                pot_parameters_change: None,
            },
        )
        .unwrap()
        .with_seal(BlockHeaderSeal::Ed25519(&seal()))
        .unwrap()
}

/// Minimal beacon chain block, `salt` makes blocks with the same number and parent unique
pub(crate) fn beacon_chain_block(
    number: u64,
    parent_root: BlockRoot,
    salt: u64,
) -> OwnedBeaconChainBlock {
    beacon_chain_block_with_body(
        OwnedBeaconChainBlock::init([].into_iter(), [].into_iter(), &[]).unwrap(),
        number,
        parent_root,
        salt,
    )
}

/// Segments of an intermediate shard block and of its leaf shard blocks
pub(crate) struct IntermediateShardBlockSegments<'a> {
    pub(crate) shard_index: ShardIndex,
    pub(crate) own_segments: &'a [(LocalSegmentIndex, SegmentRoot)],
    /// Shard indices and own segments of leaf shard blocks, segments can be empty
    pub(crate) leaf_shard_blocks: &'a [(ShardIndex, &'a [(LocalSegmentIndex, SegmentRoot)])],
}

/// Header prefix of a shard block of `shard_index` at `number` on top of `parent_root`, `salt`
/// makes blocks with the same number and parent unique
fn shard_header_prefix(
    shard_index: ShardIndex,
    number: u64,
    parent_root: BlockRoot,
    salt: u64,
) -> BlockHeaderPrefix {
    BlockHeaderPrefix {
        number: BlockNumber::from(number),
        shard_index,
        padding_0: [0; _],
        timestamp: BlockTimestamp::from_millis(salt),
        parent_root,
        mmr_root: Blake3Hash::default(),
    }
}

/// Beacon chain info of shard blocks of tests
const SHARD_BLOCK_BEACON_CHAIN_INFO: BlockHeaderBeaconChainInfo = BlockHeaderBeaconChainInfo {
    number: BlockNumber::ZERO,
    root: BlockRoot::new(Blake3Hash::new([0; _])),
};

/// Minimal block of intermediate shard `shard_index` at `number` on top of `parent_root`, `salt`
/// makes blocks with the same number and parent unique
pub(crate) fn intermediate_shard_block(
    shard_index: ShardIndex,
    number: u64,
    parent_root: BlockRoot,
    salt: u64,
) -> OwnedIntermediateShardBlock {
    OwnedIntermediateShardBlock::init([].into_iter(), [].into_iter())
        .unwrap()
        .with_header(
            &shard_header_prefix(shard_index, number, parent_root, salt),
            Blake3Hash::default(),
            &consensus_info(),
            &SHARD_BLOCK_BEACON_CHAIN_INFO,
        )
        .unwrap()
        .with_seal(BlockHeaderSeal::Ed25519(&seal()))
        .unwrap()
}

/// Minimal block of leaf shard `shard_index` at `number` on top of `parent_root`, `salt` makes
/// blocks with the same number and parent unique
pub(crate) fn leaf_shard_block(
    shard_index: ShardIndex,
    number: u64,
    parent_root: BlockRoot,
    salt: u64,
) -> OwnedLeafShardBlock {
    OwnedLeafShardBlock::init([].into_iter())
        .unwrap()
        .with_header(
            &shard_header_prefix(shard_index, number, parent_root, salt),
            Blake3Hash::default(),
            &consensus_info(),
            &SHARD_BLOCK_BEACON_CHAIN_INFO,
        )
        .unwrap()
        .with_seal(BlockHeaderSeal::Ed25519(&seal()))
        .unwrap()
}

/// Info of an intermediate shard block at `number` with `segments`, whose leaf shard blocks are
/// numbered by their positions
fn intermediate_shard_block_info(
    number: u64,
    segments: &IntermediateShardBlockSegments<'_>,
) -> OwnedIntermediateShardBlockInfo {
    let leaf_shard_block_infos = (0..)
        .zip(segments.leaf_shard_blocks)
        .map(|(leaf_number, &(shard_index, own_segments))| {
            let block = OwnedLeafShardBlock::init(own_segments.iter().copied())
                .unwrap()
                .with_header(
                    &shard_header_prefix(shard_index, leaf_number, BlockRoot::default(), 0),
                    Blake3Hash::default(),
                    &consensus_info(),
                    &SHARD_BLOCK_BEACON_CHAIN_INFO,
                )
                .unwrap()
                .with_seal(BlockHeaderSeal::Ed25519(&seal()))
                .unwrap();

            OwnedLeafShardBlockInfo::from_block(&block.block())
        })
        .collect::<Vec<_>>();
    let block = OwnedIntermediateShardBlock::init(
        segments.own_segments.iter().copied(),
        leaf_shard_block_infos
            .iter()
            .map(|info| info.info().clone()),
    )
    .unwrap()
    .with_header(
        &shard_header_prefix(segments.shard_index, number, BlockRoot::default(), 0),
        Blake3Hash::default(),
        &consensus_info(),
        &SHARD_BLOCK_BEACON_CHAIN_INFO,
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::Ed25519(&seal()))
    .unwrap();

    OwnedIntermediateShardBlockInfo::from_block(&block.block())
}

/// Beacon chain block like [`beacon_chain_block()`] with zero salt, whose body has intermediate
/// shard blocks numbered by their positions with `intermediate_shard_blocks` segments
pub(crate) fn beacon_chain_block_with_shard_segments(
    number: u64,
    parent_root: BlockRoot,
    intermediate_shard_blocks: &[IntermediateShardBlockSegments<'_>],
) -> OwnedBeaconChainBlock {
    let intermediate_shard_block_infos = (0..)
        .zip(intermediate_shard_blocks)
        .map(|(intermediate_number, segments)| {
            intermediate_shard_block_info(intermediate_number, segments)
        })
        .collect::<Vec<_>>();

    beacon_chain_block_with_body(
        OwnedBeaconChainBlock::init(
            [].into_iter(),
            intermediate_shard_block_infos
                .iter()
                .map(|info| info.info().clone()),
            &[],
        )
        .unwrap(),
        number,
        parent_root,
        0,
    )
}

pub(crate) fn genesis_block_builder() -> GenesisBlockBuilderResult<OwnedBeaconChainBlock> {
    GenesisBlockBuilderResult {
        block: beacon_chain_block(0, BlockRoot::default(), 0),
        system_contract_states: [].into_iter().collect(),
    }
}

/// Block confirmation depth of [`database_options()`], small enough to keep chains in tests short
const BLOCK_CONFIRMATION_DEPTH: BlockNumber = BlockNumber::from(5);
/// Max block size of [`database_options()`], larger than most blocks of tests, and small enough for
/// a block storage item of a single page
pub(crate) const MAX_BLOCK_SIZE: u32 = 2816;
/// Upper bound of history size of [`database_options()`], larger than history of tests
pub(crate) const UPPER_BOUND_HISTORY_SIZE: HistorySize =
    HistorySize::new(NonZeroU64::new(256).unwrap());
/// Upper bound of global history size of [`database_options()`], larger than
/// [`UPPER_BOUND_HISTORY_SIZE`], and small enough for the highest local segment indices of shards
/// in a single page
pub(crate) const UPPER_BOUND_GLOBAL_HISTORY_SIZE: HistorySize =
    HistorySize::new(NonZeroU64::new(320).unwrap());
/// Orphaned blocks budget of [`database_options()`], eight blocks of a single page
pub(crate) const ORPHANED_BLOCKS_BUDGET: u64 = 8 * u64::from(OwnedPages::ALIGN);
/// Fake segment size of [`database_options()`], small enough for small storage backends
pub(crate) const SEGMENT_SIZE: NonZeroU64 = NonZeroU64::new(8192).unwrap();
/// The smallest page group size of a database with [`database_options()`]: the page group header,
/// the next page group entry, the storage item of three pages written again with each base block,
/// two pages at the end that such a storage item may not fit into, and a block of a single page
pub(crate) const MIN_PAGE_GROUP_SIZE: NonZeroU32 = NonZeroU32::new(8).unwrap();

/// Chain parameters of databases opened with [`database_options()`]
pub(crate) static CHAIN_PARAMETERS: LazyLock<StorageItemPermanentChainParameters> =
    LazyLock::new(|| StorageItemPermanentChainParameters {
        genesis_root: *genesis_block_builder().block.header.root(),
        block_confirmation_depth: BLOCK_CONFIRMATION_DEPTH,
    });

pub(crate) type DatabaseOptions<StorageBackend = MemoryStorageBackend> =
    ClientDatabaseOptions<fn() -> GenesisBlockBuilderResult<OwnedBeaconChainBlock>, StorageBackend>;

/// Test options for a database on `storage_backend`
pub(crate) fn database_options<StorageBackend>(
    storage_backend: &StorageBackend,
) -> DatabaseOptions<StorageBackend>
where
    StorageBackend: Clone,
{
    ClientDatabaseOptions {
        write_buffer_size: 0,
        block_confirmation_depth: BLOCK_CONFIRMATION_DEPTH,
        shard_confirmation_depth: BlockNumber::from(2),
        retarget_interval: BlockNumber::from(3),
        entropy_injection_interval: BlockNumber::from(2),
        entropy_injection_lookback_depth: NonZeroU8::new(2).unwrap(),
        shard_rotation_interval: BlockNumber::from(2),
        shard_rotation_delay: BlockNumber::from(2),
        retained_segments: NonZeroU64::new(2).unwrap(),
        max_block_size: MAX_BLOCK_SIZE,
        upper_bound_history_size: UPPER_BOUND_HISTORY_SIZE,
        upper_bound_global_history_size: UPPER_BOUND_GLOBAL_HISTORY_SIZE,
        orphaned_blocks_budget: ORPHANED_BLOCKS_BUDGET,
        segment_size: SEGMENT_SIZE,
        soft_confirmation_depth: BlockNumber::from(3),
        max_fork_tips: NonZeroUsize::new(3).unwrap(),
        max_fork_tip_distance: BlockNumber::from(5),
        genesis_block_builder,
        storage_backend: storage_backend.clone(),
    }
}

/// The minimum number of pages of a database with `options` and page groups of `page_group_size`
/// pages, see [`ClientDatabase::min_num_pages()`]
pub(crate) fn min_num_pages(options: &DatabaseOptions<()>, page_group_size: NonZeroU32) -> u32 {
    ClientDatabase::<OwnedBeaconChainBlock, ()>::min_num_pages(options, page_group_size).unwrap()
}

/// Open the database with `options` and return it with its closed shards. Its worker runs together
/// with futures run by [`block_on()`] and with [`run_workers()`].
pub(crate) fn open_database_with_closed_shards(
    options: DatabaseOptions,
) -> Result<(Database, Vec<ShardIndex>), ClientDatabaseError> {
    let OpenedClientDatabase {
        beacon_chain,
        worker,
        closed_shards,
    } = block_on(Database::open(options))?;
    WORKERS.with_borrow_mut(|workers| {
        workers.push(Box::pin(async move {
            if let Err(error) = worker.run().await {
                WORKER_ERROR.set(Some(error));
            }
        }));
    });

    Ok((beacon_chain, closed_shards))
}

/// [`open_database_with_closed_shards()`] without the closed shards
pub(crate) fn open_database_with_options(
    options: DatabaseOptions,
) -> Result<Database, ClientDatabaseError> {
    open_database_with_closed_shards(options).map(|(database, _closed_shards)| database)
}

/// Open the database on `storage_backend` with the test options
pub(crate) fn open_database(storage_backend: &MemoryStorageBackend) -> Database {
    open_database_with_options(database_options(storage_backend)).unwrap()
}

/// Drop the database and open it again on the same storage backend with the same options
pub(crate) fn reopen(database: Database, storage_backend: &MemoryStorageBackend) -> Database {
    let ClientDatabaseInnerOptions {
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
    } = database.inner.options;
    drop(database);

    open_database_with_options(DatabaseOptions {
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
        ..database_options(storage_backend)
    })
    .unwrap()
}

/// Test options of the database instance of intermediate shard `shard_index`
pub(crate) fn intermediate_shard_options(
    shard_index: ShardIndex,
) -> ClientDatabaseShardOptions<
    impl FnOnce() -> GenesisBlockBuilderResult<OwnedIntermediateShardBlock>,
> {
    ClientDatabaseShardOptions {
        max_block_size: MAX_BLOCK_SIZE,
        genesis_block_builder: move || GenesisBlockBuilderResult {
            block: intermediate_shard_block(shard_index, 0, BlockRoot::default(), 0),
            system_contract_states: [].into_iter().collect(),
        },
    }
}

/// Open the database instance of intermediate shard `shard_index` with the test options
pub(crate) fn open_intermediate_shard(
    database: &Database,
    shard_index: ShardIndex,
) -> Result<IntermediateShardDatabase, ClientDatabaseError> {
    block_on(database.open_intermediate_shard(shard_index, intermediate_shard_options(shard_index)))
}

/// Open the database instance of leaf shard `shard_index` with the test options
pub(crate) fn open_leaf_shard(
    database: &IntermediateShardDatabase,
    shard_index: ShardIndex,
) -> Result<LeafShardDatabase, ClientDatabaseError> {
    block_on(database.open_leaf_shard(
        shard_index,
        ClientDatabaseShardOptions {
            max_block_size: MAX_BLOCK_SIZE,
            genesis_block_builder: move || GenesisBlockBuilderResult {
                block: leaf_shard_block(shard_index, 0, BlockRoot::default(), 0),
                system_contract_states: [].into_iter().collect(),
            },
        },
    ))
}

/// Persist a chain of blocks with `numbers` on top of the best block of `database` and return their
/// roots. `build_block` builds each block from its number and the root of its parent.
pub(crate) fn persist_chain_with<Block, BuildBlock>(
    database: &ClientDatabase<Block, MemoryStorageBackend>,
    numbers: RangeInclusive<u64>,
    mut build_block: BuildBlock,
) -> Vec<BlockRoot>
where
    Block: GenericOwnedBlock,
    BuildBlock: FnMut(u64, BlockRoot) -> Block,
{
    let mut parent_root = database.best_root();
    numbers
        .map(|number| {
            parent_root = persist_owned_block(database, build_block(number, parent_root)).unwrap();
            parent_root
        })
        .collect()
}

/// The number of page groups of the minimum size of a database instance of `Block`s with the test
/// options and page groups of `page_group_size` pages
pub(crate) fn num_min_page_groups<Block>(page_group_size: NonZeroU32) -> u32
where
    Block: GenericOwnedBlock,
{
    ClientDatabase::<Block, ()>::min_num_pages(&database_options(&()), page_group_size).unwrap()
        / page_group_size
}

/// Storage backend adapter with the logs of the beacon chain
#[derive(Debug)]
pub(crate) struct AdapterWithLogs {
    pub(crate) adapter: StorageBackendAdapter<MemoryStorageBackend>,
    pub(crate) logs: Logs,
}

impl AdapterWithLogs {
    /// [`StorageBackendAdapter::write_permanent_storage_item()`] with the logs
    pub(crate) async fn write_permanent_storage_item(
        &mut self,
        storage_item: StorageItemPermanent,
    ) -> io::Result<WriteLocation> {
        self.adapter
            .write_permanent_storage_item(&mut self.logs, storage_item)
            .await
    }

    /// [`StorageBackendAdapter::write_temporary_storage_item()`] with the logs
    pub(crate) async fn write_temporary_storage_item(
        &mut self,
        storage_item: StorageItemTemporary,
    ) -> io::Result<WriteLocation> {
        self.adapter
            .write_temporary_storage_item(&mut self.logs, storage_item)
            .await
    }
}

/// Storage backend adapter of the database on `storage_backend`, which must not be open. Writes
/// [`CHAIN_PARAMETERS`] if the database doesn't have chain parameters, like
/// [`ClientDatabase::open()`] does.
pub(crate) fn open_storage_backend_adapter(
    storage_backend: &MemoryStorageBackend,
) -> AdapterWithLogs {
    let mut has_chain_parameters = false;
    let (adapter, logs) = block_on(StorageBackendAdapter::open(
        database_parameters(storage_backend),
        0,
        |storage_item| {
            match storage_item {
                ReplayedStorageItem::Start => {
                    has_chain_parameters = false;
                }
                ReplayedStorageItem::Permanent(StorageItemHandlerArg {
                    storage_item: StorageItemPermanent::ChainParameters(_),
                    page_offset: _,
                    num_pages: _,
                }) => {
                    has_chain_parameters = true;
                }
                ReplayedStorageItem::Permanent(_) | ReplayedStorageItem::Temporary(_) => {}
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();
    let mut storage_backend_adapter = AdapterWithLogs { adapter, logs };
    if !has_chain_parameters {
        block_on(storage_backend_adapter.write_permanent_storage_item(
            StorageItemPermanent::ChainParameters(*CHAIN_PARAMETERS),
        ))
        .unwrap();
    }

    storage_backend_adapter
}

/// Temporary storage item with `segment_headers` and nothing else
pub(crate) fn temporary_segment_headers(
    segment_headers: Vec<SegmentHeader>,
) -> StorageItemTemporary {
    StorageItemTemporary::Segments(StorageItemTemporarySegments {
        segment_headers,
        ..Default::default()
    })
}

/// Write temporary `storage_item` at the end of its log in the database on `storage_backend`, which
/// must not be open, and return its location
pub(crate) fn write_temporary_storage_item(
    storage_backend: &MemoryStorageBackend,
    storage_item: StorageItemTemporary,
) -> io::Result<WriteLocation> {
    block_on(
        open_storage_backend_adapter(storage_backend).write_temporary_storage_item(storage_item),
    )
}

/// Write permanent `storage_item` at the end of its log in the database on `storage_backend`, which
/// must not be open, and commit it with an empty temporary storage item. Returns its location.
pub(crate) fn write_permanent_storage_item(
    storage_backend: &MemoryStorageBackend,
    storage_item: StorageItemPermanent,
) -> io::Result<WriteLocation> {
    let mut storage_backend_adapter = open_storage_backend_adapter(storage_backend);
    let location = block_on(storage_backend_adapter.write_permanent_storage_item(storage_item))?;
    block_on(storage_backend_adapter.write_temporary_storage_item(
        StorageItemTemporary::Segments(StorageItemTemporarySegments::default()),
    ))?;

    Ok(location)
}

/// Database parameters of the database on `storage_backend`
pub(crate) fn database_parameters(storage_backend: &MemoryStorageBackend) -> DatabaseParameters {
    block_on(read_database_parameters(storage_backend)).unwrap()
}

/// Block confirmation depth of `database`
pub(crate) fn block_confirmation_depth(database: &Database) -> u64 {
    u64::from(database.inner.options.block_confirmation_depth)
}

/// Persist `block` and return its root
pub(crate) fn persist_owned_block<Block>(
    database: &ClientDatabase<Block, MemoryStorageBackend>,
    block: Block,
) -> Result<BlockRoot, PersistBlockError>
where
    Block: GenericOwnedBlock,
{
    let block_root = *block.header().root();
    let block_details = BlockDetails {
        mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
        system_contract_states: [].into_iter().collect(),
    };

    block_on(database.persist_block(block, block_details))?;

    Ok(block_root)
}

/// Persist a block built by [`beacon_chain_block()`] and return its root
pub(crate) fn persist_block(
    database: &Database,
    number: u64,
    parent_root: BlockRoot,
    salt: u64,
) -> Result<BlockRoot, PersistBlockError> {
    persist_owned_block(database, beacon_chain_block(number, parent_root, salt))
}

/// Persist a chain of blocks with `numbers` on top of `parent_root`, returns their roots
pub(crate) fn persist_chain(
    database: &Database,
    mut parent_root: BlockRoot,
    numbers: RangeInclusive<u64>,
    salt: u64,
) -> Vec<BlockRoot> {
    numbers
        .map(|number| {
            parent_root = persist_block(database, number, parent_root, salt).unwrap();
            parent_root
        })
        .collect()
}

/// Highest block number of `database` that is persisted while the best block is at `best_number`
pub(crate) fn highest_persisted_number(database: &Database, best_number: u64) -> u64 {
    best_number - u64::from(database.inner.options.soft_confirmation_depth)
}

pub(crate) fn segment_header(local_segment_index: u64) -> SegmentHeader {
    SegmentHeader {
        index: LocalSegmentIndex::from(local_segment_index).into(),
        root: SegmentRoot::from([local_segment_index.to_le_bytes()[0]; _]),
        prev_segment_header_hash: Blake3Hash::default(),
        last_archived_block: LastArchivedBlock {
            number: BlockNumber::from(local_segment_index).into(),
            archived_progress: ArchivedBlockProgress::new_complete(),
        },
    }
}

pub(crate) fn super_segment_header(super_segment_index: u64) -> SuperSegmentHeader {
    SuperSegmentHeader {
        index: SuperSegmentIndex::from(super_segment_index).into(),
        root: SuperSegmentRoot::from([super_segment_index.to_le_bytes()[0]; _]),
        prev_super_segment_header_hash: Blake3Hash::default(),
        max_segment_index: SegmentIndex::from(super_segment_index).into(),
        target_beacon_chain_block_number: BlockNumber::from(super_segment_index).into(),
        num_segments: 1,
    }
}

/// Super segment with header [`super_segment_header()`] that includes segments with specified
/// shard indices and local segment indices
pub(crate) fn super_segment(
    super_segment_index: u64,
    shard_segments: &[(ShardIndex, u64)],
) -> SuperSegment {
    SuperSegment {
        header: super_segment_header(super_segment_index),
        segment_roots: shard_segments
            .iter()
            .zip(0..)
            .map(|(&(shard_index, local_segment_index), segment_position)| {
                ShardSegmentRootWithPosition {
                    shard_index,
                    segment_position: SegmentPosition::from(segment_position),
                    local_segment_index: LocalSegmentIndex::from(local_segment_index),
                    segment_root: SegmentRoot::default(),
                }
            })
            .collect(),
    }
}

/// Storage item with `fields`, written the same way as storage items are written to pages
pub(crate) fn storage_item_with_fields(fields: &[&[u8]]) -> SharedAlignedBuffer<Align16> {
    let mut buffer = OwnedPages::EMPTY;
    let mut writer =
        AppendingFieldsWriter::new(&mut buffer, u32::try_from(fields.len()).unwrap()).unwrap();
    for field in fields {
        writer.write_field(field).unwrap();
    }

    buffer.into_shared().into_start_align()
}
