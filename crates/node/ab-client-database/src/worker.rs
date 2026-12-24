//! Worker of [`ClientDatabase`], see the crate documentation
//!
//! [`ClientDatabase`]: crate::ClientDatabase

use crate::ClientDatabaseError;
use crate::page_group::PagedHeader;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::state::State;
use crate::state::block_tree::BeaconChainBlockDetails;
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::{Logs, StorageBackendAdapter, WriteLocation};
use ab_client_api::BlockDetails;
use ab_core_primitives::block::body::owned::GenericOwnedBlockBody;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{
    GenericOwnedBlock, OwnedBeaconChainBlock, OwnedIntermediateShardBlock, OwnedLeafShardBlock,
};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use ab_core_primitives::shard::ShardIndex;
use async_lock::RwLock as AsyncRwLock;
use std::task::Poll;
use std::{future, io};
use tokio::sync::{mpsc, oneshot};
use triomphe::Arc;

/// Block to be written by the worker
#[derive(Debug)]
pub(crate) struct BlockToWrite {
    root: BlockRoot,
    number: BlockNumber,
    storage_item: StorageItemTemporaryBlock,
    /// The number of pages of orphaned blocks that writing it adds, counted in the temporary page
    /// group it is written into (see the block lifecycle in [`ClientDatabaseOptions`]). It can be
    /// larger than the block's own storage item, since an earlier, larger block at the same height
    /// may be the orphaned one.
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(crate) num_orphaned_pages: u32,
}

impl BlockToWrite {
    /// Block to write with the best block number at the time of the write, see
    /// [`StorageItemTemporaryBlock::best_number`]
    pub(crate) fn new<Block>(
        block: &Block,
        block_details: &BlockDetails,
        beacon_chain_block_details: Option<&BeaconChainBlockDetails>,
        best_number: BlockNumber,
    ) -> Self
    where
        Block: GenericOwnedBlock,
    {
        let header = block.header();

        Self {
            root: *header.root(),
            number: header.header().prefix.number,
            storage_item: StorageItemTemporaryBlock {
                best_number,
                header: header.buffer().clone(),
                body: block.body().buffer().clone(),
                mmr_with_block: Arc::clone(&block_details.mmr_with_block),
                new_shard_segments_bits: beacon_chain_block_details
                    .map_or_default(BeaconChainBlockDetails::new_shard_segments_bits),
                system_contract_states: Arc::clone(&block_details.system_contract_states),
            },
            num_orphaned_pages: 0,
        }
    }

    /// The number of pages of the storage item, `None` if it is too large to be written
    pub(crate) fn num_pages(&self) -> Option<u32> {
        self.storage_item.num_pages()
    }
}

/// Base block to set once what freeing would lose is written again
#[derive(Debug)]
pub(crate) struct NewBase {
    /// The highest local segment indices of shards, segment headers and super segment headers to
    /// write again, see [`State::new_base()`]
    pub(crate) segments: StorageItemTemporarySegments,
    /// Page offset of the base block
    pub(crate) page_offset: u32,
}

/// Task that a database instance sends to the worker over its channel.
///
/// A task that writes holds the storage items of a single database method call. The worker writes
/// them in the order its variant documents. Its `scheduled_sender` is notified once all writes of
/// the task are submitted.
#[derive(Debug)]
pub(crate) enum Task {
    /// The new base block with the storage item to write again first, then blocks from older to
    /// newer
    Blocks {
        maybe_new_base: Option<NewBase>,
        blocks: Vec<BlockToWrite>,
        scheduled_sender: oneshot::Sender<()>,
    },
    /// New segment headers or new super segments. Full pages of segment headers are written first,
    /// then full pages of super segment headers, then the rest as one storage item.
    Segments {
        /// The highest local segment indices of shards that changed, empty if none changed
        shard_max_local_segment_indices: Vec<ShardMaxLocalSegmentIndex>,
        /// Segment headers from the first one that isn't in a full page yet, including new ones.
        /// Empty without new segment headers.
        segment_headers: Vec<SegmentHeader>,
        /// Super segment headers from the first one that isn't in a full page yet, including new
        /// ones. Empty without new super segments.
        super_segment_headers: Vec<SuperSegmentHeader>,
        scheduled_sender: oneshot::Sender<()>,
    },
    /// Open the database instance of `shard_index`, a child shard of the sender.
    /// `num_min_page_groups` is the number of page groups of the minimum size of the new instance.
    ///
    /// The worker checks that the shard can be opened (see the crate documentation). Then it takes
    /// the page groups of the closed logs of the shard and replies with their indices, or it
    /// replies with the error. The new instance receives its tasks with `task_receiver`.
    OpenShard {
        shard_index: ShardIndex,
        num_min_page_groups: u32,
        task_receiver: mpsc::Receiver<Task>,
        reply_sender: oneshot::Sender<Result<Vec<u32>, ClientDatabaseError>>,
    },
    /// The first task of an instance that is opened: attach `maybe_logs` and `state` to it.
    ///
    /// `maybe_logs` are the logs replayed from the page groups taken for the instance, `None` if
    /// nothing was replayed. Taken page groups that are not on the logs become plain free page
    /// groups. Without logs, empty logs start in two free page groups. The caller doesn't wait for
    /// this task: every later task of the instance comes after it in the channel.
    Attach {
        maybe_logs: Option<Logs>,
        state: InstanceState,
    },
}

/// Block whose write was submitted, but may not have finished yet
#[derive(Debug)]
struct BlockInFlight {
    root: BlockRoot,
    number: BlockNumber,
    write_location: WriteLocation,
}

/// Subtract `num_freed_orphaned_pages` from `state`. Then mark blocks of `blocks_in_flight` whose
/// writes finished as persisted in `state` and remove them.
async fn update_state_after_writes<Block, StorageBackend>(
    state: &AsyncRwLock<State<Block>>,
    num_freed_orphaned_pages: u64,
    blocks_in_flight: &mut Vec<BlockInFlight>,
    storage_backend_adapter: &StorageBackendAdapter<StorageBackend>,
    block_confirmation_depth: BlockNumber,
) where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    let mut state = state.write().await;
    state.subtract_freed_orphaned_pages(num_freed_orphaned_pages);
    blocks_in_flight.retain(|block_in_flight| {
        if storage_backend_adapter.is_write_in_flight(block_in_flight.write_location) {
            return true;
        }

        state.persist_written_block(
            &block_in_flight.root,
            block_in_flight.number,
            block_in_flight.write_location,
            block_confirmation_depth,
        );
        false
    });
}

/// State in memory of a database instance, by the kind of its shard
#[derive(Debug)]
pub(crate) enum InstanceState {
    BeaconChain(Arc<AsyncRwLock<State<OwnedBeaconChainBlock>>>),
    IntermediateShard(Arc<AsyncRwLock<State<OwnedIntermediateShardBlock>>>),
    LeafShard(Arc<AsyncRwLock<State<OwnedLeafShardBlock>>>),
}

/// Database instance of a shard, whose tasks the worker handles
#[derive(Debug)]
struct Instance {
    shard_index: ShardIndex,
    task_receiver: mpsc::Receiver<Task>,
    /// The number of page groups of the minimum size of the database instance
    num_min_page_groups: u32,
    kind: InstanceKind,
}

impl Instance {
    /// The number of page groups the instance claims: the page groups of its minimum size, or the
    /// page groups it holds if there are more
    fn claim(&self) -> u32 {
        let num_page_groups = match &self.kind {
            InstanceKind::Opening { taken_page_groups } => taken_page_groups.len(),
            InstanceKind::Open(open_instance) => open_instance.logs.num_page_groups(),
        };
        let num_page_groups = u32::try_from(num_page_groups)
            .expect("Page groups are distinct and their indices fit into `u32`; qed");

        self.num_min_page_groups.max(num_page_groups)
    }

    /// Page groups taken for the instance while it is opening, `None` once it is open
    fn taken_page_groups(&self) -> Option<&[u32]> {
        match &self.kind {
            InstanceKind::Opening { taken_page_groups } => Some(taken_page_groups),
            InstanceKind::Open(_open_instance) => None,
        }
    }

    /// The instance once it is open, `None` while it is opening
    fn open_mut(&mut self) -> Option<&mut OpenInstance> {
        match &mut self.kind {
            InstanceKind::Opening {
                taken_page_groups: _,
            } => None,
            InstanceKind::Open(open_instance) => Some(open_instance),
        }
    }
}

/// Whether a database instance is opening or open
#[derive(Debug)]
enum InstanceKind {
    /// The caller replays the page groups taken for the instance, see [`Task::Attach`]
    Opening {
        taken_page_groups: Vec<u32>,
    },
    Open(OpenInstance),
}

/// Database instance that is open
#[derive(Debug)]
struct OpenInstance {
    state: InstanceState,
    logs: Logs,
    /// Blocks whose writes were submitted and that are not persisted yet
    blocks_in_flight: Vec<BlockInFlight>,
}

impl OpenInstance {
    /// Mark blocks whose writes finished as persisted, and report orphaned blocks in freed
    /// temporary page groups
    async fn persist_written_blocks<StorageBackend>(
        &mut self,
        storage_backend_adapter: &StorageBackendAdapter<StorageBackend>,
        block_confirmation_depth: BlockNumber,
    ) where
        StorageBackend: ClientDatabaseStorageBackend,
    {
        let num_freed_orphaned_pages = self.logs.take_num_freed_orphaned_pages();
        if num_freed_orphaned_pages == 0
            && self.blocks_in_flight.iter().all(|block_in_flight| {
                storage_backend_adapter.is_write_in_flight(block_in_flight.write_location)
            })
        {
            // Nothing to report, so the state lock isn't taken
            return;
        }

        match &self.state {
            InstanceState::BeaconChain(state) => {
                update_state_after_writes(
                    state,
                    num_freed_orphaned_pages,
                    &mut self.blocks_in_flight,
                    storage_backend_adapter,
                    block_confirmation_depth,
                )
                .await;
            }
            InstanceState::IntermediateShard(state) => {
                update_state_after_writes(
                    state,
                    num_freed_orphaned_pages,
                    &mut self.blocks_in_flight,
                    storage_backend_adapter,
                    block_confirmation_depth,
                )
                .await;
            }
            InstanceState::LeafShard(state) => {
                update_state_after_writes(
                    state,
                    num_freed_orphaned_pages,
                    &mut self.blocks_in_flight,
                    storage_backend_adapter,
                    block_confirmation_depth,
                )
                .await;
            }
        }
    }
}

/// What the worker waited for between tasks
enum Event {
    WritesFinished,
    Task { instance_index: usize, task: Task },
    ChannelClosed { instance_index: usize },
}

/// Error for [`ClientDatabaseWorker::run()`]
#[derive(Debug, thiserror::Error)]
pub enum ClientDatabaseWorkerError {
    /// Storage item write error
    #[error("Storage item write error: {error}")]
    StorageItemWriteError {
        /// Low-level error
        error: io::Error,
    },
}

/// Worker that writes for all database instances on one storage backend. [`ClientDatabase::open()`]
/// returns it.
///
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open
#[derive(Debug)]
#[must_use = "Nothing is written to the database unless its worker is running"]
pub struct ClientDatabaseWorker<StorageBackend> {
    storage_backend_adapter: StorageBackendAdapter<StorageBackend>,
    block_confirmation_depth: BlockNumber,
    instances: Vec<Instance>,
    /// Index of the instance whose channel is polled first. It follows the instance of the last
    /// task, so instances take turns.
    next_instance_index: usize,
}

impl<StorageBackend> ClientDatabaseWorker<StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Worker with one instance, the beacon chain. `state` is its state in memory. Its tasks arrive
    /// on `task_receiver` and are written to `logs`. `num_min_page_groups` is the number of page
    /// groups of its minimum size.
    pub(crate) fn new(
        storage_backend_adapter: StorageBackendAdapter<StorageBackend>,
        block_confirmation_depth: BlockNumber,
        state: InstanceState,
        logs: Logs,
        task_receiver: mpsc::Receiver<Task>,
        num_min_page_groups: u32,
    ) -> Self {
        Self {
            storage_backend_adapter,
            block_confirmation_depth,
            instances: vec![Instance {
                shard_index: ShardIndex::BEACON_CHAIN,
                task_receiver,
                num_min_page_groups,
                kind: InstanceKind::Open(OpenInstance {
                    state,
                    logs,
                    blocks_in_flight: Vec::new(),
                }),
            }],
            next_instance_index: 0,
        }
    }

    /// Run the worker until all database instances are closed and everything sent to it is
    /// written, or until a write fails
    pub async fn run(mut self) -> Result<(), ClientDatabaseWorkerError> {
        self.write_tasks()
            .await
            .map_err(|error| ClientDatabaseWorkerError::StorageItemWriteError { error })
    }

    async fn write_tasks(&mut self) -> io::Result<()> {
        while !self.instances.is_empty() {
            // Writes that finish between tasks are noticed right away, so blocks are persisted
            // without waiting for the next task
            let event = future::poll_fn(|cx| {
                if let Poll::Ready(result) = self.storage_backend_adapter.poll_finished_writes(cx) {
                    return Poll::Ready(result.map(|()| Event::WritesFinished));
                }

                let num_instances = self.instances.len();
                for offset in 0..num_instances {
                    let instance_index = (self.next_instance_index + offset) % num_instances;
                    if let Poll::Ready(maybe_task) =
                        self.instances[instance_index].task_receiver.poll_recv(cx)
                    {
                        return Poll::Ready(Ok(match maybe_task {
                            Some(task) => Event::Task {
                                instance_index,
                                task,
                            },
                            None => Event::ChannelClosed { instance_index },
                        }));
                    }
                }

                Poll::Pending
            })
            .await?;

            match event {
                Event::WritesFinished => {
                    self.persist_written_blocks().await;
                }
                Event::Task {
                    instance_index,
                    task,
                } => {
                    self.next_instance_index = instance_index + 1;
                    match task {
                        Task::Blocks {
                            maybe_new_base,
                            blocks,
                            scheduled_sender,
                        } => {
                            self.write_blocks(
                                instance_index,
                                maybe_new_base,
                                blocks,
                                scheduled_sender,
                            )
                            .await?;
                        }
                        Task::Segments {
                            shard_max_local_segment_indices,
                            segment_headers,
                            super_segment_headers,
                            scheduled_sender,
                        } => {
                            self.write_segments(
                                instance_index,
                                shard_max_local_segment_indices,
                                segment_headers,
                                super_segment_headers,
                                scheduled_sender,
                            )
                            .await?;
                        }
                        Task::OpenShard {
                            shard_index,
                            num_min_page_groups,
                            task_receiver,
                            reply_sender,
                        } => {
                            self.open_shard(
                                shard_index,
                                num_min_page_groups,
                                task_receiver,
                                reply_sender,
                            )
                            .await?;
                        }
                        Task::Attach { maybe_logs, state } => {
                            self.attach(instance_index, maybe_logs, state).await?;
                        }
                    }
                }
                Event::ChannelClosed { instance_index } => {
                    // Blocks that weren't sent yet are not written, so restarts don't add to the
                    // size of the database (see the crate documentation)
                    self.close_instance(instance_index);
                }
            }
        }

        self.storage_backend_adapter.finish_writes().await
    }

    /// Open the instance of `shard_index`, see [`Task::OpenShard`]
    async fn open_shard(
        &mut self,
        shard_index: ShardIndex,
        num_min_page_groups: u32,
        task_receiver: mpsc::Receiver<Task>,
        reply_sender: oneshot::Sender<Result<Vec<u32>, ClientDatabaseError>>,
    ) -> io::Result<()> {
        // A shard whose last handle was dropped before is closed first, so it can be opened again
        self.settle_closed_instances().await?;
        if let Err(error) = self.check_can_open(shard_index, num_min_page_groups) {
            // The caller may have stopped waiting
            let _: Result<(), _> = reply_sender.send(Err(error));
            return Ok(());
        }

        let taken_page_groups = self
            .storage_backend_adapter
            .take_closed_page_groups(shard_index)
            .await?;
        self.instances.push(Instance {
            shard_index,
            task_receiver,
            num_min_page_groups,
            kind: InstanceKind::Opening {
                taken_page_groups: taken_page_groups.clone(),
            },
        });
        // If the caller stopped waiting, the channel of the instance is closed, and closing the
        // instance returns the taken page groups
        let _: Result<(), _> = reply_sender.send(Ok(taken_page_groups));

        Ok(())
    }

    /// Check that `shard_index` is not open and that its claim fits next to the claims of other
    /// instances. `num_min_page_groups` is the number of page groups of its minimum size.
    fn check_can_open(
        &self,
        shard_index: ShardIndex,
        num_min_page_groups: u32,
    ) -> Result<(), ClientDatabaseError> {
        if self
            .instances
            .iter()
            .any(|instance| instance.shard_index == shard_index)
        {
            return Err(ClientDatabaseError::ShardAlreadyOpen { shard_index });
        }

        let num_page_groups = self.storage_backend_adapter.num_page_groups();
        let num_claimed_page_groups = self
            .instances
            .iter()
            .map(Instance::claim)
            .fold(0, u32::saturating_add);
        // The shard takes the page groups of its closed logs, which may be more than its minimum
        // size
        let num_shard_page_groups = num_min_page_groups.max(
            self.storage_backend_adapter
                .num_closed_page_groups(shard_index),
        );
        if num_claimed_page_groups.saturating_add(num_shard_page_groups) > num_page_groups {
            return Err(ClientDatabaseError::InsufficientCapacity {
                num_page_groups,
                num_claimed_page_groups,
                num_shard_page_groups,
            });
        }

        Ok(())
    }

    /// Attach `maybe_logs` and `state` to the instance at `instance_index`, see [`Task::Attach`]
    async fn attach(
        &mut self,
        instance_index: usize,
        maybe_logs: Option<Logs>,
        state: InstanceState,
    ) -> io::Result<()> {
        let instance = &self.instances[instance_index];
        let shard_index = instance.shard_index;
        let taken_page_groups = instance
            .taken_page_groups()
            .expect(
                "`open_child()` sends `Task::Attach` first, before the instance has a handle; qed",
            )
            .to_vec();
        let logs = if let Some(logs) = maybe_logs {
            let page_groups_of_logs = logs.page_group_indices().collect::<Vec<_>>();
            let page_groups_off_logs = taken_page_groups
                .into_iter()
                .filter(|page_group_index| !page_groups_of_logs.contains(page_group_index))
                .collect::<Vec<_>>();
            self.storage_backend_adapter
                .free_first(&page_groups_off_logs);
            logs
        } else {
            self.storage_backend_adapter.free_first(&taken_page_groups);
            self.storage_backend_adapter.start_logs(shard_index).await?
        };

        self.instances[instance_index].kind = InstanceKind::Open(OpenInstance {
            state,
            logs,
            blocks_in_flight: Vec::new(),
        });

        Ok(())
    }

    /// Write the tasks left in closed channels and close their instances
    async fn settle_closed_instances(&mut self) -> io::Result<()> {
        let mut instance_index = 0;
        while let Some(instance) = self.instances.get(instance_index) {
            if !instance.task_receiver.is_closed() {
                instance_index += 1;
                continue;
            }

            while let Ok(task) = self.instances[instance_index].task_receiver.try_recv() {
                match task {
                    Task::Blocks {
                        maybe_new_base,
                        blocks,
                        scheduled_sender,
                    } => {
                        self.write_blocks(instance_index, maybe_new_base, blocks, scheduled_sender)
                            .await?;
                    }
                    Task::Segments {
                        shard_max_local_segment_indices,
                        segment_headers,
                        super_segment_headers,
                        scheduled_sender,
                    } => {
                        self.write_segments(
                            instance_index,
                            shard_max_local_segment_indices,
                            segment_headers,
                            super_segment_headers,
                            scheduled_sender,
                        )
                        .await?;
                    }
                    Task::Attach { maybe_logs, state } => {
                        self.attach(instance_index, maybe_logs, state).await?;
                    }
                    // The channel is closed, so no handle is left to wait for the reply
                    Task::OpenShard {
                        shard_index: _,
                        num_min_page_groups: _,
                        task_receiver: _,
                        reply_sender: _,
                    } => {}
                }
            }
            self.close_instance(instance_index);
        }

        Ok(())
    }

    /// Close the instance at `instance_index`, whose channel is closed and empty. Its page groups
    /// go to the back of the free page groups, tagged with its shard.
    ///
    /// Page groups of the beacon chain are not freed: it closes when the node stops, and its first
    /// page group holds the page group header that defines the database.
    fn close_instance(&mut self, instance_index: usize) {
        let Instance {
            shard_index,
            task_receiver: _,
            num_min_page_groups: _,
            kind,
        } = self.instances.swap_remove(instance_index);
        match kind {
            InstanceKind::Opening { taken_page_groups } => {
                self.storage_backend_adapter
                    .free_closed_logs(shard_index, taken_page_groups);
            }
            InstanceKind::Open(open_instance) => {
                if shard_index != ShardIndex::BEACON_CHAIN {
                    self.storage_backend_adapter
                        .free_closed_logs(shard_index, open_instance.logs.page_group_indices());
                }
            }
        }
    }

    /// Write `maybe_new_base` and `blocks` of the instance at `instance_index`, see
    /// [`Task::Blocks`]
    async fn write_blocks(
        &mut self,
        instance_index: usize,
        maybe_new_base: Option<NewBase>,
        blocks: Vec<BlockToWrite>,
        scheduled_sender: oneshot::Sender<()>,
    ) -> io::Result<()> {
        let storage_backend_adapter = &mut self.storage_backend_adapter;
        let instance = self.instances[instance_index]
            .open_mut()
            .expect("Only an instance that is open has handles that send write tasks; qed");
        let logs = &mut instance.logs;

        if let Some(NewBase {
            segments,
            page_offset,
        }) = maybe_new_base
        {
            if !segments.is_empty() {
                storage_backend_adapter
                    .write_temporary_storage_item(logs, StorageItemTemporary::Segments(segments))
                    .await?;
            }
            logs.set_base(page_offset);
        }

        for block in blocks {
            let BlockToWrite {
                root,
                number,
                storage_item,
                num_orphaned_pages,
            } = block;

            let write_location = storage_backend_adapter
                .write_temporary_storage_item(logs, StorageItemTemporary::Block(storage_item))
                .await?;
            logs.add_orphaned_pages(num_orphaned_pages);
            instance.blocks_in_flight.push(BlockInFlight {
                root,
                number,
                write_location,
            });
        }

        self.notify_scheduled(scheduled_sender).await;

        Ok(())
    }

    /// Write `shard_max_local_segment_indices`, `segment_headers` and `super_segment_headers` of
    /// the instance at `instance_index`, see [`Task::Segments`]
    async fn write_segments(
        &mut self,
        instance_index: usize,
        shard_max_local_segment_indices: Vec<ShardMaxLocalSegmentIndex>,
        segment_headers: Vec<SegmentHeader>,
        super_segment_headers: Vec<SuperSegmentHeader>,
        scheduled_sender: oneshot::Sender<()>,
    ) -> io::Result<()> {
        let storage_backend_adapter = &mut self.storage_backend_adapter;
        let logs = &mut self.instances[instance_index]
            .open_mut()
            .expect("Only an instance that is open has handles that send write tasks; qed")
            .logs;

        let segment_headers_after_pages =
            write_header_pages(storage_backend_adapter, logs, &segment_headers).await?;
        let super_segment_headers_after_pages =
            write_header_pages(storage_backend_adapter, logs, &super_segment_headers).await?;
        // The rest is one storage item, unless it is empty. The next temporary storage item commits
        // the pages written above.
        let segments = StorageItemTemporarySegments {
            shard_max_local_segment_indices,
            segment_headers: segment_headers_after_pages.to_vec(),
            super_segment_headers: super_segment_headers_after_pages.to_vec(),
        };
        if !segments.is_empty() {
            storage_backend_adapter
                .write_temporary_storage_item(logs, StorageItemTemporary::Segments(segments))
                .await?;
        }

        self.notify_scheduled(scheduled_sender).await;

        Ok(())
    }

    /// Mark blocks whose writes finished as persisted, then notify the sender of a task that all
    /// writes of the task are submitted
    async fn notify_scheduled(&mut self, scheduled_sender: oneshot::Sender<()>) {
        // Writes of blocks may have finished while the task waited for writes to finish, without
        // write buffer entries all of them did. Orphaned blocks in temporary page groups the task
        // freed are reported here too.
        self.persist_written_blocks().await;

        // The sender may have stopped waiting
        let _: Result<(), ()> = scheduled_sender.send(());
    }

    /// Mark blocks of all instances whose writes finished as persisted, and report orphaned blocks
    /// in freed temporary page groups
    async fn persist_written_blocks(&mut self) {
        for instance in self.instances.iter_mut().filter_map(Instance::open_mut) {
            instance
                .persist_written_blocks(
                    &self.storage_backend_adapter,
                    self.block_confirmation_depth,
                )
                .await;
        }
    }
}

/// Write full pages of segment headers or super segment headers that start at a page boundary to
/// permanent page groups of `logs`.
///
/// Each storage item takes the rest of the permanent page group, or fewer pages if fewer are left.
/// So no page is left unused at the end of a permanent page group. Returns the headers after the
/// last full page. The next temporary storage item commits the pages.
async fn write_header_pages<'a, Header, StorageBackend>(
    storage_backend_adapter: &mut StorageBackendAdapter<StorageBackend>,
    logs: &mut Logs,
    headers: &'a [Header],
) -> io::Result<&'a [Header]>
where
    Header: PagedHeader,
    StorageBackend: ClientDatabaseStorageBackend,
{
    let num_headers_per_page = usize::from(StorageItemSlice::<Header>::NUM_ENTRIES_PER_PAGE);
    let (mut headers_in_pages, headers_after_pages) =
        headers.split_at(headers.len() - headers.len() % num_headers_per_page);
    while !headers_in_pages.is_empty() {
        let num_pages = usize::try_from(storage_backend_adapter.num_permanent_pages_left(logs))
            .expect("`u32` always fits into `usize`; qed");
        let (storage_item_headers, rest) = headers_in_pages
            .split_at((num_pages * num_headers_per_page).min(headers_in_pages.len()));
        storage_backend_adapter
            .write_permanent_storage_item(
                logs,
                Header::permanent_storage_item(StorageItemSlice {
                    entries: storage_item_headers.to_vec(),
                }),
            )
            .await?;
        headers_in_pages = rest;
    }

    Ok(headers_after_pages)
}
