//! Reconstruction of the in-memory state from the storage items that [`ClientDatabase::open()`]
//! replays
//!
//! [`ClientDatabase::open()`]: crate::ClientDatabase::open

use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::page_group::{PageGroupKind, PagedHeader};
use crate::state::State;
use crate::state::block_tree::{BeaconChainBlockDetails, BlockTree};
use crate::state::segments::{
    SegmentHeadersCache, ShardMaxLocalSegmentIndices, SuperSegmentHeadersCache,
};
use crate::storage_backend_adapter::WriteLocation;
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::log_stream::StorageItemHandlerArg;
use crate::{ClientDatabaseError, ClientDatabaseInnerOptions, InvalidStorageItemError};
use ab_client_api::{BlockDetails, ContractSlotState};
use ab_core_primitives::block::body::owned::{GenericOwnedBlockBody, OwnedBeaconChainBody};
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::segments::{SegmentHeader, SuperSegmentHeader};
use std::any::Any;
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
    /// after the headers in pages. A permanent storage item must be a full page, its headers are in
    /// pages afterwards.
    fn check_read<Header>(
        &mut self,
        headers: &[Header],
        page_group_kind: PageGroupKind,
    ) -> Result<(), InvalidStorageItemError>
    where
        Header: PagedHeader,
    {
        let num_headers_per_page = usize::from(StorageItemSlice::<Header>::NUM_ENTRIES_PER_PAGE);
        if page_group_kind == PageGroupKind::Permanent && headers.len() != num_headers_per_page {
            return Err(InvalidStorageItemError::HeaderPage {
                num_headers: headers.len(),
                num_headers_per_page,
            });
        }
        if let Some(first_header) = headers.first()
            && u64::try_from(self.num_headers) != Ok(first_header.position())
        {
            return Err(InvalidStorageItemError::HeadersAfterPages {
                first_header_position: first_header.position(),
                num_headers_in_pages: self.num_headers,
            });
        }
        if page_group_kind == PageGroupKind::Permanent {
            self.num_headers += num_headers_per_page;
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
    /// Chain parameters the database is opened with
    chain_parameters: StorageItemPermanentChainParameters,
    /// Whether stored chain parameters were replayed, which match `chain_parameters` then
    has_chain_parameters: bool,
    block_tree: BlockTree<Block>,
    segment_headers_cache: SegmentHeadersCache,
    segment_header_pages: HeaderPages,
    super_segment_headers_cache: SuperSegmentHeadersCache,
    super_segment_header_pages: HeaderPages,
    shard_max_local_segment_indices: ShardMaxLocalSegmentIndices,
}

impl<'a, Block> Replay<'a, Block>
where
    Block: GenericOwnedBlock,
{
    /// Nothing replayed yet, for a database opened with `chain_parameters`
    pub(crate) fn new(
        options: &'a ClientDatabaseInnerOptions,
        chain_parameters: StorageItemPermanentChainParameters,
    ) -> Self {
        Self {
            options,
            chain_parameters,
            has_chain_parameters: false,
            block_tree: BlockTree::default(),
            segment_headers_cache: SegmentHeadersCache::default(),
            segment_header_pages: HeaderPages::default(),
            super_segment_headers_cache: SuperSegmentHeadersCache::default(),
            super_segment_header_pages: HeaderPages::default(),
            shard_max_local_segment_indices: ShardMaxLocalSegmentIndices::default(),
        }
    }

    /// Whether stored chain parameters were replayed, a database without them is empty
    pub(crate) fn has_chain_parameters(&self) -> bool {
        self.has_chain_parameters
    }

    /// Add a block, see [`BlockTree::add_replayed_block()`]
    fn add_block(
        &mut self,
        storage_item: StorageItemTemporaryBlock,
        page_offset: u32,
        num_pages: u32,
    ) -> Result<(), ClientDatabaseError> {
        let StorageItemTemporaryBlock {
            header,
            body,
            mmr_with_block,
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
            .map(|body| BeaconChainBlockDetails::from_body(body.body()));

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
            self.options,
        )
    }

    /// Add segment headers of a storage item of `page_group_kind`, skipping the ones that are
    /// already present
    fn add_segment_headers(
        &mut self,
        storage_item: StorageItemSlice<SegmentHeader>,
        page_offset: u32,
        page_group_kind: PageGroupKind,
    ) -> Result<(), ClientDatabaseError> {
        self.segment_header_pages
            .check_read(&storage_item.entries, page_group_kind)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "segment headers",
                page_offset,
                error,
            })?;
        let segment_headers = self
            .segment_headers_cache
            .segment_headers_to_add(storage_item.entries)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "segment headers",
                page_offset,
                error: InvalidStorageItemError::SegmentHeaders { error },
            })?;
        self.segment_headers_cache
            .add_segment_headers(&segment_headers);

        Ok(())
    }

    /// Add super segment headers of a storage item of `page_group_kind`, skipping the ones that are
    /// already present
    fn add_super_segment_headers(
        &mut self,
        storage_item: StorageItemSlice<SuperSegmentHeader>,
        page_offset: u32,
        page_group_kind: PageGroupKind,
    ) -> Result<(), ClientDatabaseError> {
        self.super_segment_header_pages
            .check_read(&storage_item.entries, page_group_kind)
            .map_err(|error| ClientDatabaseError::InvalidStorageItem {
                storage_item: "super segment headers",
                page_offset,
                error,
            })?;
        let super_segment_headers = self
            .super_segment_headers_cache
            .super_segment_headers_to_add(storage_item.entries)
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
    fn add_shard_max_local_segment_indices(
        &mut self,
        storage_item: StorageItemSlice<ShardMaxLocalSegmentIndex>,
    ) {
        let maybe_confirmed_number = self
            .block_tree
            .confirmed_number(self.options.block_confirmation_depth);
        self.shard_max_local_segment_indices.add_entries(
            storage_item
                .entries
                .iter()
                .map(|entry| (entry.shard_index, entry.local_segment_index.as_inner())),
            maybe_confirmed_number,
        );
    }

    /// Add a storage item that [`ClientDatabase::open()`] replays.
    ///
    /// Stored chain parameters must match the ones the database is opened with, and temporary
    /// storage items must follow them.
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    pub(crate) fn add_storage_item(
        &mut self,
        storage_item: ReplayedStorageItem,
    ) -> Result<(), ClientDatabaseError> {
        match storage_item {
            ReplayedStorageItem::Start => {
                *self = Self::new(self.options, self.chain_parameters);
                Ok(())
            }
            ReplayedStorageItem::Permanent(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages: _,
            }) => match storage_item {
                StorageItemPermanent::PageGroupHeader(_)
                | StorageItemPermanent::NextPageGroup(_) => {
                    unreachable!("Logs handle page group headers and next page group entries; qed")
                }
                StorageItemPermanent::ChainParameters(stored_chain_parameters) => {
                    self.chain_parameters
                        .check_stored(&stored_chain_parameters)?;
                    self.has_chain_parameters = true;
                    Ok(())
                }
                StorageItemPermanent::SegmentHeaders(storage_item) => {
                    self.add_segment_headers(storage_item, page_offset, PageGroupKind::Permanent)
                }
                StorageItemPermanent::SuperSegmentHeaders(storage_item) => self
                    .add_super_segment_headers(storage_item, page_offset, PageGroupKind::Permanent),
            },
            ReplayedStorageItem::Temporary(StorageItemHandlerArg {
                storage_item,
                page_offset,
                num_pages,
            }) => {
                // The chain parameters are committed first, so they are checked before anything
                // else is replayed
                if !self.has_chain_parameters {
                    return Err(
                        ClientDatabaseError::TemporaryStorageItemBeforeChainParameters {
                            page_offset,
                        },
                    );
                }

                match storage_item {
                    StorageItemTemporary::PageGroupHeader(_)
                    | StorageItemTemporary::NextPageGroup(_) => {
                        unreachable!(
                            "Logs handle page group headers and next page group entries; qed"
                        )
                    }
                    StorageItemTemporary::Commit(_) => {
                        unreachable!("Storage backend adapter handles commits; qed")
                    }
                    StorageItemTemporary::Block(storage_item) => {
                        self.add_block(storage_item, page_offset, num_pages)
                    }
                    StorageItemTemporary::SegmentHeaders(storage_item) => self.add_segment_headers(
                        storage_item,
                        page_offset,
                        PageGroupKind::Temporary,
                    ),
                    StorageItemTemporary::SuperSegmentHeaders(storage_item) => self
                        .add_super_segment_headers(
                            storage_item,
                            page_offset,
                            PageGroupKind::Temporary,
                        ),
                    StorageItemTemporary::ShardMaxLocalSegmentIndices(storage_item) => {
                        self.add_shard_max_local_segment_indices(storage_item);
                        Ok(())
                    }
                }
            }
        }
    }

    /// Finish replay (see [`BlockTree::finish_replay()`]) and create the state of a database with
    /// `page_group_size` and the base block at `maybe_base_page_offset`
    pub(crate) fn into_state(
        self,
        genesis_block: Block,
        genesis_system_contract_states: Arc<[ContractSlotState]>,
        page_group_size: u32,
        maybe_base_page_offset: Option<u32>,
    ) -> Result<State<Block>, ClientDatabaseError> {
        let Self {
            options,
            chain_parameters: _,
            has_chain_parameters: _,
            mut block_tree,
            segment_headers_cache,
            segment_header_pages: _,
            super_segment_headers_cache,
            super_segment_header_pages: _,
            shard_max_local_segment_indices,
        } = self;

        block_tree.finish_replay(genesis_block, genesis_system_contract_states, options)?;

        Ok(State {
            block_tree,
            segment_headers_cache,
            super_segment_headers_cache,
            shard_max_local_segment_indices,
            page_group_size,
            maybe_base_page_group_index: maybe_base_page_offset
                .map(|base_page_offset| base_page_offset / page_group_size),
        })
    }
}
