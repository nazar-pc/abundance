//! Reconstruction of the in-memory state from the storage items that [`ClientDatabase::open()`]
//! replays
//!
//! [`ClientDatabase::open()`]: crate::ClientDatabase::open

use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::segments::StorageItemTemporarySegments;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::{PageGroupKind, PagedHeader};
use crate::state::State;
use crate::state::block_tree::{BeaconChainBlockDetails, BlockTree, WrittenBlocks};
use crate::state::segments::{
    SegmentHeadersCache, ShardMaxLocalSegmentIndices, SuperSegmentHeadersCache,
};
use crate::storage_backend_adapter::WriteLocation;
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::log_stream::StorageItemHandlerArg;
use crate::{ClientDatabaseError, ClientDatabaseInnerOptions, InvalidStorageItemError};
use ab_client_api::{BlockDetails, ContractSlotState};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::body::owned::{GenericOwnedBlockBody, OwnedBeaconChainBody};
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use cast_as::CastFrom;
use std::any::Any;
use std::collections::HashMap;
use std::mem;
use triomphe::Arc;

/// Pages of headers of one kind in permanent page groups that [`ClientDatabase::open()`] replayed
///
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open
#[derive(Debug, Default)]
struct HeaderPages {
    /// The number of headers in pages, from the first header
    num_headers: usize,
}

impl HeaderPages {
    /// Check `headers` of a replayed storage item of `page_group_kind`, which must start right
    /// after the headers in pages. A permanent storage item must hold one or more full pages of
    /// headers, which then count as headers in pages.
    fn check_read<Header>(
        &mut self,
        headers: &[Header],
        page_group_kind: PageGroupKind,
    ) -> Result<(), InvalidStorageItemError>
    where
        Header: PagedHeader,
    {
        let num_headers_per_page = usize::from(StorageItemSlice::<Header>::NUM_ENTRIES_PER_PAGE);
        if page_group_kind == PageGroupKind::Permanent
            && (headers.is_empty() || !headers.len().is_multiple_of(num_headers_per_page))
        {
            return Err(InvalidStorageItemError::HeaderPage {
                num_headers: headers.len(),
                num_headers_per_page,
            });
        }
        if let Some(first_header) = headers.first()
            && u64::cast_from(self.num_headers) != first_header.position()
        {
            return Err(InvalidStorageItemError::HeadersAfterPages {
                first_header_position: first_header.position(),
                num_headers_in_pages: self.num_headers,
            });
        }
        if page_group_kind == PageGroupKind::Permanent {
            self.num_headers += headers.len();
        }

        Ok(())
    }
}

/// State that [`ClientDatabase::open()`] reconstructs from storage items, which
/// [`Self::add_storage_item()`] adds in the order they were written
///
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open
pub(crate) struct Replay<'a, Block>
where
    Block: GenericOwnedBlock,
{
    options: &'a ClientDatabaseInnerOptions,
    /// Chain parameters the database of the beacon chain is opened with. `None` for other shards,
    /// which store no chain parameters.
    maybe_chain_parameters: Option<StorageItemPermanentChainParameters>,
    /// The number of pages in a page group
    page_group_size: u32,
    /// Whether stored chain parameters were replayed. If they were, they match
    /// `maybe_chain_parameters`.
    has_chain_parameters: bool,
    block_tree: BlockTree<Block>,
    segment_headers_cache: SegmentHeadersCache,
    segment_header_pages: HeaderPages,
    super_segment_headers_cache: SuperSegmentHeadersCache,
    super_segment_header_pages: HeaderPages,
    shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
    /// Blocks replayed at each height, kept or not
    written_blocks: HashMap<BlockNumber, WrittenBlocks>,
    /// The number of pages of orphaned blocks replayed in each page group, by page group index,
    /// see [`Self::num_orphaned_pages_in()`]
    num_orphaned_pages_by_page_group: HashMap<u32, u32>,
}

impl<'a, Block> Replay<'a, Block>
where
    Block: GenericOwnedBlock,
{
    /// Nothing replayed yet, for a database with page groups of `page_group_size` pages.
    /// `maybe_chain_parameters` are the chain parameters of the beacon chain, `None` for other
    /// shards.
    pub(crate) fn new(
        options: &'a ClientDatabaseInnerOptions,
        maybe_chain_parameters: Option<StorageItemPermanentChainParameters>,
        page_group_size: u32,
    ) -> Self {
        Self {
            options,
            maybe_chain_parameters,
            page_group_size,
            has_chain_parameters: false,
            block_tree: BlockTree::default(),
            segment_headers_cache: SegmentHeadersCache::default(),
            segment_header_pages: HeaderPages::default(),
            super_segment_headers_cache: SuperSegmentHeadersCache::default(),
            super_segment_header_pages: HeaderPages::default(),
            shard_max_local_segment_indices: ShardMaxLocalSegmentIndices::default(),
            written_blocks: HashMap::new(),
            num_orphaned_pages_by_page_group: HashMap::new(),
        }
    }

    /// Whether stored chain parameters were replayed. A database of the beacon chain without them
    /// is empty.
    pub(crate) fn has_chain_parameters(&self) -> bool {
        self.has_chain_parameters
    }

    /// The number of pages of orphaned blocks replayed in page group `page_group_index`, the page
    /// group the temporary log ends in.
    ///
    /// Each temporary page group header records the orphaned blocks of the page group in front of
    /// it, so those of the page group the log ends in are only known from replay. Every block in
    /// that page group is written after the base block recorded in its header, when lower heights
    /// were already dropped from memory. So the blocks replayed from the base block include every
    /// block written before it at its height.
    pub(crate) fn num_orphaned_pages_in(&self, page_group_index: u32) -> u32 {
        self.num_orphaned_pages_by_page_group
            .get(&page_group_index)
            .copied()
            .unwrap_or_default()
    }

    /// Record a block of `num_pages` pages with `block_number` replayed at `page_offset` at its
    /// height and count the orphaned blocks it adds to its page group, see
    /// [`WrittenBlocks::add()`]
    fn count_block(&mut self, block_number: BlockNumber, page_offset: u32, num_pages: u32) {
        let num_orphaned_pages = self
            .written_blocks
            .entry(block_number)
            .or_default()
            .add(num_pages);

        let page_group_num_orphaned_pages = self
            .num_orphaned_pages_by_page_group
            .entry(page_offset / self.page_group_size)
            .or_default();
        // Saturating keeps the count above the budget, the safe direction
        *page_group_num_orphaned_pages =
            page_group_num_orphaned_pages.saturating_add(num_orphaned_pages);
    }

    /// Add a block, see [`BlockTree::add_replayed_block()`]
    fn add_block(
        &mut self,
        storage_item: StorageItemTemporaryBlock,
        page_offset: u32,
        num_pages: u32,
    ) -> Result<(), ClientDatabaseError> {
        let StorageItemTemporaryBlock {
            best_number,
            header,
            body,
            mmr_with_block,
            new_shard_segments_bits,
            mut system_contract_states,
        } = storage_item;

        // Headers stay in memory for a long time and must not keep the memory of the whole page
        // group alive
        let header = Block::Header::from_buffer(header.into_standalone()).map_err(|_buffer| {
            ClientDatabaseError::InvalidStorageItem {
                storage_item: "block",
                page_offset,
                error: InvalidStorageItemError::BlockHeaderDecoding,
            }
        })?;
        let body = Block::Body::from_buffer(body).map_err(|_buffer| {
            ClientDatabaseError::InvalidStorageItem {
                storage_item: "block",
                page_offset,
                error: InvalidStorageItemError::BlockBodyDecoding,
            }
        })?;

        // Contents stay in memory for a long time and must not keep the memory of the whole page
        // group alive
        let system_contract_states_mut = Arc::get_mut(&mut system_contract_states)
            .expect("Decoded above and not shared with anything yet; qed");
        for system_contract_state in system_contract_states_mut {
            system_contract_state.contents =
                mem::take(&mut system_contract_state.contents).into_standalone();
        }

        let beacon_chain_block_details = <dyn Any>::downcast_ref::<OwnedBeaconChainBody>(&body)
            .map(|body| {
                BeaconChainBlockDetails::from_stored(body.body(), &new_shard_segments_bits).ok_or(
                    ClientDatabaseError::InvalidStorageItem {
                        storage_item: "block",
                        page_offset,
                        error: InvalidStorageItemError::NewShardSegmentsBits {
                            num_bytes: new_shard_segments_bits.len(),
                        },
                    },
                )
            })
            .transpose()?;

        self.count_block(header.header().prefix.number, page_offset, num_pages);
        self.block_tree.add_replayed_block(
            header,
            BlockDetails {
                mmr_with_block,
                system_contract_states,
            },
            beacon_chain_block_details,
            WriteLocation {
                page_offset,
                num_pages,
            },
            best_number,
            self.options,
        )
    }

    /// Add `segment_headers` of a storage item of `page_group_kind`, skipping the ones that are
    /// already present
    fn add_segment_headers(
        &mut self,
        segment_headers: Vec<SegmentHeader>,
        page_offset: u32,
        page_group_kind: PageGroupKind,
    ) -> Result<(), ClientDatabaseError> {
        self.segment_header_pages
            .check_read(&segment_headers, page_group_kind)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "segment headers",
                page_offset,
                error,
            })?;
        let segment_headers = self
            .segment_headers_cache
            .segment_headers_to_add(segment_headers)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "segment headers",
                page_offset,
                error: InvalidStorageItemError::SegmentHeaders { error },
            })?;
        self.segment_headers_cache
            .add_segment_headers(&segment_headers);

        Ok(())
    }

    /// Add `super_segment_headers` of a storage item of `page_group_kind`, skipping the ones that
    /// are already present
    fn add_super_segment_headers(
        &mut self,
        super_segment_headers: Vec<SuperSegmentHeader>,
        page_offset: u32,
        page_group_kind: PageGroupKind,
    ) -> Result<(), ClientDatabaseError> {
        self.super_segment_header_pages
            .check_read(&super_segment_headers, page_group_kind)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "super segment headers",
                page_offset,
                error,
            })?;
        let super_segment_headers = self
            .super_segment_headers_cache
            .super_segment_headers_to_add(super_segment_headers)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "super segment headers",
                page_offset,
                error: InvalidStorageItemError::SuperSegmentHeaders { error },
            })?;
        self.super_segment_headers_cache
            .add_super_segment_headers(&super_segment_headers);

        Ok(())
    }

    /// Add the highest local segment indices of shards of a storage item. Blocks are written behind
    /// the best block, so the confirmed block number at the write of the entries was at least the
    /// best block number replayed so far minus `block_confirmation_depth`.
    fn add_shard_max_local_segment_indices(&mut self, entries: &[ShardMaxLocalSegmentIndex]) {
        let maybe_confirmed_number = self
            .block_tree
            .confirmed_number(self.options.block_confirmation_depth);
        self.shard_max_local_segment_indices.add_entries(
            entries
                .iter()
                .map(|entry| (entry.shard_index, entry.local_segment_index.as_inner())),
            maybe_confirmed_number,
        );
    }

    /// Add a storage item that [`ClientDatabase::open()`] or opening a shard replays.
    ///
    /// Stored chain parameters must match the ones the database of the beacon chain is opened with,
    /// and temporary storage items must follow them. Other shards store no chain parameters.
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    pub(crate) fn add_storage_item(
        &mut self,
        storage_item: ReplayedStorageItem,
    ) -> Result<(), ClientDatabaseError> {
        match storage_item {
            ReplayedStorageItem::Start => {
                *self = Self::new(
                    self.options,
                    self.maybe_chain_parameters,
                    self.page_group_size,
                );
                Ok(())
            }
            ReplayedStorageItem::Permanent(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages: _,
            }) => match storage_item {
                StorageItemPermanent::ChainParameters(stored_chain_parameters) => {
                    let Some(chain_parameters) = &self.maybe_chain_parameters else {
                        return Err(ClientDatabaseError::InvalidStorageItem {
                            storage_item: "chain parameters",
                            page_offset,
                            error: InvalidStorageItemError::ShardChainParameters,
                        });
                    };
                    chain_parameters.check_stored(&stored_chain_parameters)?;
                    self.has_chain_parameters = true;
                    Ok(())
                }
                StorageItemPermanent::SegmentHeaders(storage_item) => self.add_segment_headers(
                    storage_item.entries,
                    page_offset,
                    PageGroupKind::Permanent,
                ),
                StorageItemPermanent::SuperSegmentHeaders(storage_item) => self
                    .add_super_segment_headers(
                        storage_item.entries,
                        page_offset,
                        PageGroupKind::Permanent,
                    ),
            },
            ReplayedStorageItem::Temporary(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages,
            }) => {
                // The chain parameters of the beacon chain are committed first, so they are checked
                // before anything else is replayed
                if self.maybe_chain_parameters.is_some() && !self.has_chain_parameters {
                    return Err(
                        ClientDatabaseError::TemporaryStorageItemBeforeChainParameters {
                            page_offset,
                        },
                    );
                }

                match storage_item {
                    StorageItemTemporary::Block(storage_item) => {
                        self.add_block(storage_item, page_offset, num_pages)
                    }
                    StorageItemTemporary::Segments(StorageItemTemporarySegments {
                        shard_max_local_segment_indices,
                        segment_headers,
                        super_segment_headers,
                    }) => {
                        self.add_shard_max_local_segment_indices(&shard_max_local_segment_indices);
                        self.add_segment_headers(
                            segment_headers,
                            page_offset,
                            PageGroupKind::Temporary,
                        )?;
                        self.add_super_segment_headers(
                            super_segment_headers,
                            page_offset,
                            PageGroupKind::Temporary,
                        )
                    }
                }
            }
        }
    }

    /// Finish replay (see [`BlockTree::finish_replay()`]) and create the state of a database with
    /// the base block at `maybe_base_page_offset` and `num_orphaned_pages` pages of orphaned blocks
    /// in temporary page groups
    pub(crate) fn into_state(
        self,
        genesis_block: Block,
        genesis_system_contract_states: Arc<[ContractSlotState]>,
        maybe_base_page_offset: Option<u32>,
        num_orphaned_pages: u64,
    ) -> Result<State<Block>, ClientDatabaseError> {
        let Self {
            options,
            maybe_chain_parameters: _,
            page_group_size,
            has_chain_parameters: _,
            mut block_tree,
            segment_headers_cache,
            segment_header_pages: _,
            super_segment_headers_cache,
            super_segment_header_pages: _,
            shard_max_local_segment_indices,
            written_blocks,
            num_orphaned_pages_by_page_group: _,
        } = self;

        block_tree.finish_replay(
            &written_blocks,
            genesis_block,
            genesis_system_contract_states,
            options,
        )?;

        Ok(State {
            block_tree,
            segment_headers_cache,
            super_segment_headers_cache,
            shard_max_local_segment_indices,
            page_group_size,
            maybe_base_page_group_index: maybe_base_page_offset
                .map(|base_page_offset| base_page_offset / page_group_size),
            // After opening, all blocks in memory are already written
            last_writing_depth: options.soft_confirmation_depth,
            num_orphaned_pages,
        })
    }
}
