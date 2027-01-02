//! Parts of block import that are the same for all shard kinds

use crate::importing_blocks::{
    ImportingBlockHandle, ImportingBlocks, ImportingChain, ParentBlockImportStatus,
};
use crate::{BlockImportError, BlockImportedNotification};
use ab_client_api::{
    BlockDetails, BlockOrigin, ChainInfoWrite, ContractSlotState, SetBestBlockError,
};
use ab_client_consensus_common::BlockImportingNotification;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::hashes::Blake3Hash;
use async_lock::Mutex as AsyncMutex;
use futures::channel::mpsc;
use futures::prelude::*;
use tracing::{info, warn};
use triomphe::Arc;

/// Block import that was started with [`SharedBlockImport::start()`]
pub(crate) struct StartedBlockImport<BlockHeader>
where
    BlockHeader: GenericOwnedBlockHeader,
{
    pub(crate) parent_header: BlockHeader,
    /// Root of the MMR with the parent block
    pub(crate) parent_block_mmr_root: Blake3Hash,
    pub(crate) parent_block_import_status: ParentBlockImportStatus<BlockHeader>,
    /// The block stays in importing blocks for as long as the handle exists
    pub(crate) importing_handle: ImportingBlockHandle<BlockHeader>,
}

/// Steps of block import that are the same for all shard kinds, in the order of its methods
#[derive(Debug)]
pub(crate) struct SharedBlockImport<Block, CI>
where
    Block: GenericOwnedBlock,
{
    pub(crate) chain_info: CI,
    importing_blocks: ImportingBlocks<Block::Header>,
    block_importing_notification_sender: mpsc::Sender<BlockImportingNotification>,
    block_import_notification_sender: AsyncMutex<mpsc::Sender<BlockImportedNotification<Block>>>,
}

impl<Block, CI> SharedBlockImport<Block, CI>
where
    Block: GenericOwnedBlock,
    CI: ChainInfoWrite<Block>,
{
    pub(crate) fn new(
        chain_info: CI,
        block_importing_notification_sender: mpsc::Sender<BlockImportingNotification>,
        block_import_notification_sender: mpsc::Sender<BlockImportedNotification<Block>>,
    ) -> Self {
        Self {
            chain_info,
            importing_blocks: ImportingBlocks::new(),
            block_importing_notification_sender,
            block_import_notification_sender: AsyncMutex::new(block_import_notification_sender),
        }
    }

    /// The chain including blocks that are being imported
    pub(crate) fn importing_chain(&self) -> ImportingChain<'_, Block, CI> {
        ImportingChain {
            chain_info: &self.chain_info,
            importing_blocks: &self.importing_blocks,
        }
    }

    /// Add the block with `header` to importing blocks, so blocks on top of it can be queued too.
    ///
    /// The parent must be either persisted or being imported.
    pub(crate) fn start(
        &self,
        header: &Block::Header,
    ) -> Result<StartedBlockImport<Block::Header>, BlockImportError> {
        let parent_root = &header.header().prefix.parent_root;

        let (parent_header, parent_block_mmr, parent_block_import_status) =
            if let Some((parent_header, parent_block_details)) =
                self.chain_info.header_with_details(parent_root)
            {
                (
                    parent_header,
                    parent_block_details.mmr_with_block,
                    ParentBlockImportStatus::Imported {
                        system_contract_states: parent_block_details.system_contract_states,
                    },
                )
            } else if let Some(importing_entry) = self.importing_blocks.get(parent_root) {
                (
                    importing_entry.header().clone(),
                    Arc::clone(importing_entry.mmr()),
                    ParentBlockImportStatus::Importing {
                        entry: importing_entry,
                    },
                )
            } else {
                return Err(BlockImportError::UnknownParentBlock {
                    block_root: *parent_root,
                });
            };

        let parent_block_mmr_root = Blake3Hash::from(
            parent_block_mmr
                .root()
                .ok_or(BlockImportError::ParentBlockMmrInvalid)?,
        );
        let mut block_mmr = *parent_block_mmr;

        if !block_mmr.add_leaf(&header.root()) {
            return Err(BlockImportError::CantExtendMmr);
        }

        let importing_handle = self
            .importing_blocks
            .insert(header.clone(), Arc::new(block_mmr))
            .ok_or(BlockImportError::AlreadyImporting)?;

        if self.chain_info.header(&header.root()).is_some() {
            return Err(BlockImportError::AlreadyImported);
        }

        Ok(StartedBlockImport {
            parent_header,
            parent_block_mmr_root,
            parent_block_import_status,
            importing_handle,
        })
    }

    /// Notify about the block that is about to be persisted and wait until everyone is ready for it
    pub(crate) async fn notify_importing(&self, block_number: BlockNumber) {
        let (acknowledgement_sender, mut acknowledgement_receiver) = mpsc::channel(0);
        if let Err(error) = self
            .block_importing_notification_sender
            .clone()
            .send(BlockImportingNotification {
                block_number,
                acknowledgement_sender,
            })
            .await
        {
            warn!(%error, "Failed to send block importing notification");
        }

        while acknowledgement_receiver.next().await.is_some() {
            // Wait for all the acknowledgements to arrive
        }
    }

    /// Persist the block and notify about it.
    ///
    /// `final_check` is called right before that. The best block doesn't change in between, neither
    /// by another block nor by [`Self::update_best_block()`].
    pub(crate) async fn persist<FinalCheck>(
        &self,
        block: Block,
        origin: &BlockOrigin,
        importing_handle: ImportingBlockHandle<Block::Header>,
        system_contract_states: Arc<[ContractSlotState]>,
        final_check: FinalCheck,
    ) -> Result<(), BlockImportError>
    where
        FinalCheck: FnOnce() -> Result<(), BlockImportError>,
    {
        let number = block.header().header().prefix.number;
        let root = *block.header().root();

        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not care about fields"
        )]
        let log_block_import = match origin {
            BlockOrigin::LocalBlockBuilder { .. } => true,
            BlockOrigin::Sync => false,
            BlockOrigin::Broadcast => true,
        };

        // Blocks are imported concurrently, the lock ensures notifications are sent in the same
        // order as blocks are persisted
        let mut block_import_notification_sender =
            self.block_import_notification_sender.lock().await;

        final_check()?;

        let persisted_block_info = self
            .chain_info
            .persist_block(
                block.clone(),
                BlockDetails {
                    mmr_with_block: Arc::clone(importing_handle.mmr()),
                    system_contract_states: Arc::clone(&system_contract_states),
                },
            )
            .await?;

        importing_handle.set_success(system_contract_states);

        if let Err(error) = block_import_notification_sender
            .send(BlockImportedNotification {
                block,
                is_new_best: persisted_block_info.is_new_best,
            })
            .await
        {
            warn!(
                %error,
                block_number = %number,
                block_root = %root,
                "Failed to send block import notification"
            );
        }

        if log_block_import {
            info!(
                %number,
                %root,
                "🏆 Imported block",
            );
        }

        Ok(())
    }
    /// Make the block that `find_best_block` returns the best one, if any.
    ///
    /// No block is persisted in the meantime, see [`Self::persist()`].
    pub(crate) async fn update_best_block<FindBestBlock>(
        &self,
        find_best_block: FindBestBlock,
    ) -> Result<(), SetBestBlockError>
    where
        FindBestBlock: FnOnce() -> Option<BlockRoot>,
    {
        let _block_import_notification_sender = self.block_import_notification_sender.lock().await;

        if let Some(block_root) = find_best_block() {
            self.chain_info.set_best_block(&block_root).await?;
        }

        Ok(())
    }
}
