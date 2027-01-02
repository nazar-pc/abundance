pub mod beacon_chain;
pub mod child_shard;
mod importing_blocks;
pub mod intermediate_shard;
mod shared;
#[cfg(test)]
mod test_utils;

use ab_client_api::{BlockOrigin, PersistBlockError};
use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::hashes::Blake3Hash;

/// Error for [`BlockImport`]
#[derive(Debug, thiserror::Error)]
pub enum BlockImportError {
    /// Already importing
    #[error("Already importing")]
    AlreadyImporting,
    /// Already imported
    #[error("Already imported")]
    AlreadyImported,
    /// Unknown parent block
    #[error("Unknown parent block: {block_root}")]
    UnknownParentBlock {
        /// Block root that was not found
        block_root: BlockRoot,
    },
    /// Invalid parent MMR; this is an implementation bug and must never happen
    #[error("Invalid parent MMR; this is an implementation bug and must never happen")]
    ParentBlockMmrInvalid,
    /// Can't extend MMR, too many blocks; this is an implementation bug and must never happen
    #[error(
        "Can't extend MMR, too many blocks; this is an implementation bug and must never happen"
    )]
    CantExtendMmr,
    /// Parent block import failed
    #[error("Parent block import failed")]
    ParentBlockImportFailed,
    /// Invalid state root
    #[error("Invalid state root: expected {expected}, actual {actual}")]
    InvalidStateRoot {
        expected: Blake3Hash,
        actual: Blake3Hash,
    },
    /// Block persisting error
    #[error("Block persisting error: {error}")]
    PersistBlockError {
        /// Block persisting error
        #[from]
        error: PersistBlockError,
    },
    /// Custom import error
    #[error("Custom import error: {error}")]
    Custom {
        /// Custom block import error
        #[from]
        error: anyhow::Error,
    },
}

/// Notification about a successfully imported block
#[derive(Debug, Clone)]
pub struct BlockImportedNotification<Block> {
    /// Imported block
    pub block: Block,
    /// Whether the block became the new best block on import.
    ///
    /// Notifications are sent in the same order as blocks are persisted, so the most recent
    /// notification with this flag set corresponds to the current best block. The exception are
    /// intermediate and leaf shards, where the best block also changes with the beacon chain, see
    /// [`IntermediateShardBlockImport::update_best_block()`].
    ///
    /// [`IntermediateShardBlockImport::update_best_block()`]: intermediate_shard::IntermediateShardBlockImport::update_best_block
    pub is_new_best: bool,
}

/// Block import interface
pub trait BlockImport<Block>: Send + Sync {
    /// Import provided block.
    ///
    /// Parent block must either be imported already or at least queued for import. Block import is
    /// immediately added to the queue, but actual import may not happen unless the returned future
    /// is polled.
    fn import(
        &self,
        // TODO: Some way to attack state storage items
        block: Block,
        origin: BlockOrigin,
    ) -> Result<impl Future<Output = Result<(), BlockImportError>> + Send, BlockImportError>;
}
