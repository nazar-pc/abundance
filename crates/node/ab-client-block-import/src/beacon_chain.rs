#[cfg(test)]
mod tests;

use crate::importing_blocks::ImportingBlocks;
use crate::shared::{SharedBlockImport, StartedBlockImport};
use crate::{BlockImport, BlockImportError, BlockImportedNotification};
use ab_client_api::{BeaconChainInfoWrite, BlockOrigin, ChainInfo, PersistSuperSegmentsError};
use ab_client_block_verification::{BlockVerification, BlockVerificationError};
use ab_client_consensus_common::BlockImportingNotification;
use ab_client_consensus_common::consensus_parameters::{
    DeriveConsensusParametersChainInfo, DeriveConsensusParametersConsensusInfo,
    ShardMembershipEntropySourceChainInfo,
};
use ab_client_consensus_common::state::GlobalState;
use ab_core_primitives::block::header::owned::OwnedBeaconChainHeader;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::pot::PotOutput;
use ab_core_primitives::segments::SuperSegment;
use ab_proof_of_space::Table;
use async_lock::Mutex as AsyncMutex;
use futures::channel::mpsc;
use futures::prelude::*;
use send_future::SendFuture;
use std::marker::PhantomData;
use std::slice;
use tracing::warn;

/// Errors for [`BeaconChainBlockImport`]
#[derive(Debug, thiserror::Error)]
pub enum BeaconChainBlockImportError {
    /// Block verification error
    #[error("Block verification error: {error}")]
    VerificationError {
        /// Block verification error
        #[from]
        error: BlockVerificationError,
    },
    /// Failed to persist a new super segment
    #[error("Failed to persist a new super segment: {error}")]
    PersistSuperSegments {
        /// Low-level error
        #[from]
        error: PersistSuperSegmentsError,
    },
}

impl From<BeaconChainBlockImportError> for BlockImportError {
    #[inline(always)]
    fn from(error: BeaconChainBlockImportError) -> Self {
        Self::Custom {
            error: error.into(),
        }
    }
}

/// A custom wrapper that will query chain info from either already persisted blocks or blocks that
/// are currently queued for import
#[derive(Debug)]
struct VerificationChainInfo<'a, CI> {
    chain_info: &'a CI,
    importing_blocks: &'a ImportingBlocks<OwnedBeaconChainHeader>,
}

impl<CI> DeriveConsensusParametersChainInfo for VerificationChainInfo<'_, CI>
where
    CI: ChainInfo<OwnedBeaconChainBlock>,
{
    fn ancestor_header_consensus_info(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<DeriveConsensusParametersConsensusInfo> {
        let header = self.ancestor_header(ancestor_block_number, descendant_block_root)?;

        Some(DeriveConsensusParametersConsensusInfo::from_header(
            header.header(),
        ))
    }
}

impl<CI> ShardMembershipEntropySourceChainInfo for VerificationChainInfo<'_, CI>
where
    CI: ChainInfo<OwnedBeaconChainBlock>,
{
    fn ancestor_header_proof_of_time(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<PotOutput> {
        let header = self.ancestor_header(ancestor_block_number, descendant_block_root)?;

        Some(header.header().consensus_info.proof_of_time)
    }
}

impl<CI> VerificationChainInfo<'_, CI>
where
    CI: ChainInfo<OwnedBeaconChainBlock>,
{
    /// Like [`ChainInfo::ancestor_header()`], but the chain may end with blocks that are being
    /// imported.
    ///
    /// Block numbers of blocks being imported aren't verified yet. On a chain where one of them is
    /// invalid, the result may not match the description of [`ChainInfo::ancestor_header()`], which
    /// only changes the error that verification of that chain fails with.
    fn ancestor_header(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<OwnedBeaconChainHeader> {
        // The descendant is usually already in the database, so this is the shortest path to the
        // ancestor
        if let Some(header) = self
            .chain_info
            .ancestor_header(ancestor_block_number, descendant_block_root)
        {
            return Some(header);
        }

        // Walk down the blocks that are being imported, it ends because block roots are hashes of
        // headers, so parent roots can't form a cycle
        let mut block_root = *descendant_block_root;
        while let Some(importing_entry) = self.importing_blocks.get(&block_root) {
            let header = importing_entry.header().header();

            if header.prefix.number == ancestor_block_number {
                return Some(importing_entry.header().clone());
            }

            block_root = header.prefix.parent_root;
        }

        // Blocks are removed from importing blocks once they are persisted or their import failed,
        // so the block where the walk stopped is either in the database or unknown. This finds
        // ancestors below the blocks being imported and blocks persisted since the first query.
        self.chain_info
            .ancestor_header(ancestor_block_number, &block_root)
    }
}

#[derive(Debug)]
pub struct BeaconChainBlockImport<PosTable, CI, BV> {
    shared: SharedBlockImport<OwnedBeaconChainBlock, CI>,
    block_verification: BV,
    super_segments_sender: AsyncMutex<mpsc::Sender<SuperSegment>>,
    _pos_table: PhantomData<PosTable>,
}

impl<PosTable, CI, BV> BlockImport<OwnedBeaconChainBlock>
    for BeaconChainBlockImport<PosTable, CI, BV>
where
    PosTable: Table,
    CI: BeaconChainInfoWrite,
    BV: BlockVerification<OwnedBeaconChainBlock, Option<SuperSegment>>,
{
    fn import(
        &self,
        block: OwnedBeaconChainBlock,
        origin: BlockOrigin,
    ) -> Result<impl Future<Output = Result<(), BlockImportError>> + Send, BlockImportError> {
        let started_import = self.shared.start(&block.header)?;

        Ok(self.finish_import(block, origin, started_import))
    }
}

impl<PosTable, CI, BV> BeaconChainBlockImport<PosTable, CI, BV>
where
    PosTable: Table,
    CI: BeaconChainInfoWrite,
    BV: BlockVerification<OwnedBeaconChainBlock, Option<SuperSegment>>,
{
    /// Create a new instance
    #[inline(always)]
    pub fn new(
        chain_info: CI,
        block_verification: BV,
        block_importing_notification_sender: mpsc::Sender<BlockImportingNotification>,
        super_segments_sender: mpsc::Sender<SuperSegment>,
        block_import_notification_sender: mpsc::Sender<
            BlockImportedNotification<OwnedBeaconChainBlock>,
        >,
    ) -> Self {
        Self {
            shared: SharedBlockImport::new(
                chain_info,
                block_importing_notification_sender,
                block_import_notification_sender,
            ),
            block_verification,
            super_segments_sender: AsyncMutex::new(super_segments_sender),
            _pos_table: PhantomData,
        }
    }

    async fn finish_import(
        &self,
        block: OwnedBeaconChainBlock,
        origin: BlockOrigin,
        started_import: StartedBlockImport<OwnedBeaconChainHeader>,
    ) -> Result<(), BlockImportError> {
        let StartedBlockImport {
            parent_header,
            parent_block_mmr_root,
            parent_block_import_status,
            importing_handle,
        } = started_import;
        let parent_header = parent_header.header();

        // TODO: `.send()` is a hack for compiler bug, see:
        //  https://github.com/rust-lang/rust/issues/100013#issuecomment-2210995259
        self.block_verification
            .verify_concurrent(
                parent_header,
                &parent_block_mmr_root,
                &block,
                &origin,
                &VerificationChainInfo {
                    chain_info: &self.shared.chain_info,
                    importing_blocks: &self.shared.importing_blocks,
                },
            )
            .send()
            .await
            .map_err(BeaconChainBlockImportError::from)?;

        let Some(system_contract_states) = parent_block_import_status.wait().await else {
            return Err(BlockImportError::ParentBlockImportFailed);
        };

        // TODO: `.send()` is a hack for compiler bug, see:
        //  https://github.com/rust-lang/rust/issues/100013#issuecomment-2210995259
        let maybe_super_segment = self
            .block_verification
            .verify_sequential(parent_header, &block, &origin)
            .send()
            .await
            .map_err(BeaconChainBlockImportError::from)?;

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

        if let Some(super_segment) = maybe_super_segment {
            let mut super_segment_sender = self.super_segments_sender.lock().await;
            if self
                .shared
                .chain_info
                .persist_super_segments(slice::from_ref(&super_segment))
                .await
                .map_err(|error| BeaconChainBlockImportError::PersistSuperSegments { error })?
                && let Err(error) = super_segment_sender.send(super_segment).await
            {
                warn!(%error, "Failed to send a super segment notification");
            }
        }

        self.shared
            .persist(block, &origin, importing_handle, system_contract_states)
            .await
    }
}
