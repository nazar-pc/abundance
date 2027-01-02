use crate::shared::{SharedBlockImport, StartedBlockImport};
use crate::{BlockImport, BlockImportError, BlockImportedNotification};
use ab_client_api::{BeaconChainInfoWrite, BlockOrigin, PersistSuperSegmentsError};
use ab_client_block_verification::{BlockVerification, BlockVerificationError};
use ab_client_consensus_common::BlockImportingNotification;
use ab_client_consensus_common::state::GlobalState;
use ab_core_primitives::block::header::owned::OwnedBeaconChainHeader;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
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
                &self.shared.importing_chain(),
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
            .persist(
                block,
                &origin,
                importing_handle,
                system_contract_states,
                || Ok(()),
            )
            .await
    }
}
