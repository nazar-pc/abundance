//! Worker of [`ClientDatabase`], see the crate documentation
//!
//! [`ClientDatabase`]: crate::ClientDatabase

use crate::page_group::PagedHeader;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::state::State;
use crate::storage_backend::ClientDatabaseStorageBackend;
use crate::storage_backend_adapter::{StorageBackendAdapter, WriteLocation};
use ab_client_api::BlockDetails;
use ab_core_primitives::block::body::owned::GenericOwnedBlockBody;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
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

/// Base block to set once the storage items that freeing would lose are written again
#[derive(Debug)]
pub(crate) struct NewBase {
    /// The highest local segment indices of shards to write again, may be empty
    pub(crate) shard_max_local_segment_indices: Vec<ShardMaxLocalSegmentIndex>,
    /// Segment headers after the last page, may be empty
    pub(crate) segment_headers: Vec<SegmentHeader>,
    /// Super segment headers after the last page, may be empty
    pub(crate) super_segment_headers: Vec<SuperSegmentHeader>,
    /// Page offset of the base block
    pub(crate) page_offset: u32,
}

/// Storage items of a single database method call, which are written in this order.
///
/// `scheduled_sender` is notified once all writes of the task are submitted.
#[derive(Debug)]
pub(crate) enum Task {
    /// The new base block with storage items to write again first, then blocks from older to newer
    Blocks {
        maybe_new_base: Option<NewBase>,
        blocks: Vec<BlockToWrite>,
        scheduled_sender: oneshot::Sender<()>,
    },
    /// New segment headers
    SegmentHeaders {
        /// Segment headers from the first one that isn't in a full page yet, including new ones
        segment_headers: Vec<SegmentHeader>,
        scheduled_sender: oneshot::Sender<()>,
    },
    /// New super segments
    SuperSegments {
        /// The highest local segment indices of shards that changed, which are written in front of
        /// super segment headers
        shard_max_local_segment_indices: Option<Vec<ShardMaxLocalSegmentIndex>>,
        /// Super segment headers from the first one that isn't in a full page yet, including new
        /// ones
        super_segment_headers: Vec<SuperSegmentHeader>,
        scheduled_sender: oneshot::Sender<()>,
    },
}

/// Block whose write was submitted, but may not have finished yet
#[derive(Debug)]
struct BlockInFlight {
    root: BlockRoot,
    number: BlockNumber,
    write_location: WriteLocation,
}

/// What the worker waited for between tasks
enum Event {
    WritesFinished,
    Task(Task),
    ChannelClosed,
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

/// Worker that writes everything [`ClientDatabase`] persists, returned by
/// [`ClientDatabase::open()`]
///
/// [`ClientDatabase`]: crate::ClientDatabase
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open
#[derive(Debug)]
#[must_use = "Nothing is written to the database unless its worker is running"]
pub struct ClientDatabaseWorker<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
{
    state: Arc<AsyncRwLock<State<Block>>>,
    block_confirmation_depth: BlockNumber,
    storage_backend_adapter: StorageBackendAdapter<StorageBackend>,
    task_receiver: mpsc::Receiver<Task>,
    /// Blocks whose writes were submitted and that are not persisted yet
    blocks_in_flight: Vec<BlockInFlight>,
}

impl<Block, StorageBackend> ClientDatabaseWorker<Block, StorageBackend>
where
    Block: GenericOwnedBlock,
    StorageBackend: ClientDatabaseStorageBackend,
{
    pub(crate) fn new(
        state: Arc<AsyncRwLock<State<Block>>>,
        block_confirmation_depth: BlockNumber,
        storage_backend_adapter: StorageBackendAdapter<StorageBackend>,
        task_receiver: mpsc::Receiver<Task>,
    ) -> Self {
        Self {
            state,
            block_confirmation_depth,
            storage_backend_adapter,
            task_receiver,
            blocks_in_flight: Vec::new(),
        }
    }

    /// Run the worker until all database handles are dropped and everything sent to it is written,
    /// or until a write fails
    pub async fn run(mut self) -> Result<(), ClientDatabaseWorkerError> {
        self.write_tasks()
            .await
            .map_err(|error| ClientDatabaseWorkerError::StorageItemWriteError { error })
    }

    async fn write_tasks(&mut self) -> io::Result<()> {
        loop {
            // Writes that finish between tasks are noticed right away, so blocks are persisted
            // without waiting for the next task
            let event = future::poll_fn(|cx| {
                if let Poll::Ready(result) = self.storage_backend_adapter.poll_finished_writes(cx) {
                    return Poll::Ready(result.map(|()| Event::WritesFinished));
                }

                self.task_receiver
                    .poll_recv(cx)
                    .map(|maybe_task| Ok(maybe_task.map_or(Event::ChannelClosed, Event::Task)))
            })
            .await?;

            match event {
                Event::WritesFinished => {
                    self.persist_written_blocks().await;
                }
                Event::Task(task) => {
                    self.write_task(task).await?;
                }
                Event::ChannelClosed => {
                    // Blocks that weren't sent yet are not written, so restarts don't add to the
                    // size of the database (see the crate documentation)
                    break;
                }
            }
        }

        self.storage_backend_adapter.finish_writes().await
    }

    /// Write storage items of `task` and notify its sender once all of them are submitted
    async fn write_task(&mut self, task: Task) -> io::Result<()> {
        let scheduled_sender = match task {
            Task::Blocks {
                maybe_new_base,
                blocks,
                scheduled_sender,
            } => {
                if let Some(NewBase {
                    shard_max_local_segment_indices,
                    segment_headers,
                    super_segment_headers,
                    page_offset,
                }) = maybe_new_base
                {
                    if !shard_max_local_segment_indices.is_empty() {
                        self.storage_backend_adapter
                            .write_temporary_storage_item(
                                StorageItemTemporary::ShardMaxLocalSegmentIndices(
                                    StorageItemSlice {
                                        entries: shard_max_local_segment_indices,
                                    },
                                ),
                            )
                            .await?;
                    }
                    write_headers(&mut self.storage_backend_adapter, &segment_headers).await?;
                    write_headers(&mut self.storage_backend_adapter, &super_segment_headers)
                        .await?;
                    self.storage_backend_adapter.set_base(page_offset);
                }

                for block in blocks {
                    let BlockToWrite {
                        root,
                        number,
                        storage_item,
                        num_orphaned_pages,
                    } = block;

                    let write_location = self
                        .storage_backend_adapter
                        .write_temporary_storage_item(StorageItemTemporary::Block(storage_item))
                        .await?;
                    self.storage_backend_adapter
                        .add_orphaned_pages(num_orphaned_pages);
                    self.blocks_in_flight.push(BlockInFlight {
                        root,
                        number,
                        write_location,
                    });
                }

                scheduled_sender
            }
            Task::SegmentHeaders {
                segment_headers,
                scheduled_sender,
            } => {
                write_headers(&mut self.storage_backend_adapter, &segment_headers).await?;

                scheduled_sender
            }
            Task::SuperSegments {
                shard_max_local_segment_indices,
                super_segment_headers,
                scheduled_sender,
            } => {
                // Written before super segment headers, so after a crash in between the map can
                // only be ahead for a super segment that will be persisted again when its block is
                // imported again. Pages of super segment headers are committed by a temporary
                // storage item after this one, so they are not replayed without it.
                // TODO: Every storage item takes at least a page, so combining small storage items
                //  like this one and the one with super segment headers into a single write would
                //  reduce write amplification, either as a storage item with more contents or as
                //  storage items nested in a single one, which could also hold next page group
                //  entries
                if let Some(entries) = shard_max_local_segment_indices {
                    self.storage_backend_adapter
                        .write_temporary_storage_item(
                            StorageItemTemporary::ShardMaxLocalSegmentIndices(StorageItemSlice {
                                entries,
                            }),
                        )
                        .await?;
                }

                write_headers(&mut self.storage_backend_adapter, &super_segment_headers).await?;

                scheduled_sender
            }
        };

        // Writes of blocks may have finished while the task waited for writes to finish, without
        // write buffer entries all of them did. Orphaned blocks in temporary page groups the task
        // freed are reported here too.
        self.persist_written_blocks().await;

        // The sender may have stopped waiting
        let _: Result<(), ()> = scheduled_sender.send(());

        Ok(())
    }

    /// Mark blocks whose writes finished as persisted, and report orphaned blocks in freed
    /// temporary page groups
    async fn persist_written_blocks(&mut self) {
        let num_freed_orphaned_pages = self.storage_backend_adapter.take_num_freed_orphaned_pages();
        if num_freed_orphaned_pages == 0
            && self.blocks_in_flight.iter().all(|block_in_flight| {
                self.storage_backend_adapter
                    .is_write_in_flight(block_in_flight.write_location)
            })
        {
            return;
        }

        let storage_backend_adapter = &self.storage_backend_adapter;
        let mut state = self.state.write().await;
        state.subtract_freed_orphaned_pages(num_freed_orphaned_pages);
        self.blocks_in_flight.retain(|block_in_flight| {
            if storage_backend_adapter.is_write_in_flight(block_in_flight.write_location) {
                return true;
            }

            state.persist_written_block(
                &block_in_flight.root,
                block_in_flight.number,
                block_in_flight.write_location,
                self.block_confirmation_depth,
            );
            false
        });
    }
}

/// Write segment headers or super segment headers that start at a page boundary: full pages to
/// permanent page groups, the rest, if there is any, to temporary page groups
async fn write_headers<Header, StorageBackend>(
    storage_backend_adapter: &mut StorageBackendAdapter<StorageBackend>,
    headers: &[Header],
) -> io::Result<()>
where
    Header: PagedHeader,
    StorageBackend: ClientDatabaseStorageBackend,
{
    let mut pages = headers.chunks_exact(usize::from(
        StorageItemSlice::<Header>::NUM_ENTRIES_PER_PAGE,
    ));
    for page in pages.by_ref() {
        storage_backend_adapter
            .write_permanent_storage_item(Header::permanent_storage_item(StorageItemSlice {
                entries: page.to_vec(),
            }))
            .await?;
    }

    let headers_after_pages = pages.remainder();
    if !headers_after_pages.is_empty() {
        storage_backend_adapter
            .write_temporary_storage_item(Header::temporary_storage_item(StorageItemSlice {
                entries: headers_after_pages.to_vec(),
            }))
            .await?;
    }

    Ok(())
}
