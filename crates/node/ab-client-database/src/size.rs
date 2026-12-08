//! Minimum size of the database (see the [size section of the crate documentation](crate#size))

use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::storage_backend::OwnedPages;
use crate::storage_backend_adapter::NUM_PAGE_GROUP_OVERHEAD_PAGES;
use crate::storage_item::fields::table_size;
use crate::storage_item::{StorageItemLink, StorageItemPrefix};
use crate::{ClientDatabaseError, ClientDatabaseInnerOptions};
use ab_core_primitives::block::GenericBlock;
use ab_core_primitives::block::header::{GenericBlockHeader, IntermediateShardHeader};
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use ab_core_primitives::shard::{RealShardKind, ShardIndex};
use ab_io_type::trivial_type::TrivialType;

/// The number of bytes in a page
const PAGE_SIZE: u64 = u64::from(OwnedPages::ALIGN);
/// The number of segment headers in a full page
const SEGMENT_HEADERS_PER_PAGE: u64 =
    u64::from(StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE);
/// The number of super segment headers in a full page
const SUPER_SEGMENT_HEADERS_PER_PAGE: u64 =
    u64::from(StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE);
/// The number of bytes in front of the entries of a temporary storage item with a slice of entries:
/// the prefix, the table of two fields and the committed link (see
/// [`StorageItemTemporaryEntry`])
///
/// [`StorageItemTemporaryEntry`]: crate::page_group::temporary::StorageItemTemporaryEntry
const TEMPORARY_ENTRIES_OFFSET: u64 = u64::from(
    StorageItemPrefix::SIZE + table_size(2).expect("Small number; qed") + StorageItemLink::SIZE,
);
/// The number of the highest local segment indices of shards in a page of a temporary storage item
const SHARD_MAX_LOCAL_SEGMENT_INDICES_PER_PAGE: u64 =
    (PAGE_SIZE - TEMPORARY_ENTRIES_OFFSET) / ShardMaxLocalSegmentIndex::SIZE as u64;

// Headers after the last full page are written to the temporary log, which they must not take more
// than a page of
const {
    assert!(
        TEMPORARY_ENTRIES_OFFSET + (SEGMENT_HEADERS_PER_PAGE - 1) * SegmentHeader::SIZE as u64
            <= PAGE_SIZE,
        "Segment headers after the last full page fit into a page"
    );
    assert!(
        TEMPORARY_ENTRIES_OFFSET
            + (SUPER_SEGMENT_HEADERS_PER_PAGE - 1) * SuperSegmentHeader::SIZE as u64
            <= PAGE_SIZE,
        "Super segment headers after the last full page fit into a page"
    );
}
/// The number of pages each super segment writes: one page with the highest local segment indices
/// of shards that changed, and one page with super segment headers after the last full page.
/// Entries that don't fit into these pages are counted separately.
const SUPER_SEGMENT_PAGES: u64 = 2;

/// The highest number of pages per byte that blocks of at least `min_block_size` bytes take, with
/// `num_extra_pages` more pages for each block. Returns the pages and bytes of a block with that
/// ratio.
///
/// That block is either the smallest one or the smallest one whose storage item takes one more
/// page. Between these sizes, pages per byte only decrease.
fn max_pages_per_byte(min_block_size: u32, num_extra_pages: u64) -> (u64, u64) {
    let block_storage_item_overhead =
        StorageItemTemporaryBlock::max_size_without_system_contract_states(0);
    let min_block_size = u64::from(min_block_size);
    let num_min_block_pages = (block_storage_item_overhead + min_block_size).div_ceil(PAGE_SIZE);
    // The smallest block whose storage item takes one page more than the storage item of the
    // smallest block
    let next_block_size = num_min_block_pages * PAGE_SIZE - block_storage_item_overhead + 1;
    let num_min_block_pages = num_min_block_pages + num_extra_pages;
    let num_next_block_pages = num_min_block_pages + 1;

    // Block sizes fit into `u32`, so the products of their pages and bytes fit into `u64`
    if num_next_block_pages * min_block_size > num_min_block_pages * next_block_size {
        (num_next_block_pages, next_block_size)
    } else {
        (num_min_block_pages, min_block_size)
    }
}

/// The number of pages of the permanent log with `num_segments` segments in its own history and
/// `num_global_segments` segments in the history of all shards: the chain parameters, and full
/// pages of segment headers and of super segment headers.
///
/// Only the beacon chain writes super segment headers. Each super segment confirms at least one new
/// segment of some shard, so there are no more super segments than segments in the history of all
/// shards. Returns `None` on overflow.
fn num_permanent_pages(
    num_segments: u64,
    num_global_segments: u64,
    is_beacon_chain: bool,
) -> Option<u64> {
    let num_super_segment_header_pages = if is_beacon_chain {
        num_global_segments / SUPER_SEGMENT_HEADERS_PER_PAGE
    } else {
        0
    };

    (num_segments / SEGMENT_HEADERS_PER_PAGE)
        .checked_add(num_super_segment_header_pages)?
        .checked_add(1)
}

/// The number of pages of the temporary log of a database of `Block`s with `options`.
///
/// Blocks are at most `max_block_size` bytes and take at most `num_max_block_pages` pages each.
/// Returns `None` on overflow.
fn num_temporary_pages<Block>(
    options: &ClientDatabaseInnerOptions,
    max_block_size: u64,
    num_max_block_pages: u64,
) -> Option<u64>
where
    Block: GenericOwnedBlock,
{
    let is_beacon_chain = Block::Block::SHARD_KIND == RealShardKind::BeaconChain;
    let num_segments = options.upper_bound_history_size.as_non_zero_u64().get();
    let num_global_segments = options
        .upper_bound_global_history_size
        .as_non_zero_u64()
        .get();
    let segment_size = options.segment_size.get();
    let block_confirmation_depth = u64::from(options.block_confirmation_depth);
    let soft_confirmation_depth = u64::from(options.soft_confirmation_depth);
    // The reopen slack is largest at block offset `block_confirmation_depth`, the deepest block
    // offset that blocks are written at. Both horizons use it:
    // * While blocks are only written once they are confirmed, the retention horizon stays further
    //   back. Blocks written before that stay on disk, and segment headers and super segments are
    //   still written.
    // * When blocks are written at `soft_confirmation_depth` again, the blocks between both block
    //   offsets are written before the retention horizon catches up.
    let reopen_slack = u64::from(options.reopen_slack(options.block_confirmation_depth));
    // The minimum sizes of a block and an intermediate shard header are far below `u32::MAX`
    let min_block_with_shard_segments_size =
        Block::Block::MIN_SIZE + IntermediateShardHeader::MIN_SIZE;

    // Blocks that consensus looks up: the blocks written from block offset
    // `lookback_depth + reopen_slack` up to `soft_confirmation_depth`.
    // `soft_confirmation_depth < block_confirmation_depth <= lookback_depth`, see
    // `ClientDatabaseInnerOptions::new()` and `ClientDatabaseInnerOptions::lookback_depth()`.
    let num_lookback_blocks = (u64::from(options.lookback_depth(Block::Block::SHARD_KIND))
        - soft_confirmation_depth)
        .checked_add(reopen_slack)?
        .checked_add(1)?;
    let num_lookback_blocks_pages = num_lookback_blocks.checked_mul(num_max_block_pages)?;

    // Blocks of the retained segments. From these blocks, the archiver recreates the
    // `retained_segments` segments up to the one it resumes from, and the next segment. One block
    // at each end is only partially archived.
    let num_archived_bytes = options
        .retained_segments
        .get()
        .checked_add(1)?
        .checked_mul(segment_size)?
        .checked_add(max_block_size * 2)?;
    // A beacon chain block that lists segments of other shards also writes a super segment, which
    // is counted with the block
    let (mut num_pages_per_block, mut num_bytes_per_block) =
        max_pages_per_byte(Block::Block::MIN_SIZE, 0);
    if is_beacon_chain {
        let (num_pages, num_bytes) =
            max_pages_per_byte(min_block_with_shard_segments_size, SUPER_SEGMENT_PAGES);
        if num_pages * num_bytes_per_block > num_pages_per_block * num_bytes {
            (num_pages_per_block, num_bytes_per_block) = (num_pages, num_bytes);
        }
    }
    let num_archived_blocks_pages = u64::try_from(
        (u128::from(num_archived_bytes) * u128::from(num_pages_per_block))
            .div_ceil(u128::from(num_bytes_per_block)),
    )
    .ok()?;
    // Blocks written after the archived ones. The archiver doesn't resume from them yet.
    let num_following_blocks =
        (block_confirmation_depth - soft_confirmation_depth).checked_add(reopen_slack)?;
    let num_retained_segments_blocks_pages = num_following_blocks
        .checked_mul(num_max_block_pages)?
        .checked_add(num_archived_blocks_pages)?;

    // Segment headers written along with the lookback blocks. Segments end in these blocks and in
    // the blocks up to the best block. The archiver creates a segment `block_confirmation_depth`
    // blocks after it ends, so segments ending in that many earlier blocks are written along with
    // them too. At most one segment ends per `segment_size` bytes, plus one, and there are no more
    // of them than segments in history.
    let num_lookback_own_segments = (num_lookback_blocks
        .checked_add(soft_confirmation_depth)?
        .checked_add(block_confirmation_depth)?
        .checked_mul(max_block_size)?
        / segment_size)
        .checked_add(1)?
        .min(num_segments);
    // Super segments written along with the lookback blocks: at most one per block, including the
    // blocks up to the best block
    let num_lookback_super_segments = num_lookback_blocks.checked_add(soft_confirmation_depth)?;
    // Segment headers written along with the blocks of the retained segments, counted the same way
    // for the archived and the following blocks
    let num_retained_segments_own_segments = (num_following_blocks
        .checked_add(soft_confirmation_depth)?
        .checked_add(block_confirmation_depth)?
        .checked_mul(max_block_size)?
        .checked_add(num_archived_bytes)?
        / segment_size)
        .checked_add(1)?
        .min(num_segments);
    // Super segments written along with the blocks of the retained segments. A block's super
    // segment has its own segments and the segments of other shards that an earlier block lists,
    // `block_confirmation_depth + shard_confirmation_depth` blocks back. When that earlier block is
    // archived, the super segment's pages are already counted with it (see
    // `max_pages_per_byte()`).
    let num_retained_segments_super_segments = num_retained_segments_own_segments
        .checked_add(num_following_blocks)?
        .checked_add(block_confirmation_depth)?
        .checked_add(u64::from(options.shard_confirmation_depth))?;

    // Each own segment writes a page with the segment headers after the last full page
    let num_own_segments_pages = num_lookback_own_segments.max(num_retained_segments_own_segments);
    let num_super_segments_pages = if is_beacon_chain {
        // Each super segment confirms at least one new segment of some shard, so there are no more
        // super segments than segments in the history of all shards
        let num_super_segments = num_lookback_super_segments
            .max(num_retained_segments_super_segments)
            .min(num_global_segments);

        // Two pages per super segment
        num_super_segments
            .checked_mul(SUPER_SEGMENT_PAGES)?
            // At most one more page of the highest local segment indices of shards per page of
            // entries. Every changed entry is a segment in the history of all shards.
            .checked_add(num_global_segments.div_ceil(SHARD_MAX_LOCAL_SEGMENT_INDICES_PER_PAGE))?
    } else {
        0
    };

    // Orphaned blocks: the block terms count one block per height, `orphaned_blocks_budget` counts
    // the other written blocks. After the budget is exceeded, blocks written once confirmed can go
    // over it. Such a block replaces, after a reorg, a block written at the last write at
    // `soft_confirmation_depth`. At that write, its height was at a block offset from
    // `soft_confirmation_depth` to `block_confirmation_depth - 2`, deeper fork blocks are rejected,
    // also after reopening (see `ClientDatabase::open()`).
    let num_blocks_over_budget = block_confirmation_depth - soft_confirmation_depth - 1;
    let num_orphaned_blocks_pages = options
        .orphaned_blocks_budget
        .div_ceil(PAGE_SIZE)
        .checked_add(num_blocks_over_budget.checked_mul(num_max_block_pages)?)?;

    // Adding the larger segment header and super segment terms to the larger block term slightly
    // overestimates, but keeps one formula per term
    num_lookback_blocks_pages
        .max(num_retained_segments_blocks_pages)
        .checked_add(num_own_segments_pages)?
        .checked_add(num_super_segments_pages)?
        .checked_add(num_orphaned_blocks_pages)
}

/// Minimum size of a database (see the [size section of the crate documentation](crate#size))
#[derive(Debug, Copy, Clone)]
pub(crate) struct MinSize {
    /// The number of permanent page groups
    pub(crate) num_permanent_page_groups: u32,
    /// The number of temporary page groups
    pub(crate) num_temporary_page_groups: u32,
    /// The number of pages of all page groups
    pub(crate) num_pages: u32,
}

impl MinSize {
    /// Minimum size of a database of `Block`s with `options` and page groups of `page_group_size`
    /// pages.
    ///
    /// Returns an error if a page group is too small for the largest storage item or the minimum
    /// size doesn't fit into a storage backend.
    pub(crate) fn new<Block>(
        options: &ClientDatabaseInnerOptions,
        page_group_size: u32,
    ) -> Result<Self, ClientDatabaseError>
    where
        Block: GenericOwnedBlock,
    {
        let is_beacon_chain = Block::Block::SHARD_KIND == RealShardKind::BeaconChain;
        let max_block_size = options
            .max_block_size
            .clamp(Block::Block::MIN_SIZE, Block::Block::MAX_SIZE);
        let num_max_block_pages =
            StorageItemTemporaryBlock::max_size_without_system_contract_states(max_block_size)
                .div_ceil(PAGE_SIZE);
        let num_segments = options.upper_bound_history_size.as_non_zero_u64().get();
        let num_global_segments = options
            .upper_bound_global_history_size
            .as_non_zero_u64()
            .get();

        // Options are not bounded, so an overflow means that the minimum size doesn't fit into a
        // storage backend
        let num_permanent_pages =
            num_permanent_pages(num_segments, num_global_segments, is_beacon_chain)
                .ok_or(ClientDatabaseError::MinSizeOverflow)?;
        let num_temporary_pages =
            num_temporary_pages::<Block>(options, u64::from(max_block_size), num_max_block_pages)
                .ok_or(ClientDatabaseError::MinSizeOverflow)?;

        // Pages of the highest local segment indices of shards, which only the beacon chain writes.
        // Every shard with an entry has a segment in the history of all shards. The real number of
        // shards is only known from the chain, which needs the database first, so
        // `ShardIndex::MAX_SHARDS` bounds it.
        let num_shard_max_pages = if is_beacon_chain {
            let num_shards = num_global_segments.min(u64::from(ShardIndex::MAX_SHARDS.get()));
            (TEMPORARY_ENTRIES_OFFSET + num_shards * u64::from(ShardMaxLocalSegmentIndex::SIZE))
                .div_ceil(PAGE_SIZE)
        } else {
            0
        };
        // Storage items written again when the base block moves: the highest local segment
        // indices of shards, and the pages of segment headers and super segment headers after the
        // last full page
        let num_pages_written_again = if is_beacon_chain {
            num_shard_max_pages + 2
        } else {
            1
        };
        // Pages of a temporary page group that storage items can't always use:
        // * the overhead pages;
        // * the pages at the end that the next storage item doesn't fit into, fewer than the pages
        //   of the largest storage item;
        // * the storage items written again when the base block moves, at most once per page group.
        let num_unusable_pages = u64::from(NUM_PAGE_GROUP_OVERHEAD_PAGES)
            + num_max_block_pages.max(num_shard_max_pages)
            - 1
            + num_pages_written_again;
        if u64::from(page_group_size) <= num_unusable_pages {
            return Err(ClientDatabaseError::PageGroupTooSmallForStorageItems {
                page_group_size,
                min_page_group_size: u32::try_from(num_unusable_pages + 1).expect(
                    "Blocks fit into `u32` and the highest local segment indices of shards take \
                    less than a megabyte, so far fewer pages fit into `u32`; qed",
                ),
            });
        }
        // Permanent storage items take a single page each, so only overhead pages are not usable
        let num_usable_permanent_pages = u64::from(page_group_size - NUM_PAGE_GROUP_OVERHEAD_PAGES);
        let num_usable_temporary_pages = u64::from(page_group_size) - num_unusable_pages;

        let min_size: Option<_> = try {
            let num_permanent_page_groups =
                u32::try_from(num_permanent_pages.div_ceil(num_usable_permanent_pages)).ok()?;
            // Three more page groups (see the size section of the crate documentation)
            let num_temporary_page_groups =
                u32::try_from(num_temporary_pages.div_ceil(num_usable_temporary_pages))
                    .ok()?
                    .checked_add(3)?;

            Self {
                num_permanent_page_groups,
                num_temporary_page_groups,
                num_pages: num_permanent_page_groups
                    .checked_add(num_temporary_page_groups)?
                    .checked_mul(page_group_size)?,
            }
        };

        min_size.ok_or(ClientDatabaseError::MinSizeOverflow)
    }
}
