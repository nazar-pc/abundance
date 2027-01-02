//! Parts of block import that are the same for child shards, which are intermediate and leaf
//! shards.
//!
//! Blocks of a child shard are only valid together with the beacon chain they were produced on. The
//! best chain of the shard is kept valid on the best beacon chain in two places:
//! * right before a block is persisted, `verify_chain_on_best_beacon_chain()` checks it against the
//!   best beacon chain again
//! * when the best beacon chain changes, `find_best_valid_block()` checks blocks that are persisted
//!   already
//!
//! They must exclude each other (see `SharedBlockImport`), so no change of the best beacon chain is
//! missed.

use crate::BlockImportError;
use ab_client_api::ChainInfo;
use ab_client_block_verification::{BlockVerificationError, ChildShardBlockVerification};
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use tracing::{debug, info};

/// Errors of importing a block of a child shard
#[derive(Debug, thiserror::Error)]
pub enum ChildShardBlockImportError {
    /// Block verification error
    #[error("Block verification error: {error}")]
    VerificationError {
        /// Block verification error
        #[from]
        error: BlockVerificationError,
    },
    /// An ancestor of the block is not valid on the best beacon chain
    #[error(
        "Ancestor {block_number} ({block_root}) is not valid on the best beacon chain: {error}"
    )]
    InvalidAncestor {
        /// Block number of the ancestor
        block_number: BlockNumber,
        /// Block root of the ancestor
        block_root: BlockRoot,
        /// Block verification error
        error: BlockVerificationError,
    },
}

impl From<ChildShardBlockImportError> for BlockImportError {
    #[inline(always)]
    fn from(error: ChildShardBlockImportError) -> Self {
        Self::Custom {
            error: error.into(),
        }
    }
}

/// Check that the block with `header` and its ancestors are valid on the best beacon chain
pub(crate) fn verify_chain_on_best_beacon_chain<Block, CI, BV>(
    chain_info: &CI,
    block_verification: &BV,
    parent_header: &Block::Header,
    header: &Block::Header,
) -> Result<(), BlockImportError>
where
    Block: GenericOwnedBlock,
    CI: ChainInfo<Block>,
    BV: ChildShardBlockVerification<Block>,
{
    block_verification
        .verify_on_best_beacon_chain(parent_header.header(), header.header())
        .map_err(ChildShardBlockImportError::from)?;

    // Usually the parent is the best block of the shard, whose chain is kept valid (see
    // `find_best_valid_block()`), and nothing is left to check.
    //
    // Otherwise, the block extends a fork that the node may have found invalid. The block being
    // valid doesn't mean that its ancestors are valid too. For example, when the beacon chain
    // switches to a fork with fewer blocks before the slot of the parent, the block that the parent
    // references may be too recent for it, but not for this block, which has a later slot. Nodes
    // that sync later check each block on its own and reject the parent with everything after it.
    // So all blocks are checked, from the parent down to the block where the fork starts.
    let best_root = chain_info.best_root();
    let is_on_best_chain = |header: &Block::Header| {
        chain_info
            .ancestor_header(header.header().prefix.number, &best_root)
            .is_some_and(|best_chain_header| *best_chain_header.root() == *header.root())
    };
    let mut ancestor_header = parent_header.clone();
    while !is_on_best_chain(&ancestor_header) {
        let parent_root = ancestor_header.header().prefix.parent_root;
        // Forks that can't become a part of the best chain anymore are removed
        let parent_header =
            chain_info
                .header(&parent_root)
                .ok_or(BlockImportError::UnknownParentBlock {
                    block_root: parent_root,
                })?;
        block_verification
            .verify_on_best_beacon_chain(parent_header.header(), ancestor_header.header())
            .map_err(|error| ChildShardBlockImportError::InvalidAncestor {
                block_number: ancestor_header.header().prefix.number,
                block_root: *ancestor_header.root(),
                error,
            })?;

        ancestor_header = parent_header;
    }

    Ok(())
}

/// Find the highest block that is valid on the best beacon chain together with its ancestors.
///
/// The best block stays the same if it is valid and there is nothing higher, `None` is returned
/// then. What is left of the best chain is preferred over forks of the same height.
///
/// Blocks are checked down to the first one that is final, deeper ones can't be replaced anymore.
pub(crate) fn find_best_valid_block<Block, CI, BV>(
    chain_info: &CI,
    block_verification: &BV,
    block_confirmation_depth: BlockNumber,
) -> Option<BlockRoot>
where
    Block: GenericOwnedBlock,
    CI: ChainInfo<Block>,
    BV: ChildShardBlockVerification<Block>,
{
    let block_number = |header: &Block::Header| header.header().prefix.number;
    let best_header = chain_info.best_header();
    let fork_tip_headers = chain_info.fork_tip_headers();
    let final_block_number = fork_tip_headers
        .iter()
        .map(block_number)
        .max()
        .unwrap_or_else(|| block_number(&best_header))
        .saturating_sub(block_confirmation_depth - BlockNumber::ONE);

    let mut new_best_header = find_last_valid_block(
        chain_info,
        block_verification,
        final_block_number,
        best_header.clone(),
    );
    for fork_tip_header in fork_tip_headers {
        if block_number(&fork_tip_header) <= block_number(&new_best_header) {
            continue;
        }

        let last_valid_header = find_last_valid_block(
            chain_info,
            block_verification,
            final_block_number,
            fork_tip_header,
        );
        if block_number(&last_valid_header) > block_number(&new_best_header) {
            new_best_header = last_valid_header;
        }
    }

    let root = *new_best_header.root();
    if root == *best_header.root() {
        return None;
    }
    info!(
        number = %block_number(&new_best_header),
        %root,
        previous_number = %block_number(&best_header),
        previous_root = %*best_header.root(),
        "Best block changed with the best beacon chain"
    );

    Some(root)
}

/// Find the last block before the first invalid one on the chain that ends with the block with
/// `header`, checking blocks down to `final_block_number`
fn find_last_valid_block<Block, CI, BV>(
    chain_info: &CI,
    block_verification: &BV,
    final_block_number: BlockNumber,
    mut header: Block::Header,
) -> Block::Header
where
    Block: GenericOwnedBlock,
    CI: ChainInfo<Block>,
    BV: ChildShardBlockVerification<Block>,
{
    let mut last_valid_header = header.clone();
    // A block may be invalid even if all blocks after it are valid, so all of them are checked. The
    // first block of the shard has no parent and is always valid.
    while header.header().prefix.number >= final_block_number
        && let Some(parent_header) = chain_info.header(&header.header().prefix.parent_root)
    {
        if let Err(error) =
            block_verification.verify_on_best_beacon_chain(parent_header.header(), header.header())
        {
            debug!(
                number = %header.header().prefix.number,
                root = %*header.root(),
                %error,
                "Block is not valid on the best beacon chain"
            );
            last_valid_header = parent_header.clone();
        }

        header = parent_header;
    }

    last_valid_header
}
