#[cfg(test)]
mod tests;

use crate::child_shard::{
    ChildShardBlockImportError, find_best_valid_block, verify_chain_on_best_beacon_chain,
};
use crate::shared::{SharedBlockImport, StartedBlockImport};
use crate::{BlockImport, BlockImportError, BlockImportedNotification};
use ab_client_api::{BlockOrigin, ChainInfoWrite, SetBestBlockError};
use ab_client_block_verification::ChildShardBlockVerification;
use ab_client_consensus_common::BlockImportingNotification;
use ab_client_consensus_common::state::GlobalState;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::header::owned::OwnedIntermediateShardHeader;
use ab_core_primitives::block::owned::OwnedIntermediateShardBlock;
use futures::channel::mpsc;
use futures::prelude::*;
use send_future::SendFuture;

/// Block import of an intermediate shard.
///
/// Besides what import of beacon chain blocks does, it keeps the best chain of the shard valid on
/// the best beacon chain, see [`Self::update_best_block()`].
#[derive(Debug)]
pub struct IntermediateShardBlockImport<CI, BV> {
    shared: SharedBlockImport<OwnedIntermediateShardBlock, CI>,
    block_verification: BV,
    /// The value of `ConsensusConstants::block_confirmation_depth`
    block_confirmation_depth: BlockNumber,
}

impl<CI, BV> BlockImport<OwnedIntermediateShardBlock> for IntermediateShardBlockImport<CI, BV>
where
    CI: ChainInfoWrite<OwnedIntermediateShardBlock>,
    BV: ChildShardBlockVerification<OwnedIntermediateShardBlock>,
{
    fn import(
        &self,
        block: OwnedIntermediateShardBlock,
        origin: BlockOrigin,
    ) -> Result<impl Future<Output = Result<(), BlockImportError>> + Send, BlockImportError> {
        let started_import = self.shared.start(&block.header)?;

        Ok(self.finish_import(block, origin, started_import))
    }
}

impl<CI, BV> IntermediateShardBlockImport<CI, BV>
where
    CI: ChainInfoWrite<OwnedIntermediateShardBlock>,
    BV: ChildShardBlockVerification<OwnedIntermediateShardBlock>,
{
    /// Create a new instance.
    ///
    /// [`Self::update_best_block()`] must be called before blocks are imported.
    #[inline(always)]
    pub fn new(
        chain_info: CI,
        block_verification: BV,
        block_confirmation_depth: BlockNumber,
        block_importing_notification_sender: mpsc::Sender<BlockImportingNotification>,
        block_import_notification_sender: mpsc::Sender<
            BlockImportedNotification<OwnedIntermediateShardBlock>,
        >,
    ) -> Self {
        Self {
            shared: SharedBlockImport::new(
                chain_info,
                block_importing_notification_sender,
                block_import_notification_sender,
            ),
            block_verification,
            block_confirmation_depth,
        }
    }

    /// Make the highest block that is valid on the best beacon chain the best one, which can be a
    /// lower block than before or a block on a fork.
    ///
    /// Must be called every time the best beacon chain block changes, and when the shard is opened,
    /// since the beacon chain may have changed since it was closed. Proof of time of blocks from
    /// the last final one on must be verified already, like for
    /// [`BlockVerification::verify_concurrent()`].
    ///
    /// Returns an error if a final block is not valid anymore, the shard can't continue from a
    /// block before it.
    ///
    /// [`BlockVerification::verify_concurrent()`]: ab_client_block_verification::BlockVerification::verify_concurrent
    pub async fn update_best_block(&self) -> Result<(), SetBestBlockError> {
        self.shared
            .update_best_block(|| {
                find_best_valid_block(
                    &self.shared.chain_info,
                    &self.block_verification,
                    self.block_confirmation_depth,
                )
            })
            .await
    }

    async fn finish_import(
        &self,
        block: OwnedIntermediateShardBlock,
        origin: BlockOrigin,
        started_import: StartedBlockImport<OwnedIntermediateShardHeader>,
    ) -> Result<(), BlockImportError> {
        let StartedBlockImport {
            parent_header,
            parent_block_mmr_root,
            parent_block_import_status,
            importing_handle,
        } = started_import;

        // TODO: `.send()` is a hack for compiler bug, see:
        //  https://github.com/rust-lang/rust/issues/100013#issuecomment-2210995259
        self.block_verification
            .verify_concurrent(
                parent_header.header(),
                &parent_block_mmr_root,
                &block,
                &origin,
                &self.shared.importing_chain(),
            )
            .send()
            .await
            .map_err(ChildShardBlockImportError::from)?;

        let Some(system_contract_states) = parent_block_import_status.wait().await else {
            return Err(BlockImportError::ParentBlockImportFailed);
        };

        // TODO: `.send()` is a hack for compiler bug, see:
        //  https://github.com/rust-lang/rust/issues/100013#issuecomment-2210995259
        self.block_verification
            .verify_sequential(parent_header.header(), &block, &origin)
            .send()
            .await
            .map_err(ChildShardBlockImportError::from)?;

        let header = block.header.header();
        let global_state = GlobalState::new(&system_contract_states);

        // TODO: Execute block

        let state_root = global_state.root();

        if header.result.state_root != state_root {
            return Err(BlockImportError::InvalidStateRoot {
                expected: state_root,
                actual: header.result.state_root,
            });
        }

        let system_contract_states = global_state.to_system_contract_states();

        self.shared.notify_importing(header.prefix.number).await;

        let header = block.header.clone();
        self.shared
            .persist(
                block,
                &origin,
                importing_handle,
                system_contract_states,
                || {
                    verify_chain_on_best_beacon_chain(
                        &self.shared.chain_info,
                        &self.block_verification,
                        &parent_header,
                        &header,
                    )
                },
            )
            .await
    }
}
