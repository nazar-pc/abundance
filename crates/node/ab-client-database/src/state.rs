//! In-memory state of the database, all of its updates go through [`State`]

pub(crate) mod block_tree;
pub(crate) mod replay;
mod segments;

use crate::ClientDatabaseInnerOptions;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::state::block_tree::{BlockTree, FullBlock};
use crate::state::segments::{
    SegmentHeadersCache, ShardMaxLocalSegmentIndices, SuperSegmentHeadersCache,
};
use crate::storage_backend::OwnedPages;
use crate::storage_backend_adapter::WriteLocation;
use crate::worker::{BlockToWrite, NewBase};
use ab_client_api::{
    BlockDetails, PersistBlockError, PersistSegmentHeadersError, PersistSuperSegmentsError,
    SetBestBlockError,
};
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot, GenericBlock};
use ab_core_primitives::segments::{SegmentHeader, SuperSegment, SuperSegmentHeader};

/// Storage items to write for new super segments
#[derive(Debug)]
pub(crate) struct SuperSegmentsToWrite {
    /// The highest local segment indices of shards that changed, empty if none changed
    pub(crate) shard_max_local_segment_indices: Vec<ShardMaxLocalSegmentIndex>,
    /// Super segment headers from the first one that isn't in a full page yet, including new ones
    pub(crate) super_segment_headers: Vec<SuperSegmentHeader>,
}

/// In-memory state of the database, shared by [`ClientDatabase`] and its worker under a lock
///
/// [`ClientDatabase`]: crate::ClientDatabase
#[derive(Debug)]
pub(crate) struct State<Block>
where
    Block: GenericOwnedBlock,
{
    pub(crate) mut(self) block_tree: BlockTree<Block>,
    pub(crate) mut(self) segment_headers_cache: SegmentHeadersCache,
    pub(crate) mut(self) super_segment_headers_cache: SuperSegmentHeadersCache,
    pub(crate) mut(self) shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
    /// The number of pages in a page group
    page_group_size: u32,
    /// Page group of the base block last sent to the worker. After opening, the page group of the
    /// base block recorded in the accepted temporary page group header, `None` if it records none.
    maybe_base_page_group_index: Option<u32>,
    /// Block offset from which blocks were written with the last new best block, see
    /// [`Self::insert_new_best_block()`]
    last_writing_depth: BlockNumber,
    /// The number of pages of orphaned blocks in temporary page groups of the log or sent to the
    /// worker to be written there. Freed temporary page groups are subtracted once the worker
    /// reports them.
    pub(crate) mut(self) num_orphaned_pages: u64,
}

impl<Block> State<Block>
where
    Block: GenericOwnedBlock,
{
    /// Replace all blocks with `block`, see [`BlockTree::insert_first_block()`]
    pub(crate) fn insert_first_block(&mut self, block: Block, block_details: BlockDetails) {
        self.block_tree.insert_first_block(block, block_details);
    }

    /// Insert `block` above the highest block as the new best block, see
    /// [`BlockTree::insert_new_best_block()`].
    ///
    /// Drops blocks below the retention horizon. Returns the base block if it moved to another page
    /// group (see [`Self::new_base()`]) and blocks to write (see the block lifecycle in
    /// [`ClientDatabaseOptions`]).
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(crate) fn insert_new_best_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(Option<NewBase>, Vec<BlockToWrite>), PersistBlockError> {
        let block_number = block.header().header().prefix.number;
        self.block_tree
            .insert_new_best_block(block, block_details, options)?;

        // Saturates far beyond any budget
        let num_orphaned_pages = self.num_orphaned_pages.saturating_add(
            self.block_tree
                .num_orphaned_pages_to_write(options.soft_confirmation_depth),
        );
        // Saturates at `u64::MAX` bytes, far beyond any budget
        let writing_depth = if num_orphaned_pages.saturating_mul(u64::from(OwnedPages::ALIGN))
            <= options.orphaned_blocks_budget
        {
            options.soft_confirmation_depth
        } else {
            options.block_confirmation_depth
        };

        // The retention horizon also holds when a crash leaves the best block of the reopened
        // database up to `reopen_slack` lower, and the archiver resumes from a confirmed block.
        // When the writing depth decreases, the blocks between the previous and the new writing
        // depth are written after the new base block is set, so the reopen slack of the previous
        // writing depth applies.
        let reopen_slack = options.reopen_slack(self.last_writing_depth.max(writing_depth));
        self.last_writing_depth = writing_depth;
        let blocks_horizon = block_number
            .saturating_sub(options.lookback_depth(Block::Block::SHARD_KIND))
            .saturating_sub(reopen_slack);
        let segments_horizon = self.segment_headers_cache.retained_segments_start(
            block_number
                .saturating_sub(reopen_slack)
                .saturating_sub(options.block_confirmation_depth),
            options.retained_segments,
        );
        self.block_tree
            .drop_blocks_below(blocks_horizon.min(segments_horizon));
        let maybe_new_base = self.new_base(options.block_confirmation_depth);

        let blocks_to_write = self.block_tree.start_writing_blocks(writing_depth);
        for block_to_write in &blocks_to_write {
            // Saturates far beyond any budget
            self.num_orphaned_pages = self
                .num_orphaned_pages
                .saturating_add(u64::from(block_to_write.num_orphaned_pages));
        }

        Ok((maybe_new_base, blocks_to_write))
    }

    /// Subtract `num_freed_orphaned_pages` pages of orphaned blocks in temporary page groups the
    /// worker freed
    pub(crate) fn subtract_freed_orphaned_pages(&mut self, num_freed_orphaned_pages: u64) {
        self.num_orphaned_pages = self
            .num_orphaned_pages
            .saturating_sub(num_freed_orphaned_pages);
    }

    /// Insert `block`, which is not above the highest block, as a fork block. Returns whether it
    /// became the best block, see [`BlockTree::insert_fork_block()`].
    pub(crate) fn insert_fork_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<bool, PersistBlockError> {
        self.block_tree
            .insert_fork_block(block, block_details, options)
    }

    /// Make the block with `block_root` the best one, see [`BlockTree::set_best_block()`]
    pub(crate) fn set_best_block(
        &mut self,
        block_root: &BlockRoot,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), SetBestBlockError> {
        self.block_tree.set_best_block(block_root, options)
    }

    /// Record the oldest block as the base block sent to the worker and return it with the storage
    /// item to write again before it is set (see the crate documentation).
    ///
    /// Called with every new best block, returns `None` while the oldest block is not persisted or
    /// is in the page group of the last base block (see `maybe_base_page_group_index`).
    ///
    /// The highest local segment indices of shards written again record the current confirmed
    /// block number. A confirmed block was sent to the worker already, and no new block appears at
    /// its number. So an entry written at a confirmed block number at or above the base block's
    /// number was written after the base block. Only the other entries are written again.
    pub(crate) fn new_base(&mut self, block_confirmation_depth: BlockNumber) -> Option<NewBase> {
        let base_block = self.block_tree.oldest_block()?;
        let base_number = base_block.header().header().prefix.number;
        let FullBlock::Persisted {
            write_location: base_write_location,
        } = base_block.full_block()
        else {
            return None;
        };
        let base_page_group_index = base_write_location.page_offset / self.page_group_size;
        if self.maybe_base_page_group_index == Some(base_page_group_index) {
            return None;
        }
        self.maybe_base_page_group_index = Some(base_page_group_index);

        let maybe_confirmed_number = self.block_tree.confirmed_number(block_confirmation_depth);

        Some(NewBase {
            segments: StorageItemTemporarySegments {
                shard_max_local_segment_indices: self
                    .shard_max_local_segment_indices
                    .record_entries_written_again(base_number, maybe_confirmed_number),
                segment_headers: self
                    .segment_headers_cache
                    .segment_headers_after_last_page()
                    .to_vec(),
                super_segment_headers: self
                    .super_segment_headers_cache
                    .super_segment_headers_after_last_page()
                    .to_vec(),
            },
            page_offset: base_write_location.page_offset,
        })
    }

    /// Mark the block with `block_root` at `block_number` as persisted at `write_location` once its
    /// write finished, see [`BlockTree::persist_written_block()`]
    pub(crate) fn persist_written_block(
        &mut self,
        block_root: &BlockRoot,
        block_number: BlockNumber,
        write_location: WriteLocation,
        block_confirmation_depth: BlockNumber,
    ) {
        self.block_tree.persist_written_block(
            block_root,
            block_number,
            write_location,
            block_confirmation_depth,
        );
    }

    /// Add segment headers among `segment_headers` that follow the last segment header, skipping
    /// the ones that are already present.
    ///
    /// Returns segment headers to write: from the first one that isn't in a full page yet,
    /// including the added ones, none if no segment headers were added.
    pub(crate) fn add_segment_headers(
        &mut self,
        segment_headers: Vec<SegmentHeader>,
    ) -> Result<Vec<SegmentHeader>, PersistSegmentHeadersError> {
        let segment_headers = self
            .segment_headers_cache
            .segment_headers_to_add(segment_headers)?;

        if segment_headers.is_empty() {
            return Ok(Vec::new());
        }

        Ok(self
            .segment_headers_cache
            .add_segment_headers(&segment_headers)
            .to_vec())
    }

    /// Add super segment headers of `super_segments` that follow the last super segment header,
    /// skipping the ones that are already present, and merge the highest local segment indices of
    /// shards in the added super segments at the current confirmed block number.
    ///
    /// Returns storage items to write, `None` if no super segment headers were added.
    pub(crate) fn add_super_segments(
        &mut self,
        super_segments: &[SuperSegment],
        block_confirmation_depth: BlockNumber,
    ) -> Result<Option<SuperSegmentsToWrite>, PersistSuperSegmentsError> {
        let super_segment_headers = self
            .super_segment_headers_cache
            .super_segment_headers_to_add(
                super_segments
                    .iter()
                    .map(|super_segment| super_segment.header)
                    .collect(),
            )?;

        let Some(first_added_super_segment_index) = super_segment_headers
            .first()
            .map(|super_segment_header| super_segment_header.index.as_inner())
        else {
            return Ok(None);
        };

        let maybe_confirmed_number = self.block_tree.confirmed_number(block_confirmation_depth);
        // Super segments that were already present are skipped
        let shard_max_local_segment_indices =
            self.shard_max_local_segment_indices.add_super_segments(
                super_segments.iter().filter(|super_segment| {
                    super_segment.header.index.as_inner() >= first_added_super_segment_index
                }),
                maybe_confirmed_number,
            );
        let super_segment_headers = self
            .super_segment_headers_cache
            .add_super_segment_headers(&super_segment_headers)
            .to_vec();

        Ok(Some(SuperSegmentsToWrite {
            shard_max_local_segment_indices,
            super_segment_headers,
        }))
    }

    /// The block tree, for tests that change it directly
    #[cfg(test)]
    pub(crate) fn block_tree_mut(&mut self) -> &mut BlockTree<Block> {
        &mut self.block_tree
    }

    /// Forget the base block last sent to the worker, so [`Self::new_base()`] returns the oldest
    /// block once it is persisted
    #[cfg(test)]
    pub(crate) fn forget_base_block(&mut self) {
        self.maybe_base_page_group_index = None;
    }
}
