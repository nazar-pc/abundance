//! Tree of blocks in memory, see the block lifecycle in [`ClientDatabaseOptions`]
//!
//! [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions

use crate::storage_backend_adapter::WriteLocation;
use crate::worker::BlockToWrite;
use crate::{ClientDatabaseError, ClientDatabaseInnerOptions, InvalidStorageItemError};
use ab_client_api::{BlockDetails, ContractSlotState, PersistBlockError, ShardSegmentRoot};
use ab_core_primitives::block::body::BeaconChainBody;
use ab_core_primitives::block::header::GenericBlockHeader;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::trees::BlockMerkleMountainRange;
use replace_with::replace_with_or_abort;
use smallvec::{SmallVec, smallvec};
use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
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
    /// Stop at the first ancestor that is already at fork offset `0`, relies on the invariant
    /// documented on [`BlockTree::blocks`]
    UntilCanonical,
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
    pub(crate) fn from_body(body: &BeaconChainBody<'_>) -> Self {
        let shard_segment_roots = body
            .intermediate_shard_blocks()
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
                            })
                    });

                own_segments.chain(child_shard_segment_roots)
            })
            .collect();

        Self {
            shard_segment_roots,
        }
    }
}

/// Client database block contains details about the block state in the database.
///
/// A block starts [`Self::InMemory`]. Once it is soft-confirmed (see `soft_confirmation_depth` in
/// [`ClientDatabaseOptions`]), it is sent to the worker and is
/// [`Self::Writing`] until its write finishes, then it is [`Self::Persisted`]. Later, at block
/// offset `block_confirmation_depth` (see the block lifecycle in [`ClientDatabaseOptions`]), it is
/// [`Self::PersistedConfirmed`] and its [`BlockDetails`] are dropped from memory, they are only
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

/// Tree of blocks in memory, from the oldest block to the best block and the tips of other forks
#[derive(Debug)]
pub(crate) struct BlockTree<Block>
where
    Block: GenericOwnedBlock,
{
    /// Tips of forks that have no descendants.
    ///
    /// The current best block is at the front, the rest are in the order from most recently
    /// updated towards the front to least recently at the back.
    fork_tips: VecDeque<ForkTip>,
    /// Map from block root to block number.
    ///
    /// Is meant to be used in conjunction with `blocks`, where the block number gives the block
    /// offset relative to the best block.
    block_roots: HashMap<BlockRoot, BlockNumber, BuildHasherDefault<BlockRootHasher>>,
    /// List of blocks with the newest at the front.
    ///
    /// The first element of the first entry corresponds to the best block.
    ///
    /// It is expected that in most block numbers there will be exactly one block, some two,
    /// anything more than that will be very rare. The list of forks for a block number is
    /// organized in such a way that the first entry at every block number corresponds to the
    /// canonical version of the blockchain at any point in time.
    ///
    /// In other words, except while reading blocks in [`ClientDatabase::open()`], the block at
    /// block offset `n + 1` and fork offset `0` is always the parent of the block at block offset
    /// `n` and fork offset `0`. New best blocks establish this with
    /// [`Self::adjust_ancestor_block_forks()`], other blocks are only appended at fork
    /// offset `1` or higher, and pruning never removes the block at fork offset `0`. Block offset
    /// [`ClientDatabaseInnerOptions::fork_pruning_block_offset()`] and deeper ones have no forks.
    ///
    /// A position within this data structure is called "block offset". This is an ephemeral value
    /// and changes as new best blocks are added. Blocks at the same height are collectively called
    /// "block forks" and the position of the block within the same block height is called
    /// "fork offset". While fork offset `0` always corresponds to the canonical version of the
    /// blockchain, other offsets are not guaranteed to follow any particular ordering rules.
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    blocks: VecDeque<SmallVec<[ClientDatabaseBlock<Block>; 2]>>,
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
        self.blocks
            .front()
            .expect("The best block is always present; qed")
            .first()
            .expect("The best block is always present; qed")
    }

    /// Block with `block_root`
    pub(crate) fn block(&self, block_root: &BlockRoot) -> Option<&ClientDatabaseBlock<Block>> {
        let block_number = *self.block_roots.get(block_root)?;
        let block_offset = self
            .best_tip()
            .number
            .checked_sub(block_number)
            .expect("Known block roots always have valid block offset; qed");

        let block = usize::try_from(u64::from(block_offset))
            .ok()
            .and_then(|block_offset| self.blocks.get(block_offset))
            .expect("Valid block offsets always have block entries; qed")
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
        let best_number = self.best_tip().number;

        let ancestor_block_offset =
            u64::from(best_number.checked_sub(ancestor_block_number)?) as usize;
        let ancestor_block_candidates = self.blocks.get(ancestor_block_offset)?;

        let descendant_block_number = *self.block_roots.get(descendant_block_root)?;
        if ancestor_block_number > descendant_block_number {
            return None;
        }
        let descendant_block_offset =
            u64::from(best_number.checked_sub(descendant_block_number)?) as usize;

        // Range of blocks where the first item is expected to contain a descendant
        let mut blocks_range_iter = self.blocks.iter().enumerate().skip(descendant_block_offset);

        let (_offset, descendant_block_candidates) = blocks_range_iter.next()?;
        let descendant_block = descendant_block_candidates
            .iter()
            .find(|block| &*block.header().root() == descendant_block_root)?;

        if ancestor_block_number == descendant_block_number {
            return Some(descendant_block);
        }

        // If there are no forks at this level, then this is the canonical chain and ancestor
        // block number we're looking for is the first block at the corresponding block number.
        // Similarly, if there is just a single ancestor candidate and descendant exists, it must be
        // the one we care about.
        if descendant_block_candidates.len() == 1 || ancestor_block_candidates.len() == 1 {
            return ancestor_block_candidates.first();
        }

        let mut parent_block_root = &descendant_block.header().header().prefix.parent_root;

        // Iterate over the blocks following descendant until ancestor is reached
        for (block_offset, parent_candidates) in blocks_range_iter {
            let parent_block = parent_candidates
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

    /// Whether the block with `block_root` is in memory
    #[inline(always)]
    pub(crate) fn contains(&self, block_root: &BlockRoot) -> bool {
        self.block_roots.contains_key(block_root)
    }

    /// The oldest block on the best chain
    #[inline(always)]
    pub(super) fn oldest_block(&self) -> Option<&ClientDatabaseBlock<Block>> {
        self.blocks.back()?.first()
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
            .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
        self.blocks
            .push_front(smallvec![ClientDatabaseBlock::InMemory {
                block,
                block_details,
                beacon_chain_block_details,
            }]);
    }

    /// Insert `block` as the new best block, then prune and confirm blocks (see the block lifecycle
    /// in [`ClientDatabaseOptions`]) and prune outdated fork tips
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

        // Adjust the relative order of forks to ensure the first index always corresponds to
        // ancestors of the new best block
        if !self.adjust_ancestor_block_forks(parent_root, AncestorBlockForksWalk::UntilCanonical) {
            return Err(PersistBlockError::MissingParent);
        }

        // Store new block in the state
        {
            for (index, fork_tip) in self.fork_tips.iter_mut().enumerate() {
                // Block's parent is no longer a fork tip, remove it
                if fork_tip.root == parent_root {
                    self.fork_tips.remove(index);
                    break;
                }
            }

            self.fork_tips.push_front(ForkTip {
                number: block_number,
                root: block_root,
            });
            self.block_roots.insert(block_root, block_number);
            let beacon_chain_block_details =
                <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
                    .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
            self.blocks
                .push_front(smallvec![ClientDatabaseBlock::InMemory {
                    block,
                    block_details,
                    beacon_chain_block_details,
                }]);
        }

        // The new best block shifted all block offsets by one, other blocks that reached the fork
        // pruning block offset could only become a part of the best chain with a reorg of
        // `block_confirmation_depth` blocks now (see the block lifecycle in
        // `ClientDatabaseOptions`)
        self.prune_non_canonical_blocks(options.fork_pruning_block_offset());
        self.confirm_canonical_block(block_number, options);
        self.prune_outdated_fork_tips(block_number, options);

        Ok(())
    }

    /// Insert `block`, which is not the new best block, as a fork block
    pub(super) fn insert_fork_block(
        &mut self,
        block: Block,
        block_details: BlockDetails,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), PersistBlockError> {
        let best_number = self.best_tip().number;
        let header = block.header().header();
        let block_number = header.prefix.number;
        let block_root = *header.root();

        let block_offset = u64::from(
            best_number
                .checked_sub(block_number)
                .ok_or(PersistBlockError::MissingParent)?,
        ) as usize;

        // A fork block at the fork pruning block offset or deeper could only become a part of the
        // best chain with a reorg of at least `block_confirmation_depth` blocks (see the block
        // lifecycle in `ClientDatabaseOptions`), also from the best block before opening
        let replayed_block_offset =
            u64::from(self.replayed_best_number.saturating_sub(block_number)) as usize;
        if block_offset.max(replayed_block_offset) >= options.fork_pruning_block_offset() {
            return Err(PersistBlockError::OutsideAcceptableRange);
        }

        // The parent may have been pruned after block import checked it and before this write
        // lock was taken
        if !self.block_roots.contains_key(&header.prefix.parent_root) {
            return Err(PersistBlockError::MissingParent);
        }

        let block_forks = self.blocks.get_mut(block_offset).ok_or_else(|| {
            error!(
                %block_number,
                %block_offset,
                "Block offset of the fork block is missing even though its parent is known, this \
                is an implementation bug"
            );

            PersistBlockError::OutsideAcceptableRange
        })?;

        for (index, fork_tip) in self.fork_tips.iter_mut().enumerate() {
            // Block's parent is no longer a fork tip, remove it
            if fork_tip.root == header.prefix.parent_root {
                self.fork_tips.remove(index);
                break;
            }
        }

        // Insert at position 1, which means the most recent tip, which doesn't correspond to
        // the best block
        self.fork_tips.insert(
            1,
            ForkTip {
                number: block_number,
                root: block_root,
            },
        );
        self.block_roots.insert(block_root, block_number);
        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBlock>(&block)
            .map(|block| BeaconChainBlockDetails::from_body(block.body.body()));
        block_forks.push(ClientDatabaseBlock::InMemory {
            block,
            block_details,
            beacon_chain_block_details,
        });

        // Forks at or below soft confirmation depth are not persisted here, such forks are only
        // imported as part of a chain that is about to become the best chain and are persisted by
        // `State::insert_new_best_block()` once it does

        self.prune_outdated_fork_tips(best_number, options);

        Ok(())
    }

    /// Adjust the relative order of forks to ensure the first index always corresponds to
    /// `parent_block_root` and its ancestors.
    ///
    /// Returns `true` on success and `false` if one of the parents was not found.
    #[must_use = "The return value indicates whether all parent blocks were found"]
    fn adjust_ancestor_block_forks(
        &mut self,
        mut parent_block_root: BlockRoot,
        walk: AncestorBlockForksWalk,
    ) -> bool {
        for (block_offset, parent_blocks) in self.blocks.iter_mut().enumerate() {
            if let AncestorBlockForksWalk::UpToBlockOffset { max_block_offset } = walk
                && block_offset > max_block_offset
            {
                break;
            }

            let Some(fork_offset_parent_block_root) =
                parent_blocks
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

            if fork_offset == 0 && matches!(walk, AncestorBlockForksWalk::UntilCanonical) {
                // All older ancestors are already at fork offset `0` too
                break;
            }

            parent_blocks.swap(0, fork_offset);
        }

        true
    }

    /// Prune outdated fork tips that are too deep and have not been updated for a long time.
    ///
    /// Note that actual headers, blocks and MMRs could remain if they are currently used by
    /// something or were already persisted on disk. With persisted blocks specifically, RAM usage
    /// implications are minimal, and we wouldn't want to re-download already stored blocks in case
    /// they end up being necessary later.
    fn prune_outdated_fork_tips(
        &mut self,
        best_number: BlockNumber,
        options: &ClientDatabaseInnerOptions,
    ) {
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
        let block_offset = u64::from(best_number - fork_tip.number) as usize;

        // Prune fork top and all its ancestors that are not used
        let mut block_root_to_prune = fork_tip.root;
        let mut pruned_tip = false;
        for block_offset in block_offset.. {
            let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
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
        let block_offset = u64::from(options.block_confirmation_depth) as usize;

        let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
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
        let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
            return;
        };

        let mut block_roots_to_prune = fork_blocks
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

            let fork_blocks = self
                .blocks
                .get_mut(current_block_offset)
                .expect("Lower block offset always exists; qed");

            // Collect descendants of pruned blocks to prune them next
            block_roots_to_prune = fork_blocks
                .drain_filter(|block| {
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
            .first()?
            .header()
            .header()
            .prefix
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
        while let Some(block_forks) = self.blocks.back() {
            let Some(oldest_block) = block_forks.first() else {
                break;
            };
            if oldest_block.header().header().prefix.number >= retention_horizon {
                break;
            }

            for block in block_forks {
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

            for block in self
                .blocks
                .pop_back()
                .expect("Checked to be present above; qed")
            {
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
            .and_then(|block_forks| block_forks.first())
            .map(|best_block| {
                // Type inference is not working here for some reason
                let header: &Block::Header = best_block.header();

                header.header().prefix.number
            });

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
                usize::try_from(u64::from(block_offset))
                    .expect("Smaller than the block offset of the parent in memory; qed")
            } else {
                self.blocks.push_front(SmallVec::new());
                // Will insert a new block at the front
                0
            }
        } else {
            // The starting block
            self.blocks.push_front(SmallVec::new());
            // Will insert a new block at the front
            0
        };

        if block_offset == 0 {
            self.replayed_best_number = self.replayed_best_number.max(best_number);
        }

        let block_forks = self
            .blocks
            .get_mut(block_offset)
            .expect("Parent is one block offset deeper or it was just added; qed");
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
                .is_some_and(|block_forks| block_forks.len() > 1)
            {
                if !self.adjust_ancestor_block_forks(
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

    /// Finish replay (see [`ClientDatabase::open()`]): adjust forks towards the best block, the
    /// last block kept at the highest block number, prune other blocks that were final before
    /// opening (see [`Self::replayed_best_number`]) and make the best block the only fork tip, or
    /// insert `genesis_block` as the first block (see [`Self::insert_first_block()`]) if no block
    /// was kept
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    pub(super) fn finish_replay(
        &mut self,
        genesis_block: Block,
        genesis_system_contract_states: Arc<[ContractSlotState]>,
        options: &ClientDatabaseInnerOptions,
    ) -> Result<(), ClientDatabaseError> {
        if let Some(best_block) = self.blocks.front().and_then(|block_forks| {
            // The best block is the last block kept at the highest block number, block forks are
            // in the order they were kept in
            block_forks.last()
        }) {
            // Type inference is not working here for some reason
            let header: &Block::Header = best_block.header();
            let header = header.header();
            let block_number = header.prefix.number;
            let block_root = *header.root();

            // Block forks are in the order they were kept in, so all block offsets that may have
            // forks are adjusted
            if !self.adjust_ancestor_block_forks(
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
            let first_final_block_offset = u64::from(block_number)
                .saturating_add(fork_pruning_block_offset as u64)
                .saturating_sub(u64::from(self.replayed_best_number))
                as usize;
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

    /// Move blocks in memory from block offset `soft_confirmation_depth` on to
    /// [`ClientDatabaseBlock::Writing`], up to the first block offset without such blocks, and
    /// return them in the order they are written, with the best block number
    pub(super) fn start_writing_blocks(
        &mut self,
        soft_confirmation_depth: BlockNumber,
    ) -> Vec<BlockToWrite> {
        // Blocks that were final before opening are still final
        let best_number = self.best_tip().number.max(self.replayed_best_number);
        let mut blocks_to_write = Vec::new();
        for block_offset in u64::from(soft_confirmation_depth) as usize.. {
            let Some(fork_blocks) = self.blocks.get_mut(block_offset) else {
                break;
            };

            let len_before = blocks_to_write.len();
            for fork_block in fork_blocks.iter_mut() {
                replace_with_or_abort(fork_block, |fork_block| {
                    let ClientDatabaseBlock::InMemory {
                        block,
                        block_details,
                        beacon_chain_block_details,
                    } = fork_block
                    else {
                        return fork_block;
                    };

                    blocks_to_write.push(BlockToWrite::new(&block, &block_details, best_number));
                    ClientDatabaseBlock::Writing {
                        block,
                        block_details,
                        beacon_chain_block_details,
                    }
                });
            }

            if blocks_to_write.len() == len_before {
                break;
            }
        }

        // Blocks are written from older to newer: the deepest block offset first and within each
        // block offset the canonical block at fork offset `0` last. The scan above stops at the
        // first block offset without blocks to write, so a block is never written before its
        // parent. `ClientDatabase::open()` relies on this order.
        blocks_to_write.reverse();

        blocks_to_write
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
        let Some(block_offset) = self.best_tip().number.checked_sub(block_number) else {
            return;
        };
        let is_confirmed = block_offset >= block_confirmation_depth;
        let Some(block) = usize::try_from(u64::from(block_offset))
            .ok()
            .and_then(|block_offset| self.blocks.get_mut(block_offset))
            .and_then(|fork_blocks| {
                fork_blocks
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
    pub(crate) fn blocks(&self) -> &VecDeque<SmallVec<[ClientDatabaseBlock<Block>; 2]>> {
        &self.blocks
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
            .flatten()
            .find(|block| *block.header().root() == *block_root)
    }
}
