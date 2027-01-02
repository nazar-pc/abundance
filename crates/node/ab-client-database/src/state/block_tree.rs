//! Tree of blocks in memory, see the block lifecycle in [`ClientDatabaseOptions`]
//!
//! [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions

use crate::storage_backend_adapter::WriteLocation;
use crate::worker::BlockToWrite;
use crate::{ClientDatabaseError, ClientDatabaseInnerOptions, InvalidStorageItemError};
use ab_client_api::{
    BlockDetails, ContractSlotState, PersistBlockError, SetBestBlockError, ShardSegmentRoot,
};
use ab_core_primitives::block::body::BeaconChainBody;
use ab_core_primitives::block::header::GenericBlockHeader;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::segments::LocalSegmentIndex;
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use cast_as::CastFrom;
use replace_with::replace_with_or_abort;
use smallvec::SmallVec;
use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;
use std::{iter, mem};
use tracing::error;
use triomphe::Arc;

#[derive(Default)]
struct BlockRootHasher(u64);

impl Hasher for BlockRootHasher {
    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline(always)]
    fn write(&mut self, bytes: &[u8]) {
        let Some(state) = bytes.as_chunks().0.first().copied().map(u64::from_le_bytes) else {
            return;
        };

        self.0 = state;
    }
}

#[derive(Debug, Copy, Clone)]
pub(crate) struct ForkTip {
    pub(crate) mut(self) number: BlockNumber,
    pub(crate) mut(self) root: BlockRoot,
}

/// How far [`BlockTree::adjust_ancestor_block_forks()`] walks towards older blocks
#[derive(Debug, Copy, Clone)]
enum AncestorBlockForksWalk {
    /// Stop at the first ancestor that is already on the best chain: at fork offset `0` and not
    /// above the best block at `best_block_offset`. Relies on the invariant documented on
    /// [`BlockTree::blocks`].
    UntilCanonical { best_block_offset: usize },
    /// Walk block offsets up to and including `max_block_offset`, for when the invariant doesn't
    /// hold (in [`ClientDatabase::open()`])
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    UpToBlockOffset { max_block_offset: usize },
}

pub(crate) enum FullBlock<'a, Block>
where
    Block: GenericOwnedBlock,
{
    InMemory(&'a Block),
    Persisted { write_location: WriteLocation },
}

#[derive(Debug)]
pub(crate) struct BeaconChainBlockDetails {
    // Shard segment roots, only present for beacon chain blocks
    pub(crate) mut(self) shard_segment_roots: Arc<[ShardSegmentRoot]>,
}

impl BeaconChainBlockDetails {
    /// Details of a block with `body`. `ancestors` are details of its ancestors from the parent
    /// block on.
    ///
    /// Ancestors up to the shard confirmation depth are sufficient to find repeated shard segments
    /// (see [`ShardSegmentRoot::is_new`]), older ones are either replaced or confirmed and can't be
    /// included again.
    pub(crate) fn new<'a, Ancestors>(body: &BeaconChainBody<'_>, ancestors: Ancestors) -> Self
    where
        Ancestors: IntoIterator<Item = &'a Self>,
    {
        let mut shard_segment_roots = Self::shard_segment_roots(body);

        // Segments for which the most recent segment that is the same or replaces it wasn't found
        // yet
        let mut remaining_segments =
            HashMap::<ShardIndex, BTreeMap<LocalSegmentIndex, &mut ShardSegmentRoot>>::new();
        for shard_segment_root in &mut shard_segment_roots {
            remaining_segments
                .entry(shard_segment_root.shard_index)
                .or_default()
                .insert(shard_segment_root.segment_index, shard_segment_root);
        }

        for ancestor in ancestors {
            if remaining_segments.is_empty() {
                break;
            }

            for ancestor_segment in ancestor.shard_segment_roots.iter().rev() {
                let Some(shard_segments) =
                    remaining_segments.get_mut(&ancestor_segment.shard_index)
                else {
                    continue;
                };

                if let Some(segment) = shard_segments.remove(&ancestor_segment.segment_index) {
                    segment.is_new = segment.segment_root != ancestor_segment.segment_root;
                }
                // Segments after a new one were replaced, so they are new
                while ancestor_segment.is_new
                    && let Some(last_segment) = shard_segments.last_entry()
                    && *last_segment.key() > ancestor_segment.segment_index
                {
                    last_segment.remove();
                }
                if shard_segments.is_empty() {
                    remaining_segments.remove(&ancestor_segment.shard_index);
                }
            }
        }

        // A new segment also replaces segments after it in the same block
        let mut shards_with_new_segments = HashSet::new();
        for shard_segment_root in &mut shard_segment_roots {
            if shard_segment_root.is_new {
                shards_with_new_segments.insert(shard_segment_root.shard_index);
            } else {
                shard_segment_root.is_new =
                    shards_with_new_segments.contains(&shard_segment_root.shard_index);
            }
        }

        Self {
            shard_segment_roots: Arc::from(shard_segment_roots),
        }
    }

    /// Details of a block with `body` that were stored with [`Self::new_shard_segments_bits()`].
    ///
    /// Returns `None` if the number of bits doesn't match the body.
    pub(crate) fn from_stored(
        body: &BeaconChainBody<'_>,
        new_shard_segments_bits: &[u8],
    ) -> Option<Self> {
        let mut shard_segment_roots = Self::shard_segment_roots(body);
        if new_shard_segments_bits.len() != shard_segment_roots.len().div_ceil(8) {
            return None;
        }

        for (shard_segment_roots, bits) in shard_segment_roots
            .chunks_mut(8)
            .zip(new_shard_segments_bits)
        {
            for (offset, shard_segment_root) in shard_segment_roots.iter_mut().enumerate() {
                shard_segment_root.is_new = bits & (1 << offset) != 0;
            }
        }

        Some(Self {
            shard_segment_roots: Arc::from(shard_segment_roots),
        })
    }

    /// [`ShardSegmentRoot::is_new`] of each shard segment root, starting with the least significant
    /// bit of each byte
    pub(crate) fn new_shard_segments_bits(&self) -> Vec<u8> {
        self.shard_segment_roots
            .chunks(8)
            .map(|shard_segment_roots| {
                shard_segment_roots
                    .iter()
                    .rev()
                    .fold(0, |bits, shard_segment_root| {
                        (bits << 1) | u8::from(shard_segment_root.is_new)
                    })
            })
            .collect()
    }

    /// Shard segment roots in `body`, all of them marked as new
    fn shard_segment_roots(body: &BeaconChainBody<'_>) -> Vec<ShardSegmentRoot> {
        body.intermediate_shard_blocks()
            .iter()
            .flat_map(|intermediate_shard_block_info| {
                let own_segments = intermediate_shard_block_info
                    .own_segments
                    .into_iter()
                    .flat_map({
                        let shard_index = intermediate_shard_block_info.header.prefix.shard_index;

                        move |own_segments| {
                            own_segments
                                .iter()
                                .map(move |(segment_index, &segment_root)| ShardSegmentRoot {
                                    shard_index,
                                    segment_index,
                                    segment_root,
                                    is_new: true,
                                })
                        }
                    });
                let child_shard_segment_roots = intermediate_shard_block_info
                    .leaf_shards_segments()
                    .flat_map(move |(_position, shard_index, own_segments)| {
                        own_segments
                            .iter()
                            .map(move |(segment_index, &segment_root)| ShardSegmentRoot {
                                shard_index,
                                segment_index,
                                segment_root,
                                is_new: true,
                            })
                    });

                own_segments.chain(child_shard_segment_roots)
            })
            .collect()
    }
}

/// Client database block contains details about the block state in the database.
///
/// A block starts [`Self::InMemory`]. When it is written (see the block lifecycle in
/// [`ClientDatabaseOptions`]), it is sent to the worker and is [`Self::Writing`] until its write
/// finishes, then it is [`Self::Persisted`]. Later, at block offset `block_confirmation_depth`, it
/// is [`Self::PersistedConfirmed`] and its [`BlockDetails`] are dropped from memory, they are only
/// left on disk. Below the retention horizon (see [`ClientDatabaseOptions`]), it is dropped from
/// memory entirely.
///
/// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
#[derive(Debug)]
pub(crate) enum ClientDatabaseBlock<Block>
where
    Block: GenericOwnedBlock,
{
    /// Block is stored in memory and wasn't sent to the worker
    InMemory {
        block: Block,
        block_details: BlockDetails,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
    },
    /// Block is stored in memory and was sent to the worker, its write didn't finish yet
    Writing {
        block: Block,
        block_details: BlockDetails,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
    },
    /// Block was persisted (likely on disk)
    Persisted {
        header: Block::Header,
        block_details: BlockDetails,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
        write_location: WriteLocation,
    },
    /// Block was persisted (likely on disk) and confirmed, its [`BlockDetails`] are only on disk
    PersistedConfirmed {
        header: Block::Header,
        /// Only present for beacon chain blocks
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
        write_location: WriteLocation,
    },
}

impl<Block> ClientDatabaseBlock<Block>
where
    Block: GenericOwnedBlock,
{
    #[inline(always)]
    pub(crate) fn header(&self) -> &Block::Header {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory { block, .. } | Self::Writing { block, .. } => block.header(),
            Self::Persisted { header, .. } | Self::PersistedConfirmed { header, .. } => header,
        }
    }

    #[inline(always)]
    pub(crate) fn full_block(&self) -> FullBlock<'_, Block> {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory { block, .. } | Self::Writing { block, .. } => {
                FullBlock::InMemory(block)
            }
            Self::Persisted { write_location, .. }
            | Self::PersistedConfirmed { write_location, .. } => FullBlock::Persisted {
                write_location: *write_location,
            },
        }
    }

    #[inline(always)]
    pub(crate) fn block_details(&self) -> Option<&BlockDetails> {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory { block_details, .. }
            | Self::Writing { block_details, .. }
            | Self::Persisted { block_details, .. } => Some(block_details),
            Self::PersistedConfirmed { .. } => None,
        }
    }

    /// Whether the block is [`Self::InMemory`]
    #[inline(always)]
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Do not need other fields"
    )]
    fn is_in_memory(&self) -> bool {
        matches!(self, Self::InMemory { .. })
    }

    #[inline(always)]
    pub(crate) fn beacon_chain_block_details(&self) -> Option<&BeaconChainBlockDetails> {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        match self {
            Self::InMemory {
                beacon_chain_block_details,
                ..
            }
            | Self::Writing {
                beacon_chain_block_details,
                ..
            }
            | Self::Persisted {
                beacon_chain_block_details,
                ..
            }
            | Self::PersistedConfirmed {
                beacon_chain_block_details,
                ..
            } => beacon_chain_block_details.as_ref(),
        }
    }
}

/// Blocks written at a height, including the ones pruned from memory since
#[derive(Debug, Default, Copy, Clone)]
pub(super) struct WrittenBlocks {
    /// The number of written blocks
    num_blocks: u32,
    /// The number of pages of the largest written block
    num_largest_block_pages: u32,
}

impl WrittenBlocks {
    /// Add a written block of `num_pages` pages and return the number of pages of orphaned blocks
    /// it adds (see the block lifecycle in [`ClientDatabaseOptions`]): none for the first block,
    /// otherwise the pages of the largest block written at the height, this one included.
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(super) fn add(&mut self, num_pages: u32) -> u32 {
        let num_orphaned_pages = if self.num_blocks == 0 {
            0
        } else {
            num_pages.max(self.num_largest_block_pages)
        };
        // Saturates far beyond any number of blocks at a height
        self.num_blocks = self.num_blocks.saturating_add(1);
        self.num_largest_block_pages = self.num_largest_block_pages.max(num_pages);

        num_orphaned_pages
    }
}

/// Blocks at one height, see [`BlockTree::blocks`]
#[derive(Debug)]
struct BlocksAtHeight<Block>
where
    Block: GenericOwnedBlock,
{
    /// Block number of all blocks here
    number: BlockNumber,
    /// Blocks in memory, the canonical one first
    forks: SmallVec<ClientDatabaseBlock<Block>, 2>,
    /// Blocks written at this height
    written: WrittenBlocks,
}

impl<Block> BlocksAtHeight<Block>
where
    Block: GenericOwnedBlock,
{
    /// Blocks at a new height with block number `number`, starting with `forks`
    fn new(number: BlockNumber, forks: SmallVec<ClientDatabaseBlock<Block>, 2>) -> Self {
        Self {
            number,
            forks,
            written: WrittenBlocks::default(),
        }
    }
}

/// Tree of blocks in memory, from the oldest block to the highest one
#[derive(Debug)]
pub(crate) struct BlockTree<Block>
where
    Block: GenericOwnedBlock,
{
    /// Tips of forks that have no descendants.
    ///
    /// The current best block is at the front, also if it has descendants after
    /// [`Self::set_best_block()`]. The rest are in the order from most recently updated towards
    /// the front to least recently at the back.
    fork_tips: VecDeque<ForkTip>,
    /// Map from block root to block number.
    ///
    /// Is meant to be used in conjunction with `blocks`, where the block number gives the block
    /// offset relative to the highest block.
    block_roots: HashMap<BlockRoot, BlockNumber, BuildHasherDefault<BlockRootHasher>>,
    /// List of blocks with the newest at the front.
    ///
    /// The first element of the first entry corresponds to the best block, unless
    /// [`Self::set_best_block()`] made a lower block the best one.
    ///
    /// It is expected that in most block numbers there will be exactly one block, some two,
    /// anything more than that will be very rare. The list of forks for a block number is
    /// organized in such a way that the first entry at every block number up to the best block
    /// corresponds to the canonical version of the blockchain at any point in time.
    ///
    /// In other words, except while reading blocks in [`ClientDatabase::open()`], the block at
    /// block offset `n + 1` and fork offset `0` is always the parent of the block at block offset
    /// `n` and fork offset `0`, from the best block on. New best blocks establish this with
    /// [`Self::adjust_ancestor_block_forks()`], other blocks are only appended at fork
    /// offset `1` or higher, and pruning never removes the block at fork offset `0`. Block offset
    /// [`ClientDatabaseInnerOptions::fork_pruning_block_offset()`] and deeper ones have no forks.
    ///
    /// A position within this data structure is called "block offset". This is an ephemeral value
    /// and changes as higher blocks are added. Blocks at the same height are collectively called
    /// "block forks" and the position of the block within the same block height is called
    /// "fork offset". While fork offset `0` always corresponds to the canonical version of the
    /// blockchain, other offsets are not guaranteed to follow any particular ordering rules.
    ///
    /// Each height also records the blocks written at it, including the ones pruned since, so
    /// blocks written there later are counted as orphaned (see the block lifecycle in
    /// [`ClientDatabaseOptions`]).
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    blocks: VecDeque<BlocksAtHeight<Block>>,
    /// The best block number recorded by written blocks that [`ClientDatabase::open()`] replayed
    /// (see [`Self::add_replayed_block()`]), block 0 otherwise. Blocks from block offset
    /// [`ClientDatabaseInnerOptions::fork_pruning_block_offset()`] from it stay final after
    /// opening, even if the best block is lower than it was before: other blocks there are pruned
    /// and fork blocks there are rejected.
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    replayed_best_number: BlockNumber,
    /// The last block that [`Self::drop_blocks_below()`] stopped at because it was still
    /// referenced, only used to log the error once per block
    referenced_block_below_horizon: Option<BlockRoot>,
}

impl<Block> Default for BlockTree<Block>
where
    Block: GenericOwnedBlock,
{
    fn default() -> Self {
        Self {
            fork_tips: VecDeque::new(),
            block_roots: HashMap::default(),
            blocks: VecDeque::new(),
            replayed_best_number: BlockNumber::ZERO,
            referenced_block_below_horizon: None,
        }
    }
}

impl<Block> BlockTree<Block>
where
    Block: GenericOwnedBlock,
{
    /// Fork tip of the best block
    #[inline(always)]
    pub(crate) fn best_tip(&self) -> &ForkTip {
        self.fork_tips
            .front()
            .expect("The best block is always present; qed")
    }

    /// The best block
    #[inline(always)]
    pub(crate) fn best_block(&self) -> &ClientDatabaseBlock<Block> {
        self.block(&self.best_tip().root)
            .expect("The best block is always present; qed")
    }

    /// The highest block number, above the best block after [`Self::set_best_block()`]
    #[inline(always)]
    pub(crate) fn highest_number(&self) -> BlockNumber {
        self.blocks
            .front()
            .expect("The best block is always present; qed")
            .number
    }

    /// The highest block number there was, also before opening (see
    /// [`Self::replayed_best_number`]). Determines which blocks are final.
    #[inline(always)]
    fn highest_number_ever(&self) -> BlockNumber {
        self.highest_number().max(self.replayed_best_number)
    }

    /// Block offset of blocks with `block_number`, `None` if it is above the highest block
    #[inline(always)]
    fn block_offset(&self, block_number: BlockNumber) -> Option<usize> {
        let block_offset = self.highest_number().checked_sub(block_number)?;

        Some(usize::cast_from(u64::from(block_offset)))
    }

    /// Block with `block_root`
    pub(crate) fn block(&self, block_root: &BlockRoot) -> Option<&ClientDatabaseBlock<Block>> {
        let block_number = *self.block_roots.get(block_root)?;
        let block_offset = self
            .block_offset(block_number)
            .expect("Known block roots always have valid block offset; qed");

        let block = self
            .blocks
            .get(block_offset)
            .expect("Valid block offsets always have block entries; qed")
            .forks
            .iter()
            .find(|block_candidate| *block_candidate.header().root() == *block_root)
            .expect("Known block root always has block candidate associated with it; qed");

        Some(block)
    }

    /// Block at `ancestor_block_number` on the chain ending at `descendant_block_root`.
    ///
    /// If `ancestor_block_number` is the descendant's own number, the descendant is returned.
    /// Returns `None` if `ancestor_block_number` is higher than the descendant's number or if
    /// either block is not available.
    pub(crate) fn ancestor_block(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<&ClientDatabaseBlock<Block>> {
        let ancestor_block_offset = self.block_offset(ancestor_block_number)?;
        let ancestor_block_candidates = &self.blocks.get(ancestor_block_offset)?.forks;

        let descendant_block_number = *self.block_roots.get(descendant_block_root)?;
        if ancestor_block_number > descendant_block_number {
            return None;
        }
        let descendant_block_offset = self.block_offset(descendant_block_number)?;

        // Range of blocks where the first item is expected to contain a descendant
        let mut blocks_range_iter = self.blocks.iter().enumerate().skip(descendant_block_offset);

        let (_offset, descendant_block_candidates) = blocks_range_iter.next()?;
        let descendant_block_candidates = &descendant_block_candidates.forks;
        let descendant_block = descendant_block_candidates
            .iter()
            .find(|block| &*block.header().root() == descendant_block_root)?;

        if ancestor_block_number == descendant_block_number {
            return Some(descendant_block);
        }

        // If there are no forks at this level, then this is the canonical chain (unless it is above
        // the best block) and ancestor block number we're looking for is the first block at the
        // corresponding block number. Similarly, if there is just a single ancestor candidate and
        // descendant exists, it must be the one we care about.
        if (descendant_block_candidates.len() == 1
            && descendant_block_number <= self.best_tip().number)
            || ancestor_block_candidates.len() == 1
        {
            return ancestor_block_candidates.first();
        }

        let mut parent_block_root = &descendant_block.header().header().prefix.parent_root;

        // Iterate over the blocks following descendant until ancestor is reached
        for (block_offset, parent_candidates) in blocks_range_iter {
            let parent_block = parent_candidates
                .forks
                .iter()
                .find(|block| &*block.header().root() == parent_block_root)?;

            // When block offset matches, we found the block
            if block_offset == ancestor_block_offset {
                return Some(parent_block);
            }

            parent_block_root = &parent_block.header().header().prefix.parent_root;
        }

        None
    }

    /// Blocks without descendants in memory, highest first.
    ///
    /// Unlike [`Self::fork_tips`], it includes the ones that are only known from opening the
    /// database and the ones that were removed from fork tips because they are outdated, but are
    /// still in memory.
    pub(crate) fn blocks_without_descendants(
        &self,
    ) -> impl Iterator<Item = &ClientDatabaseBlock<Block>> {
        let blocks_above = iter::once(None).chain(self.blocks.iter().map(Some));

        self.blocks
            .iter()
            .zip(blocks_above)
            .flat_map(|(blocks_at_height, maybe_blocks_above)| {
                blocks_at_height.forks.iter().filter(move |block| {
                    let block_root = *block.header().root();

                    !maybe_blocks_above.is_some_and(|blocks_above| {
                        blocks_above.forks.iter().any(|block_above| {
                            block_above.header().header().prefix.parent_root == block_root
                        })
                    })
                })
            })
    }

    /// Whether the block with `block_root` is in memory
    #[inline(always)]
    pub(crate) fn contains(&self, block_root: &BlockRoot) -> bool {
        self.block_roots.contains_key(block_root)
    }

    /// The oldest block on the best chain
    #[inline(always)]
    pub(super) fn oldest_block(&self) -> Option<&ClientDatabaseBlock<Block>> {
        self.blocks.back()?.forks.first()
    }

    /// Replace all blocks with `block`, which becomes the best block and the only fork tip
    pub(super) fn insert_first_block(&mut self, block: Block, block_details: BlockDetails) {
        // If the database is empty, initialize everything with the genesis block
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();

        self.fork_tips.clear();
        self.fork_tips.push_front(ForkTip {
            number: block_number,
            root: block_root,
        });
        self.block_roots.clear();
        self.block_roots.insert(block_root, block_number);
        self.blocks.clear();
        self.replayed_best_number = BlockNumber::ZERO;
        self.referenced_block_below_horizon = None;
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
            .map(|block| BeaconChainBlockDetails::new(block.body.body(), []));
        self.blocks.push_front(BlocksAtHeight::new(
            block_number,
            SmallVec::from([ClientDatabaseBlock::InMemory {
                block,
                block_details,
                beacon_chain_block_details,
            }]),
        ));
    }

    /// Insert `block` above the highest block as the new best block, then prune and confirm blocks
    /// (see the block lifecycle in [`ClientDatabaseOptions`]) and prune outdated fork tips
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(super) fn insert_new_best_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), PersistBlockError> {
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();
        let parent_root = header.prefix.parent_root;

        // The parent must be one of the highest blocks so far
        if self.block_roots.get(&parent_root) != Some(&self.highest_number()) {
            return Err(PersistBlockError::MissingParent);
        }

        let beacon_chain_block_details =
            self.new_beacon_chain_block_details(&block, options.shard_confirmation_depth);

        // Store new block in the state
        self.block_roots.insert(block_root, block_number);
        self.blocks.push_front(BlocksAtHeight::new(
            block_number,
            SmallVec::from([ClientDatabaseBlock::InMemory {
                block,
                block_details,
                beacon_chain_block_details,
            }]),
        ));
        self.switch_best_chain(ForkTip {
            number: block_number,
            root: block_root,
        });

        // The new best block shifted all block offsets by one, other blocks that reached the fork
        // pruning block offset could only become a part of the best chain with a reorg of
        // `block_confirmation_depth` blocks now (see the block lifecycle in
        // `ClientDatabaseOptions`)
        self.prune_non_canonical_blocks(options.fork_pruning_block_offset());
        self.confirm_canonical_block(block_number, options);
        self.prune_outdated_fork_tips(options);

        Ok(())
    }

    /// Insert `block`, which is not above the highest block, as a fork block.
    ///
    /// Returns whether it became the best block. That only happens if it is higher than the best
    /// block, so after [`Self::set_best_block()`].
    pub(super) fn insert_fork_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<bool, PersistBlockError> {
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();

        let block_offset = self
            .block_offset(block_number)
            .ok_or(PersistBlockError::MissingParent)?;

        // A fork block at the fork pruning block offset or deeper could only become a part of the
        // best chain with a reorg of at least `block_confirmation_depth` blocks (see the block
        // lifecycle in `ClientDatabaseOptions`), also from the best block before opening
        if self.final_block_offset(block_number) >= options.fork_pruning_block_offset() {
            return Err(PersistBlockError::OutsideAcceptableRange);
        }

        // The parent may have been pruned after block import checked it and before this write
        // lock was taken
        if !self.block_roots.contains_key(&header.prefix.parent_root) {
            return Err(PersistBlockError::MissingParent);
        }

        let beacon_chain_block_details =
            self.new_beacon_chain_block_details(&block, options.shard_confirmation_depth);

        let is_new_best = block_number > self.best_tip().number;
        let blocks_at_height = self.blocks.get_mut(block_offset).ok_or_else(|| {
            error!(
                %block_number,
                %block_offset,
                "Block offset of the fork block is missing even though its parent is known, this \
                is an implementation bug"
            );

            PersistBlockError::OutsideAcceptableRange
        })?;

        let parent_root = header.prefix.parent_root;
        self.block_roots.insert(block_root, block_number);
        blocks_at_height.forks.push(ClientDatabaseBlock::InMemory {
            block,
            block_details,
            beacon_chain_block_details,
        });

        // Forks at or below soft confirmation depth are not persisted here, such forks are only
        // imported as part of a chain that is about to become the best chain and are persisted by
        // `State::insert_new_best_block()` once it is the highest one

        let fork_tip = ForkTip {
            number: block_number,
            root: block_root,
        };
        if is_new_best {
            self.switch_best_chain(fork_tip);
        } else {
            // Block's parent is no longer a fork tip
            self.fork_tips
                .retain(|fork_tip| fork_tip.root != parent_root);
            // Insert at position 1, which means the most recent tip, which doesn't correspond to
            // the best block
            self.fork_tips.insert(1, fork_tip);
        }

        self.prune_outdated_fork_tips(options);

        Ok(is_new_best)
    }

    /// Make the block with `block_root` the best one, usually a lower one.
    ///
    /// Blocks above it stay in memory as a fork. Block offsets don't change, so the same blocks are
    /// final and confirmed as before. The next block that is higher than the best one becomes the
    /// best block.
    pub(super) fn set_best_block(
        &mut self,
        block_root: &BlockRoot,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), SetBestBlockError> {
        let block_number = *self
            .block_roots
            .get(block_root)
            .ok_or(SetBestBlockError::UnknownBlockRoot)?;

        // The block at the fork pruning block offset is the deepest one that fork blocks can have
        // as their parent
        if self.final_block_offset(block_number) > options.fork_pruning_block_offset() {
            return Err(SetBestBlockError::OutsideAcceptableRange);
        }

        self.switch_best_chain(ForkTip {
            number: block_number,
            root: *block_root,
        });

        Ok(())
    }

    /// Switch to the chain that ends with the known block `best_tip`: move its blocks to fork
    /// offset `0` and `best_tip` to the front of fork tips
    fn switch_best_chain(&mut self, best_tip: ForkTip) {
        let block_offset = self
            .block_offset(best_tip.number)
            .expect("Known block roots always have valid block offset; qed");
        let previous_best_block_offset = self
            .block_offset(self.best_tip().number)
            .expect("The best block is never above the highest block; qed");
        let are_ancestors_known = self.adjust_ancestor_block_forks(
            block_offset,
            best_tip.root,
            AncestorBlockForksWalk::UntilCanonical {
                best_block_offset: previous_best_block_offset,
            },
        );
        assert!(
            are_ancestors_known,
            "Ancestors of known blocks are known down to the oldest block; qed"
        );

        // The previous best block and the parent of `best_tip` may have descendants, then they are
        // not fork tips anymore
        let mut fork_tips = mem::take(&mut self.fork_tips);
        fork_tips.retain(|fork_tip| fork_tip.root != best_tip.root && !self.has_children(fork_tip));
        fork_tips.push_front(best_tip);
        self.fork_tips = fork_tips;
    }

    /// Whether there are blocks with `fork_tip` as their parent
    fn has_children(&self, fork_tip: &ForkTip) -> bool {
        self.block_offset(fork_tip.number)
            .and_then(|block_offset| block_offset.checked_sub(1))
            .and_then(|child_block_offset| self.blocks.get(child_block_offset))
            .is_some_and(|blocks_at_height| {
                blocks_at_height
                    .forks
                    .iter()
                    .any(|block| block.header().header().prefix.parent_root == fork_tip.root)
            })
    }

    /// Block offset of blocks with `block_number` from the highest block there was, which decides
    /// whether they are final
    fn final_block_offset(&self, block_number: BlockNumber) -> usize {
        usize::cast_from(u64::from(
            self.highest_number_ever().saturating_sub(block_number),
        ))
    }

    /// Beacon chain block details of `block` that is about to be inserted, `None` for blocks of
    /// other shards. Must be called before anything is changed for `block`.
    fn new_beacon_chain_block_details(
        &self,
        block: &Block,
        shard_confirmation_depth: BlockNumber,
    ) -> Option<BeaconChainBlockDetails> {
        let block = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(block)?;

        let mut ancestor_root = block.header.header().prefix.parent_root;
        let parent_block_offset = self
            .block_roots
            .get(&ancestor_root)
            .and_then(|&parent_number| self.block_offset(parent_number))
            .unwrap_or(usize::MAX);
        let ancestors = self
            .blocks
            .iter()
            .skip(parent_block_offset)
            .take(usize::cast_from(u64::from(shard_confirmation_depth)))
            .map_while(|blocks_at_height| {
                let ancestor_block = blocks_at_height
                    .forks
                    .iter()
                    .find(|fork_block| *fork_block.header().root() == ancestor_root)?;
                ancestor_root = ancestor_block.header().header().prefix.parent_root;

                ancestor_block.beacon_chain_block_details()
            });

        Some(BeaconChainBlockDetails::new(block.body.body(), ancestors))
    }

    /// Adjust the relative order of forks to ensure the first index always corresponds to
    /// `parent_block_root` at `first_block_offset` and its ancestors.
    ///
    /// Returns `true` on success and `false` if one of the parents was not found.
    #[must_use = "The return value indicates whether all parent blocks were found"]
    fn adjust_ancestor_block_forks(
        &mut self,
        first_block_offset: usize,
        mut parent_block_root: BlockRoot,
        walk: AncestorBlockForksWalk,
    ) -> bool {
        for (block_offset, parent_blocks) in
            self.blocks.iter_mut().enumerate().skip(first_block_offset)
        {
            if let AncestorBlockForksWalk::UpToBlockOffset { max_block_offset } = walk
                && block_offset > max_block_offset
            {
                break;
            }

            let Some(fork_offset_parent_block_root) = parent_blocks
                .forks
                .iter()
                .enumerate()
                .find_map(|(fork_offset, fork_block)| {
                    let fork_header = fork_block.header().header();
                    if *fork_header.root() == parent_block_root {
                        Some((fork_offset, fork_header.prefix.parent_root))
                    } else {
                        None
                    }
                })
            else {
                return false;
            };

            let fork_offset;
            (fork_offset, parent_block_root) = fork_offset_parent_block_root;

            if let AncestorBlockForksWalk::UntilCanonical { best_block_offset } = walk
                && fork_offset == 0
                && block_offset >= best_block_offset
            {
                // All older ancestors are already at fork offset `0` too
                break;
            }

            parent_blocks.forks.swap(0, fork_offset);
        }

        true
    }

    /// Prune outdated fork tips that are too deep and have not been updated for a long time.
    ///
    /// Does nothing while there are blocks above the best block, they may be needed again soon.
    ///
    /// Note that actual headers, blocks and MMRs could remain if they are currently used by
    /// something or were already persisted on disk. With persisted blocks specifically, RAM usage
    /// implications are minimal, and we wouldn't want to re-download already stored blocks in case
    /// they end up being necessary later.
    fn prune_outdated_fork_tips(&mut self, options: &ClientDatabaseInnerOptions) {
        let best_number = self.best_tip().number;
        if best_number < self.highest_number() {
            return;
        }

        // These forks are just candidates because they will not be pruned if the reference count is
        // not 1, indicating they are still in use by something
        let mut candidate_forks_to_remove = Vec::with_capacity(options.max_fork_tips.get());

        // Prune forks that are too far away from the best block
        self.fork_tips.retain(|fork_tip| {
            if best_number - fork_tip.number > options.max_fork_tip_distance {
                candidate_forks_to_remove.push(*fork_tip);
                false
            } else {
                true
            }
        });
        // Prune forks that exceed the maximum number of forks
        if self.fork_tips.len() > options.max_fork_tips.get() {
            self.fork_tips
                .drain(options.max_fork_tips.get()..)
                .collect_into(&mut candidate_forks_to_remove);
        }

        // Prune all possible candidates
        candidate_forks_to_remove
            .retain(|fork_tip| !self.prune_outdated_fork(best_number, fork_tip));
        // Return those that were not pruned back to the list of tips
        self.fork_tips.extend(candidate_forks_to_remove);
    }

    /// Returns `true` if the tip was pruned successfully and `false` if it should be returned to
    /// the list of fork tips
    #[must_use = "The return value indicates whether the fork tip was pruned"]
    fn prune_outdated_fork(&mut self, best_number: BlockNumber, fork_tip: &ForkTip) -> bool {
        let block_offset = usize::cast_from(u64::from(best_number - fork_tip.number));

        // Prune fork top and all its ancestors that are not used
        let mut block_root_to_prune = fork_tip.root;
        let mut pruned_tip = false;
        for block_offset in block_offset.. {
            let Some(fork_blocks) = self
                .blocks
                .get_mut(block_offset)
                .map(|blocks_at_height| &mut blocks_at_height.forks)
            else {
                if !pruned_tip {
                    error!(
                        %best_number,
                        ?fork_tip,
                        block_offset,
                        "Fork tip to prune is deeper than stored blocks, this is an implementation \
                        bug"
                    );
                }
                // No forks left to prune
                break;
            };

            if fork_blocks.len() == 1 {
                if !pruned_tip {
                    error!(
                        %best_number,
                        ?fork_tip,
                        block_offset,
                        "Fork tip to prune is the only block at its block offset, this is an \
                        implementation bug"
                    );
                }

                // No forks left to prune
                break;
            }

            let Some((fork_offset, block)) = fork_blocks
                .iter()
                .enumerate()
                // Skip ancestor of the best block, it is certainly not a fork to be pruned
                .skip(1)
                .find(|(_fork_offset, block)| *block.header().root() == block_root_to_prune)
            else {
                if !pruned_tip {
                    error!(
                        %best_number,
                        ?fork_tip,
                        block_offset,
                        "Fork tip to prune is not among fork blocks at its block offset, this is \
                        an implementation bug"
                    );
                }

                // Nothing left to prune
                break;
            };

            let header = block.header();

            // More than one instance means something somewhere is using this block, children are
            // not counted here and are checked separately below
            if header.ref_count() > 1 {
                break;
            }

            // Blocks that are already persisted or being written
            #[expect(
                clippy::rest_pattern_accessible_field,
                reason = "Do not care about fields"
            )]
            match block {
                ClientDatabaseBlock::InMemory { .. } => {
                    // Prune
                }
                ClientDatabaseBlock::Writing { .. }
                | ClientDatabaseBlock::Persisted { .. }
                | ClientDatabaseBlock::PersistedConfirmed { .. } => {
                    // On disk or about to be, keep it in memory for later, but prune the tip
                    pruned_tip = true;
                    break;
                }
            }

            let parent_root = header.header().prefix.parent_root;
            self.block_roots.remove(&block_root_to_prune);
            fork_blocks.swap_remove(fork_offset);

            pruned_tip = true;

            // The parent is still needed by its other children
            if fork_blocks
                .iter()
                .any(|fork_block| fork_block.header().header().prefix.parent_root == parent_root)
            {
                break;
            }

            block_root_to_prune = parent_root;
        }

        pruned_tip
    }

    /// Confirm the block at block offset `block_confirmation_depth`.
    ///
    /// The block at that block offset must be an ancestor of the block at `best_number` that was
    /// just added, other blocks at that block offset were pruned by
    /// [`Self::prune_non_canonical_blocks()`] at
    /// [`ClientDatabaseInnerOptions::fork_pruning_block_offset()`] already.
    fn confirm_canonical_block(
        &mut self,
        best_number: BlockNumber,
        options: &ClientDatabaseInnerOptions,
    ) {
        // Blocks keep their `BlockDetails` in memory until they are confirmed here, and
        // `ChainInfo::header_with_details()` only returns them from memory. Block import needs them
        // for the parent of every block it imports. Fork blocks are only accepted above the fork
        // pruning block offset, so their parents are at most at it, which is exactly what is left
        // in memory:
        //
        // block offset                        block details
        // 0 ..= block_confirmation_depth - 2  in memory, fork blocks and their parents
        // block_confirmation_depth - 1        in memory, parents of the deepest fork blocks
        // block_confirmation_depth            dropped from memory here
        let block_offset = usize::cast_from(u64::from(options.block_confirmation_depth));

        let Some(fork_blocks) = self
            .blocks
            .get_mut(block_offset)
            .map(|blocks_at_height| &mut blocks_at_height.forks)
        else {
            // Nothing to confirm yet
            return;
        };

        // Mark the canonical block as confirmed
        let Some(canonical_block) = fork_blocks.first_mut() else {
            error!(
                %best_number,
                block_offset,
                "Have not found a canonical block to confirm, this is an implementation bug"
            );
            return;
        };

        replace_with_or_abort(canonical_block, |block| {
            #[expect(
                clippy::rest_pattern_accessible_field,
                reason = "Do not need other fields"
            )]
            match block {
                ClientDatabaseBlock::InMemory { .. } | ClientDatabaseBlock::Writing { .. } => {
                    // Not persisted yet, the worker confirms it once its write finishes
                    block
                }
                ClientDatabaseBlock::Persisted {
                    header,
                    block_details: _,
                    beacon_chain_block_details,
                    write_location,
                } => ClientDatabaseBlock::PersistedConfirmed {
                    header,
                    beacon_chain_block_details,
                    write_location,
                },
                ClientDatabaseBlock::PersistedConfirmed { .. } => {
                    error!(
                        %best_number,
                        block_offset,
                        header = ?block.header(),
                        "Block to be confirmed must not be confirmed yet, this is an \
                        implementation bug"
                    );
                    block
                }
            }
        });
    }

    /// Prune blocks other than the one at fork offset `0` at `block_offset` with their descendants
    fn prune_non_canonical_blocks(&mut self, block_offset: usize) {
        let Some(blocks_at_height) = self.blocks.get_mut(block_offset) else {
            return;
        };

        let mut block_roots_to_prune = blocks_at_height
            .forks
            .drain(1..)
            .map(|block| *block.header().root())
            .collect::<Vec<_>>();
        let mut current_block_offset = block_offset;
        while !block_roots_to_prune.is_empty() {
            // Prune fork tips (if any)
            self.fork_tips
                .retain(|fork_tip| !block_roots_to_prune.contains(&fork_tip.root));

            // Prune removed block roots
            for block_root in &block_roots_to_prune {
                self.block_roots.remove(block_root);
            }

            // Block offset for direct descendants
            if let Some(next_block_offset) = current_block_offset.checked_sub(1) {
                current_block_offset = next_block_offset;
            } else {
                // Reached the tip
                break;
            }

            let blocks_at_height = self
                .blocks
                .get_mut(current_block_offset)
                .expect("Lower block offset always exists; qed");

            // Collect descendants of pruned blocks to prune them next
            block_roots_to_prune = blocks_at_height
                .forks
                .extract_if(.., |block| {
                    let header = block.header().header();

                    block_roots_to_prune.contains(&header.prefix.parent_root)
                })
                .map(|block| *block.header().root())
                .collect();
        }
    }

    /// Confirmed block number, `None` without blocks or if no block is confirmed yet
    pub(super) fn confirmed_number(
        &self,
        block_confirmation_depth: BlockNumber,
    ) -> Option<BlockNumber> {
        self.blocks
            .front()?
            .number
            .checked_sub(block_confirmation_depth)
    }

    /// Drop blocks with block numbers below `retention_horizon`, oldest first.
    ///
    /// Stops at a block that is not written yet or is still referenced, reporting the latter as an
    /// error.
    ///
    /// `retention_horizon` must not be above the best block number, so the best block is kept.
    pub(crate) fn drop_blocks_below(&mut self, retention_horizon: BlockNumber) {
        while let Some(blocks_at_height) = self.blocks.back() {
            if blocks_at_height.number >= retention_horizon {
                break;
            }

            for block in &blocks_at_height.forks {
                #[expect(
                    clippy::rest_pattern_accessible_field,
                    reason = "Do not need other fields"
                )]
                if matches!(
                    block,
                    ClientDatabaseBlock::InMemory { .. } | ClientDatabaseBlock::Writing { .. }
                ) {
                    return;
                }

                let header = block.header();
                // More than one instance means something somewhere is using this block
                if header.ref_count() > 1 {
                    let block_root = *header.root();
                    if self.referenced_block_below_horizon != Some(block_root) {
                        error!(
                            block_number = %header.header().prefix.number,
                            %block_root,
                            %retention_horizon,
                            "Block below the retention horizon is still referenced, this is an \
                            implementation bug"
                        );
                        self.referenced_block_below_horizon = Some(block_root);
                    }
                    return;
                }
            }

            let blocks_at_height = self
                .blocks
                .pop_back()
                .expect("Checked to be present above; qed");
            for block in &blocks_at_height.forks {
                self.block_roots.remove(&*block.header().root());
            }
        }
    }

    /// Add a block replayed from `write_location`, keeping only the starting block and its
    /// descendants (see [`ClientDatabase::open()`]).
    ///
    /// `best_number` is the best block number the block recorded when it was written. It is only
    /// kept (see [`Self::replayed_best_number`]) for a block at the highest block number so far:
    /// the best block after replay is that block or was written after it, so it descends from the
    /// same blocks that were final then. The best block may have been written before a block at a
    /// lower block number, on a fork pruned before that block was written.
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    pub(super) fn add_replayed_block(
        &mut self,
        header: Block::Header,
        block_details: BlockDetails,
        beacon_chain_block_details: Option<BeaconChainBlockDetails>,
        write_location: WriteLocation,
        best_number: BlockNumber,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), ClientDatabaseError> {
        let page_offset = write_location.page_offset;
        let block_root = *header.root();
        let block_number = header.header().prefix.number;
        let parent_root = header.header().prefix.parent_root;

        // Replaying a block again would add it as its own fork, pruning of which would also remove
        // the original block with its descendants
        if self.block_roots.contains_key(&block_root) {
            return Err(ClientDatabaseError::InvalidStorageItem {
                storage_item: "block",
                page_offset,
                error: InvalidStorageItemError::BlockAlreadyKnown { block_root },
            });
        }

        let mut maybe_best_number = self
            .blocks
            .front()
            .map(|blocks_at_height| blocks_at_height.number);

        // A block other than block 1 replaces block 0, like in `ClientDatabase::persist_block()`
        // when syncing on top of a fresh database
        if maybe_best_number == Some(BlockNumber::ZERO) && block_number != BlockNumber::ONE {
            self.blocks.clear();
            self.block_roots.clear();
            self.replayed_best_number = BlockNumber::ZERO;
            maybe_best_number = None;
        }

        let block_offset = if let Some(best_number) = maybe_best_number {
            // Only descendants of the starting block are kept
            let Some(&parent_number) = self.block_roots.get(&parent_root) else {
                return Ok(());
            };
            if block_number != parent_number + BlockNumber::ONE {
                return Err(ClientDatabaseError::InvalidStorageItem {
                    storage_item: "block",
                    page_offset,
                    error: InvalidStorageItemError::BlockNumberDoesNotFollowParent {
                        block_number,
                        parent_number,
                    },
                });
            }

            if let Some(block_offset) = best_number.checked_sub(block_number) {
                usize::cast_from(u64::from(block_offset))
            } else {
                self.blocks
                    .push_front(BlocksAtHeight::new(block_number, SmallVec::new()));
                // Will insert a new block at the front
                0
            }
        } else {
            // The starting block
            self.blocks
                .push_front(BlocksAtHeight::new(block_number, SmallVec::new()));
            // Will insert a new block at the front
            0
        };

        if block_offset == 0 {
            self.replayed_best_number = self.replayed_best_number.max(best_number);
        }

        let block_forks = &mut self
            .blocks
            .get_mut(block_offset)
            .expect("Parent is one block offset deeper or it was just added; qed")
            .forks;
        self.block_roots.insert(block_root, block_number);

        // Push a new block to the end of the list, we'll fix it up later
        block_forks.push(ClientDatabaseBlock::Persisted {
            header,
            block_details,
            beacon_chain_block_details,
            write_location,
        });

        // If a new block was inserted, prune forks and confirm a new canonical block to prune extra
        // in-memory information, like `Self::insert_new_best_block()` does (see the block
        // lifecycle in `ClientDatabaseOptions`)
        if block_offset == 0 && block_forks.len() == 1 {
            // Deeper block offsets only have a single block, so ancestor walks stop there
            let fork_pruning_block_offset = options.fork_pruning_block_offset();

            // Block forks are in the order they were kept in rather than in canonical order
            // here. Any block at a new highest block number descends from the only block that was
            // left at the fork pruning block offset when it was written, so the forks are adjusted
            // towards the block just read first.
            if self
                .blocks
                .get(fork_pruning_block_offset)
                .is_some_and(|blocks_at_height| blocks_at_height.forks.len() > 1)
            {
                if !self.adjust_ancestor_block_forks(
                    0,
                    block_root,
                    AncestorBlockForksWalk::UpToBlockOffset {
                        max_block_offset: fork_pruning_block_offset,
                    },
                ) {
                    return Err(ClientDatabaseError::FailedToAdjustAncestorBlockForks {
                        block_number,
                    });
                }

                self.prune_non_canonical_blocks(fork_pruning_block_offset);
            }

            self.confirm_canonical_block(block_number, options);
        }

        Ok(())
    }

    /// Finish replay (see [`ClientDatabase::open()`]): record `written_blocks` of all replayed
    /// blocks by block number at their heights (see [`Self::blocks`]), adjust forks towards the
    /// best block, the last block kept at the highest block number, prune other blocks that were
    /// final before opening (see [`Self::replayed_best_number`]) and make the best block the only
    /// fork tip, or insert `genesis_block` as the first block (see [`Self::insert_first_block()`])
    /// if no block was kept
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    pub(super) fn finish_replay(
        &mut self,
        written_blocks: &HashMap<BlockNumber, WrittenBlocks>,
        genesis_block: Block,
        genesis_system_contract_states: Arc<[ContractSlotState]>,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), ClientDatabaseError> {
        for blocks_at_height in &mut self.blocks {
            blocks_at_height.written = written_blocks
                .get(&blocks_at_height.number)
                .copied()
                .unwrap_or_default();
        }

        if let Some(best_block) = self.blocks.front().and_then(|blocks_at_height| {
            // The best block is the last block kept at the highest block number, block forks are
            // in the order they were kept in
            blocks_at_height.forks.last()
        }) {
            // Type inference is not working here for some reason
            let header: &Block::Header = best_block.header();
            let header = header.header();
            let block_number = header.prefix.number;
            let block_root = *header.root();

            // Block forks are in the order they were kept in, so all block offsets that may have
            // forks are adjusted
            if !self.adjust_ancestor_block_forks(
                0,
                block_root,
                AncestorBlockForksWalk::UpToBlockOffset {
                    max_block_offset: options.fork_pruning_block_offset(),
                },
            ) {
                return Err(ClientDatabaseError::FailedToAdjustAncestorBlockForks { block_number });
            }

            // Blocks that were final before opening stay final, deeper block offsets have no forks
            // already
            let fork_pruning_block_offset = options.fork_pruning_block_offset();
            let first_final_block_offset = usize::cast_from(
                u64::from(block_number)
                    .saturating_add(u64::cast_from(fork_pruning_block_offset))
                    .saturating_sub(u64::from(self.replayed_best_number)),
            );
            for block_offset in first_final_block_offset..fork_pruning_block_offset {
                self.prune_non_canonical_blocks(block_offset);
            }

            // Store the best block as the first and only fork tip
            self.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
        } else {
            // If the database is empty, initialize everything with the genesis block
            let block_root = *genesis_block.header().header().root();
            self.insert_first_block(
                genesis_block,
                BlockDetails {
                    system_contract_states: genesis_system_contract_states,
                    mmr_with_block: Arc::new({
                        let mut mmr = BlockMerkleMountainRange::new();
                        mmr.add_leaf(&block_root);
                        mmr
                    }),
                },
            );
        }

        Ok(())
    }

    /// Block offsets at which [`Self::start_writing_blocks()`] writes blocks in memory
    /// ([`ClientDatabaseBlock::InMemory`]): from `writing_depth` up to the first block offset
    /// without blocks in memory
    fn writing_block_offsets(&self, writing_depth: BlockNumber) -> Range<usize> {
        let writing_depth = usize::cast_from(u64::from(writing_depth));
        let num_writing_block_offsets = self
            .blocks
            .iter()
            .skip(writing_depth)
            .take_while(|blocks_at_height| {
                blocks_at_height
                    .forks
                    .iter()
                    .any(ClientDatabaseBlock::is_in_memory)
            })
            .count();

        writing_depth..writing_depth + num_writing_block_offsets
    }

    /// Move blocks in memory at [`Self::writing_block_offsets()`] to
    /// [`ClientDatabaseBlock::Writing`], record them at their heights (see [`Self::blocks`]) with
    /// the orphaned blocks they add and return them in the order they are written, with the best
    /// block number
    pub(super) fn start_writing_blocks(&mut self, writing_depth: BlockNumber) -> Vec<BlockToWrite> {
        // Blocks that were final before opening are still final
        let best_number = self.highest_number_ever();
        let mut blocks_to_write = Vec::new();
        for block_offset in self.writing_block_offsets(writing_depth) {
            let num_blocks_to_write_before = blocks_to_write.len();
            let blocks_at_height = self
                .blocks
                .get_mut(block_offset)
                .expect("Writing block offsets have blocks; qed");

            for fork_block in &mut blocks_at_height.forks {
                replace_with_or_abort(fork_block, |fork_block| {
                    let ClientDatabaseBlock::InMemory {
                        block,
                        block_details,
                        beacon_chain_block_details,
                    } = fork_block
                    else {
                        return fork_block;
                    };

                    blocks_to_write.push(BlockToWrite::new(
                        &block,
                        &block_details,
                        beacon_chain_block_details.as_ref(),
                        best_number,
                    ));
                    ClientDatabaseBlock::Writing {
                        block,
                        block_details,
                        beacon_chain_block_details,
                    }
                });
            }

            // In the order they are written, see below
            for block_to_write in blocks_to_write
                .iter_mut()
                .skip(num_blocks_to_write_before)
                .rev()
            {
                // `num_pages()` is `None` only for a storage item too large to write, which takes
                // no space
                if let Some(num_pages) = block_to_write.num_pages() {
                    block_to_write.num_orphaned_pages = blocks_at_height.written.add(num_pages);
                }
            }
        }

        // Blocks are written from older to newer: the deepest block offset first and within each
        // block offset the canonical block at fork offset `0` last. Writing block offsets stop at
        // the first block offset without blocks to write, so a block is never written before its
        // parent. `ClientDatabase::open()` relies on this order.
        blocks_to_write.reverse();

        blocks_to_write
    }

    /// The number of pages of orphaned blocks that [`Self::start_writing_blocks()`] would add
    /// writing blocks at `writing_depth`.
    ///
    /// Builds the storage items of blocks at heights that would have more than one written block.
    pub(super) fn num_orphaned_pages_to_write(&self, writing_depth: BlockNumber) -> u64 {
        let mut num_orphaned_pages = 0_u64;
        for block_offset in self.writing_block_offsets(writing_depth) {
            let blocks_at_height = self
                .blocks
                .get(block_offset)
                .expect("Writing block offsets have blocks; qed");

            // A single block to write at a height without written blocks adds no orphaned blocks
            if blocks_at_height.written.num_blocks == 0
                && blocks_at_height
                    .forks
                    .iter()
                    .filter(|fork_block| fork_block.is_in_memory())
                    .count()
                    == 1
            {
                continue;
            }

            let mut written = blocks_at_height.written;
            // In the order `Self::start_writing_blocks()` writes them
            for fork_block in blocks_at_height.forks.iter().rev() {
                // `num_pages()` is `None` only for a storage item too large to write, which takes
                // no space. The best block number doesn't change the number of pages.
                if let ClientDatabaseBlock::InMemory {
                    block,
                    block_details,
                    beacon_chain_block_details,
                } = fork_block
                    && let Some(num_pages) = BlockToWrite::new(
                        block,
                        block_details,
                        beacon_chain_block_details.as_ref(),
                        BlockNumber::ZERO,
                    )
                    .num_pages()
                {
                    // Saturates far beyond any budget
                    num_orphaned_pages =
                        num_orphaned_pages.saturating_add(u64::from(written.add(num_pages)));
                }
            }
        }

        num_orphaned_pages
    }

    /// Mark the block with `block_root` at `block_number` as persisted at `write_location` once its
    /// write finished. At block offset `block_confirmation_depth` and deeper it is confirmed right
    /// away, since [`Self::confirm_canonical_block()`] skipped it while it was in memory.
    ///
    /// Does nothing if the block was pruned in the meantime.
    pub(super) fn persist_written_block(
        &mut self,
        block_root: &BlockRoot,
        block_number: BlockNumber,
        write_location: WriteLocation,
        block_confirmation_depth: BlockNumber,
    ) {
        let Some(block_offset) = self.block_offset(block_number) else {
            return;
        };
        let is_confirmed = block_offset >= usize::cast_from(u64::from(block_confirmation_depth));
        let Some(block) = self
            .blocks
            .get_mut(block_offset)
            .and_then(|blocks_at_height| {
                blocks_at_height
                    .forks
                    .iter_mut()
                    .find(|fork_block| *fork_block.header().root() == *block_root)
            })
        else {
            return;
        };

        replace_with_or_abort(block, |block| {
            let ClientDatabaseBlock::Writing {
                block,
                block_details,
                beacon_chain_block_details,
            } = block
            else {
                return block;
            };
            let (header, _body) = block.split();

            if is_confirmed {
                ClientDatabaseBlock::PersistedConfirmed {
                    header,
                    beacon_chain_block_details,
                    write_location,
                }
            } else {
                ClientDatabaseBlock::Persisted {
                    header,
                    block_details,
                    beacon_chain_block_details,
                    write_location,
                }
            }
        });
    }

    /// Blocks by block offset and fork offset
    #[cfg(test)]
    pub(crate) fn blocks(&self) -> Vec<&[ClientDatabaseBlock<Block>]> {
        self.blocks
            .iter()
            .map(|blocks_at_height| blocks_at_height.forks.as_slice())
            .collect()
    }

    /// Fork tips, the best block first
    #[cfg(test)]
    pub(crate) fn fork_tips(&self) -> &VecDeque<ForkTip> {
        &self.fork_tips
    }

    /// Block with `block_root`, for tests that change it directly
    #[cfg(test)]
    pub(crate) fn block_mut(
        &mut self,
        block_root: &BlockRoot,
    ) -> Option<&mut ClientDatabaseBlock<Block>> {
        self.blocks
            .iter_mut()
            .flat_map(|blocks_at_height| &mut blocks_at_height.forks)
            .find(|block| *block.header().root() == *block_root)
    }
}
