mod shards;

use crate::page_group::PageGroupKind;
use crate::page_group::page_group_header::StorageItemPageGroupHeader;
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::StorageItemTemporary;
use crate::page_group::temporary::block::StorageItemTemporaryBlock;
use crate::page_group::temporary::segments::{
    SHARD_MAX_LOCAL_SEGMENT_INDICES_OFFSET, StorageItemTemporarySegments,
};
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use crate::size::MinSize;
use crate::state::block_tree::{BeaconChainBlockDetails, ClientDatabaseBlock, FullBlock};
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages};
use crate::storage_backend_adapter::log_replay::ReplayedStorageItem;
use crate::storage_backend_adapter::{
    StorageBackendAdapter, WriteLocation, read_database_parameters, read_storage_item_at,
};
use crate::storage_item::{StorageItemContainer, StorageItemError, StorageItemPrefix};
use crate::test_utils::{
    CHAIN_PARAMETERS, Database, DatabaseOptions, Fault, IntermediateShardBlockSegments,
    MAX_BLOCK_SIZE, MIN_PAGE_GROUP_SIZE, MemoryStorageBackend, ORPHANED_BLOCKS_BUDGET,
    PAGE_GROUP_SIZE, SEGMENT_SIZE, UPPER_BOUND_GLOBAL_HISTORY_SIZE, UPPER_BOUND_HISTORY_SIZE,
    beacon_chain_block, beacon_chain_block_with_shard_segments, block_confirmation_depth, block_on,
    database_options, database_parameters, genesis_block_builder, highest_persisted_number,
    min_num_pages, open_database, open_database_with_options, open_intermediate_shard,
    open_storage_backend_adapter, persist_block, persist_chain, persist_owned_block, reopen,
    run_workers, segment_header, super_segment, super_segment_header, take_worker_error,
    temporary_segment_headers, write_permanent_storage_item, write_temporary_storage_item,
};
use crate::worker::{ClientDatabaseWorkerError, NewBase};
use crate::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatError, ClientDatabaseFormatOptions,
    ClientDatabaseInnerOptions, GenesisBlockBuilderResult, InvalidStorageItemError,
    PageGroupSizeError,
};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_client_api::{
    BeaconChainInfo, BeaconChainInfoWrite, BlockDetails, ChainInfo, ChainInfoWrite,
    ContractSlotState, PersistBlockError, PersistSegmentHeadersError, PersistSuperSegmentsError,
    ReadBlockError, ShardSegmentRoot, ShardSegmentRootsError,
};
use ab_core_primitives::address::Address;
use ab_core_primitives::block::owned::{
    GenericOwnedBlock, OwnedBeaconChainBlock, OwnedIntermediateShardBlock, OwnedLeafShardBlock,
};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, LastArchivedBlock, LocalSegmentIndex, SegmentHeader, SegmentIndex,
    SegmentRoot, SuperSegment, SuperSegmentHeader, SuperSegmentIndex,
};
use ab_core_primitives::shard::{RealShardKind, ShardIndex};
use ab_core_primitives::trees::BlockMerkleMountainRange;
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use futures::FutureExt;
use std::num::{NonZeroU8, NonZeroU32, NonZeroU64, NonZeroUsize};
use std::ops::{Range, RangeInclusive};
use std::pin::{Pin, pin};
use std::task::{Context, Poll, Waker};
use std::{assert_matches, io, iter, slice};
use triomphe::Arc;

/// The number of segment headers that fill a page
const NUM_SEGMENT_HEADERS_PER_PAGE: u64 = 47;
/// The number of super segment headers that fill a page
const NUM_SUPER_SEGMENT_HEADERS_PER_PAGE: u64 = 43;
/// Page group size of [`crash_and_reopen()`]
const CRASH_PAGE_GROUP_SIZE: NonZeroU32 = NonZeroU32::new(8).unwrap();

/// Check that blocks up to the highest persisted block number survived reopening the database
/// after the best block was at `best_number`, and that importing continues from there
fn assert_persisted_chain(database: &Database, mut chain: Vec<BlockRoot>, best_number: u64) {
    let persisted_best_number = highest_persisted_number(database, best_number);
    chain.truncate(usize::try_from(persisted_best_number + 1).unwrap());
    assert_eq!(&database.best_root(), chain.last().unwrap());
    for block_root in &chain {
        assert!(database.header(block_root).is_some());
        let block = block_on(database.block(block_root)).unwrap();
        assert_eq!(*block.header.root(), *block_root);
    }

    persist_block(
        database,
        persisted_best_number + 1,
        *chain.last().unwrap(),
        0,
    )
    .unwrap();
}

/// Root of the block at `number` on the chain ending at `descendant_root`
fn ancestor_root(
    database: &Database,
    number: u64,
    descendant_root: &BlockRoot,
) -> Option<BlockRoot> {
    database
        .ancestor_header(BlockNumber::from(number), descendant_root)
        .map(|header| *header.root())
}

/// Check that `chain` (block roots from genesis to the best block) is the canonical chain
fn assert_best_chain(database: &Database, chain: &[BlockRoot]) {
    let best_root = database.best_root();
    assert_eq!(chain.last(), Some(&best_root));
    for (number, block_root) in (0..).zip(chain) {
        assert_eq!(
            ancestor_root(database, number, &best_root),
            Some(*block_root)
        );
    }
}

/// [`assert_consistent_retained()`] with blocks from genesis to the best block at `best_number`
fn assert_consistent(database: &Database, best_number: u64) {
    assert_eq!(assert_consistent_retained(database), (0, best_number));
}

/// Check that blocks from the oldest one in memory to the best one can be read, that every block
/// offset holds its ancestor at fork offset `0`, that block offsets from
/// `block_confirmation_depth - 1` have no forks and that exactly the ancestors at block offsets
/// from `block_confirmation_depth` are confirmed. Returns the numbers of the oldest and the best
/// block.
fn assert_consistent_retained(database: &Database) -> (u64, u64) {
    let block_confirmation_depth = block_confirmation_depth(database);
    let mut canonical_roots = Vec::new();
    let (oldest_number, best_number) = {
        let state = database.inner.state.read_blocking();
        let blocks = state.block_tree.blocks();
        let oldest_block = blocks.last().unwrap().first().unwrap();
        let oldest_number = u64::from(oldest_block.header().header().prefix.number);
        let best_number = u64::from(state.block_tree.best_tip().number);
        assert_eq!(
            blocks.len(),
            usize::try_from(best_number - oldest_number + 1).unwrap()
        );

        let mut expected_root = state.block_tree.best_tip().root;
        for (block_offset, (number, block_forks)) in
            (0..).zip((oldest_number..=best_number).rev().zip(blocks))
        {
            let (canonical_block, other_blocks) = block_forks.split_first().unwrap();
            if block_offset + 1 >= block_confirmation_depth {
                assert!(
                    other_blocks.is_empty(),
                    "Forks at block offset {block_offset}"
                );
            }
            #[expect(
                clippy::rest_pattern_accessible_field,
                reason = "Do not need other fields"
            )]
            let confirmed = matches!(
                canonical_block,
                ClientDatabaseBlock::PersistedConfirmed { .. }
            );
            assert_eq!(
                confirmed,
                block_offset >= block_confirmation_depth,
                "Confirmation at block offset {block_offset}"
            );
            let header = canonical_block.header().header();
            assert_eq!(header.prefix.number, BlockNumber::from(number));
            assert_eq!(*header.root(), expected_root);
            for block in other_blocks {
                assert_eq!(
                    block.header().header().prefix.number,
                    BlockNumber::from(number)
                );
                #[expect(
                    clippy::rest_pattern_accessible_field,
                    reason = "Do not need other fields"
                )]
                let confirmed = matches!(block, ClientDatabaseBlock::PersistedConfirmed { .. });
                assert!(!confirmed);
            }

            canonical_roots.push(expected_root);
            expected_root = header.prefix.parent_root;
        }

        (oldest_number, best_number)
    };

    for block_root in &canonical_roots {
        let block = block_on(database.block(block_root)).unwrap();
        assert_eq!(*block.header.root(), *block_root);
    }

    (oldest_number, best_number)
}

/// Extend the best chain with `num_blocks` blocks, then reopen the database and check it with
/// [`assert_consistent()`]
fn extend_and_reopen(
    database: Database,
    storage_backend: &MemoryStorageBackend,
    num_blocks: u64,
    salt: u64,
) -> Database {
    let best_header = database.best_header();
    let best_header = best_header.header();
    let best_number = u64::from(best_header.prefix.number);
    let new_best_number = best_number + num_blocks;
    persist_chain(
        &database,
        *best_header.root(),
        best_number + 1..=new_best_number,
        salt,
    );
    assert_consistent(&database, new_best_number);

    let database = reopen(database, storage_backend);
    assert_consistent(
        &database,
        highest_persisted_number(&database, new_best_number),
    );

    database
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn segment_headers_and_blocks_survive_reopen() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];

    // Blocks are written after each segment headers item
    block_on(database.persist_segment_headers(vec![segment_header(0), segment_header(1)])).unwrap();
    chain.extend(persist_chain(&database, chain[0], 1..=10, 0));
    block_on(database.persist_segment_headers(vec![segment_header(2)])).unwrap();
    chain.extend(persist_chain(&database, chain[10], 11..=12, 0));

    let database = reopen(database, &storage_backend);

    assert_eq!(database.last_segment_header(), Some(segment_header(2)));
    for local_segment_index in 0..=2 {
        assert_eq!(
            database.get_segment_header(LocalSegmentIndex::from(local_segment_index)),
            Some(segment_header(local_segment_index))
        );
    }
    assert_persisted_chain(&database, chain, 12);
}

/// Whether `buffer` doesn't keep a larger allocation alive than its contents need, like the pages
/// it was read from
fn is_standalone(buffer: &SharedAlignedBuffer) -> bool {
    buffer.offset() == 0 && buffer.capacity() == buffer.len()
}

#[test]
fn reopen_keeps_no_references_to_read_pages() {
    // genesis - c1 (system contract states) - c2 .. c4 (`c1` is persisted, the rest is not)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let c1 = beacon_chain_block(1, database.best_root(), 0);
    let c1_root = *c1.header.root();
    let block_details = BlockDetails {
        mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
        system_contract_states: [17, 0, 1]
            .into_iter()
            .map(|contents_len| ContractSlotState {
                owner: Address::NULL,
                contract: Address::SYSTEM_STATE,
                contents: SharedAlignedBuffer::from_bytes(&vec![1; contents_len]),
            })
            .collect(),
    };
    block_on(database.persist_block(c1, block_details.clone())).unwrap();
    persist_chain(&database, c1_root, 2..=4, 0);
    assert_eq!(highest_persisted_number(&database, 4), 1);

    let database = reopen(database, &storage_backend);

    assert_eq!(database.best_root(), c1_root);
    let (header, read_block_details) = database.header_with_details(&c1_root).unwrap();
    assert!(is_standalone(header.buffer()));
    assert_eq!(
        read_block_details.system_contract_states.len(),
        block_details.system_contract_states.len()
    );
    for (read_state, state) in read_block_details
        .system_contract_states
        .iter()
        .zip(block_details.system_contract_states.iter())
    {
        assert_eq!(read_state.contents.as_slice(), state.contents.as_slice());
        assert!(is_standalone(&read_state.contents));
    }
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn super_segments_and_blocks_survive_reopen() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    let shard_index = ShardIndex::new(1).unwrap();

    // Blocks are written after each pair of storage items for super segments
    block_on(database.persist_super_segments(&[
        super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)]),
        super_segment(1, &[(shard_index, 0)]),
    ]))
    .unwrap();
    chain.extend(persist_chain(&database, chain[0], 1..=10, 0));
    assert!(
        block_on(
            database.persist_super_segments(&[super_segment(2, &[(ShardIndex::BEACON_CHAIN, 1)])])
        )
        .unwrap()
    );
    chain.extend(persist_chain(&database, chain[10], 11..=12, 0));

    let database = reopen(database, &storage_backend);

    assert_eq!(
        database.last_super_segment_header(),
        Some(super_segment_header(2))
    );
    for super_segment_index in 0..=2 {
        assert_eq!(
            database.get_super_segment_header(SuperSegmentIndex::from(super_segment_index)),
            Some(super_segment_header(super_segment_index))
        );
    }
    assert_eq!(
        database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
        Some(LocalSegmentIndex::ONE)
    );
    assert_eq!(
        database.shard_max_local_segment_index(shard_index),
        Some(LocalSegmentIndex::ZERO)
    );
    assert_persisted_chain(&database, chain, 12);
}

#[test]
fn super_segments_track_shard_max_local_segment_indices() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let [shard_index_1, shard_index_2, shard_index_3] =
        [1, 2, 3].map(|shard_index| ShardIndex::new(shard_index).unwrap());
    let shard_max_local_segment_indices = || {
        [
            ShardIndex::BEACON_CHAIN,
            shard_index_1,
            shard_index_2,
            shard_index_3,
        ]
        .map(|shard_index| {
            database
                .shard_max_local_segment_index(shard_index)
                .map(u64::from)
        })
    };

    assert_eq!(shard_max_local_segment_indices(), [None; 4]);

    assert!(
        block_on(
            database.persist_super_segments(&[super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)])])
        )
        .unwrap()
    );
    assert_eq!(
        shard_max_local_segment_indices(),
        [Some(0), None, None, None]
    );

    // The highest local segment index of a shard wins, regardless of the order of segments
    block_on(database.persist_super_segments(&[
        super_segment(
            1,
            &[
                (shard_index_1, 0),
                (ShardIndex::BEACON_CHAIN, 1),
                (shard_index_2, 5),
            ],
        ),
        super_segment(2, &[(shard_index_1, 3), (shard_index_2, 4)]),
    ]))
    .unwrap();
    assert_eq!(
        shard_max_local_segment_indices(),
        [Some(1), Some(3), Some(5), None]
    );

    // Already present super segments don't change anything, even with different segments
    assert!(
        !block_on(database.persist_super_segments(&[super_segment(2, &[(shard_index_1, 9)])]))
            .unwrap()
    );
    assert!(
        block_on(database.persist_super_segments(&[
            super_segment(2, &[(shard_index_3, 9)]),
            super_segment(3, &[(shard_index_1, 4)]),
        ]))
        .unwrap()
    );
    assert_eq!(
        shard_max_local_segment_indices(),
        [Some(1), Some(4), Some(5), None]
    );
}

#[test]
fn shard_max_local_segment_indices_are_merged_on_reopen() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let [shard_index_1, shard_index_2] =
        [1, 2].map(|shard_index| ShardIndex::new(shard_index).unwrap());

    block_on(database.persist_super_segments(&[super_segment(0, &[(shard_index_1, 5)])])).unwrap();
    block_on(database.persist_super_segments(&[super_segment(1, &[(shard_index_2, 2)])])).unwrap();
    drop(database);
    // A later storage item that omits a shard and has a lower local segment index of another one
    // changes neither of them
    write_temporary_storage_item(
        &storage_backend,
        StorageItemTemporary::Segments(StorageItemTemporarySegments {
            shard_max_local_segment_indices: vec![ShardMaxLocalSegmentIndex {
                shard_index: shard_index_1,
                local_segment_index: Unaligned::from(LocalSegmentIndex::ONE),
            }],
            ..Default::default()
        }),
    )
    .unwrap();

    let database = open_database(&storage_backend);

    assert_eq!(
        database.shard_max_local_segment_index(shard_index_1),
        Some(LocalSegmentIndex::from(5))
    );
    assert_eq!(
        database.shard_max_local_segment_index(shard_index_2),
        Some(LocalSegmentIndex::from(2))
    );
}

/// Storage items of the highest local segment indices of shards hold only the entries that changed
#[test]
fn shard_max_local_segment_indices_writes_hold_only_changed_entries() {
    let shard_index_1 = ShardIndex::new(1).unwrap();
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);

    block_on(database.persist_super_segments(&[super_segment(
        0,
        &[(ShardIndex::BEACON_CHAIN, 0), (shard_index_1, 0)],
    )]))
    .unwrap();
    block_on(database.persist_super_segments(&[super_segment(
        1,
        &[(ShardIndex::BEACON_CHAIN, 1), (shard_index_1, 0)],
    )]))
    .unwrap();
    // Nothing is written when no index increases
    assert!(
        block_on(
            database.persist_super_segments(&[super_segment(2, &[(ShardIndex::BEACON_CHAIN, 0)])])
        )
        .unwrap()
    );
    drop(database);

    let mut storage_items = Vec::new();
    block_on(StorageBackendAdapter::open(
        database_parameters(&storage_backend),
        0,
        |storage_item| {
            if let ReplayedStorageItem::Start = storage_item {
                storage_items.clear();
            } else if let ReplayedStorageItem::Temporary(arg) = storage_item
                && let StorageItemTemporary::Segments(storage_item) = arg.storage_item
                && !storage_item.shard_max_local_segment_indices.is_empty()
            {
                storage_items.push(
                    storage_item
                        .shard_max_local_segment_indices
                        .iter()
                        .map(|entry| {
                            (
                                entry.shard_index,
                                u64::from(entry.local_segment_index.as_inner()),
                            )
                        })
                        .collect::<Vec<_>>(),
                );
            }
            Ok(())
        },
        storage_backend,
    ))
    .unwrap();

    assert_eq!(
        storage_items,
        [
            vec![(ShardIndex::BEACON_CHAIN, 0), (shard_index_1, 0)],
            vec![(ShardIndex::BEACON_CHAIN, 1)],
        ]
    );
}

/// Segment headers and super segment headers of storage items of each kind, in the order they were
/// replayed in
#[derive(Debug, Default)]
struct WrittenHeaders {
    permanent_segment_headers: Vec<Vec<SegmentHeader>>,
    temporary_segment_headers: Vec<Vec<SegmentHeader>>,
    permanent_super_segment_headers: Vec<Vec<SuperSegmentHeader>>,
    temporary_super_segment_headers: Vec<Vec<SuperSegmentHeader>>,
}

impl WrittenHeaders {
    /// Read storage items of the database on `storage_backend`, checking that each permanent one
    /// with headers takes a page per page of headers and every other one takes a single page
    fn read(storage_backend: &MemoryStorageBackend) -> Self {
        let mut permanent_segment_headers = Vec::new();
        let mut permanent_super_segment_headers = Vec::new();
        let mut temporary_segment_headers = Vec::new();
        let mut temporary_super_segment_headers = Vec::new();
        block_on(StorageBackendAdapter::open(
            database_parameters(storage_backend),
            0,
            |storage_item| {
                let (num_pages, expected_num_pages) = match storage_item {
                    ReplayedStorageItem::Start => {
                        permanent_segment_headers.clear();
                        permanent_super_segment_headers.clear();
                        temporary_segment_headers.clear();
                        temporary_super_segment_headers.clear();
                        return Ok(());
                    }
                    ReplayedStorageItem::Permanent(arg) => {
                        let expected_num_pages = match arg.storage_item {
                            StorageItemPermanent::ChainParameters(_chain_parameters) => 1,
                            StorageItemPermanent::SegmentHeaders(storage_item) => {
                                let num_headers = storage_item.entries.len();
                                permanent_segment_headers.push(storage_item.entries);
                                u64::try_from(num_headers).unwrap() / NUM_SEGMENT_HEADERS_PER_PAGE
                            }
                            StorageItemPermanent::SuperSegmentHeaders(storage_item) => {
                                let num_headers = storage_item.entries.len();
                                permanent_super_segment_headers.push(storage_item.entries);
                                u64::try_from(num_headers).unwrap()
                                    / NUM_SUPER_SEGMENT_HEADERS_PER_PAGE
                            }
                        };
                        (arg.num_pages, expected_num_pages)
                    }
                    ReplayedStorageItem::Temporary(arg) => {
                        if let StorageItemTemporary::Segments(storage_item) = arg.storage_item {
                            if !storage_item.segment_headers.is_empty() {
                                temporary_segment_headers.push(storage_item.segment_headers);
                            }
                            if !storage_item.super_segment_headers.is_empty() {
                                temporary_super_segment_headers
                                    .push(storage_item.super_segment_headers);
                            }
                        }
                        (arg.num_pages, 1)
                    }
                };
                assert_eq!(u64::from(num_pages), expected_num_pages);
                Ok(())
            },
            storage_backend.clone(),
        ))
        .unwrap();

        Self {
            permanent_segment_headers,
            temporary_segment_headers,
            permanent_super_segment_headers,
            temporary_super_segment_headers,
        }
    }
}

/// Segment headers with `local_segment_indices`
fn segment_headers(local_segment_indices: Range<u64>) -> Vec<SegmentHeader> {
    local_segment_indices.map(segment_header).collect()
}

/// Super segment headers with `super_segment_indices`
fn super_segment_headers(super_segment_indices: Range<u64>) -> Vec<SuperSegmentHeader> {
    super_segment_indices.map(super_segment_header).collect()
}

/// Super segments with `super_segment_indices` that include no segments
fn super_segments(super_segment_indices: Range<u64>) -> Vec<SuperSegment> {
    super_segment_indices
        .map(|super_segment_index| super_segment(super_segment_index, &[]))
        .collect()
}

/// The number of segment headers and super segment headers in committed pages of the database on
/// `storage_backend`
fn num_headers_in_pages(storage_backend: &MemoryStorageBackend) -> (u64, u64) {
    let mut num_segment_headers = 0;
    let mut num_super_segment_headers = 0;
    block_on(StorageBackendAdapter::open(
        database_parameters(storage_backend),
        0,
        |storage_item| {
            if let ReplayedStorageItem::Start = storage_item {
                num_segment_headers = 0;
                num_super_segment_headers = 0;
            } else if let ReplayedStorageItem::Permanent(arg) = storage_item {
                match arg.storage_item {
                    StorageItemPermanent::SegmentHeaders(storage_item) => {
                        num_segment_headers += storage_item.entries.len();
                    }
                    StorageItemPermanent::SuperSegmentHeaders(storage_item) => {
                        num_super_segment_headers += storage_item.entries.len();
                    }
                    StorageItemPermanent::ChainParameters(_) => {}
                }
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();

    (
        u64::try_from(num_segment_headers).unwrap(),
        u64::try_from(num_super_segment_headers).unwrap(),
    )
}

/// Page offsets and numbers of pages of writes to the first page group, which holds the permanent
/// log in a database with [`PAGE_GROUP_SIZE`]
fn permanent_writes(storage_backend: &MemoryStorageBackend) -> Vec<(u32, u32)> {
    storage_backend
        .writes()
        .into_iter()
        .filter(|&(page_offset, _num_pages)| page_offset < PAGE_GROUP_SIZE.get())
        .collect()
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn headers_that_fill_a_page_are_written_to_permanent_page_groups() {
    assert_eq!(
        u64::from(StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE),
        NUM_SEGMENT_HEADERS_PER_PAGE
    );
    assert_eq!(
        u64::from(StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE),
        NUM_SUPER_SEGMENT_HEADERS_PER_PAGE
    );
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);

    // One header short of a page, the header that fills it and the first header after it
    let segment_page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
    for local_segment_indices in [
        0..1,
        1..segment_page_end - 1,
        segment_page_end - 1..segment_page_end,
        segment_page_end..segment_page_end + 1,
    ] {
        block_on(database.persist_segment_headers(segment_headers(local_segment_indices))).unwrap();
    }
    let super_segment_page_end = NUM_SUPER_SEGMENT_HEADERS_PER_PAGE;
    for super_segment_indices in [
        0..1,
        1..super_segment_page_end - 1,
        super_segment_page_end - 1..super_segment_page_end,
        super_segment_page_end..super_segment_page_end + 1,
    ] {
        block_on(database.persist_super_segments(&super_segments(super_segment_indices))).unwrap();
    }
    drop(database);
    assert_eq!(
        num_headers_in_pages(&storage_backend),
        (segment_page_end, super_segment_page_end)
    );

    // A temporary storage item holds the headers after the last page, none is written when there
    // are none
    let written_headers = WrittenHeaders::read(&storage_backend);
    assert_eq!(
        written_headers.permanent_segment_headers,
        [segment_headers(0..segment_page_end)]
    );
    assert_eq!(
        written_headers.temporary_segment_headers,
        [
            0..1,
            0..segment_page_end - 1,
            segment_page_end..segment_page_end + 1,
        ]
        .map(segment_headers)
    );
    assert_eq!(
        written_headers.permanent_super_segment_headers,
        [super_segment_headers(0..super_segment_page_end)]
    );
    assert_eq!(
        written_headers.temporary_super_segment_headers,
        [
            0..1,
            0..super_segment_page_end - 1,
            super_segment_page_end..super_segment_page_end + 1,
        ]
        .map(super_segment_headers)
    );
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn many_headers_are_written_in_pages_and_the_rest() {
    // Like after sync, headers fill several pages and a part of the next one
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let num_segment_headers = 3 * NUM_SEGMENT_HEADERS_PER_PAGE + 12;
    let num_super_segment_headers = 2 * NUM_SUPER_SEGMENT_HEADERS_PER_PAGE + 1;
    block_on(database.persist_segment_headers(segment_headers(0..num_segment_headers))).unwrap();
    block_on(database.persist_super_segments(&super_segments(0..num_super_segment_headers)))
        .unwrap();

    let database = reopen(database, &storage_backend);
    assert_eq!(
        num_headers_in_pages(&storage_backend),
        (
            3 * NUM_SEGMENT_HEADERS_PER_PAGE,
            2 * NUM_SUPER_SEGMENT_HEADERS_PER_PAGE
        )
    );
    for local_segment_index in 0..num_segment_headers {
        assert_eq!(
            database.get_segment_header(LocalSegmentIndex::from(local_segment_index)),
            Some(segment_header(local_segment_index))
        );
    }
    assert_eq!(
        database.last_segment_header(),
        Some(segment_header(num_segment_headers - 1))
    );
    for super_segment_index in 0..num_super_segment_headers {
        assert_eq!(
            database.get_super_segment_header(SuperSegmentIndex::from(super_segment_index)),
            Some(super_segment_header(super_segment_index))
        );
    }
    assert_eq!(
        database.last_super_segment_header(),
        Some(super_segment_header(num_super_segment_headers - 1))
    );
    drop(database);

    // The pages of each kind are a single storage item
    let written_headers = WrittenHeaders::read(&storage_backend);
    assert_eq!(
        written_headers.permanent_segment_headers,
        [segment_headers(0..3 * NUM_SEGMENT_HEADERS_PER_PAGE)]
    );
    assert_eq!(
        written_headers.temporary_segment_headers,
        [segment_headers(
            3 * NUM_SEGMENT_HEADERS_PER_PAGE..num_segment_headers
        )]
    );
    assert_eq!(
        written_headers.permanent_super_segment_headers,
        [super_segment_headers(
            0..2 * NUM_SUPER_SEGMENT_HEADERS_PER_PAGE
        )]
    );
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn pages_of_headers_are_split_where_permanent_page_groups_end() {
    // Permanent storage items in page groups of 8 pages, `H` is the page group header, `P` is the
    // chain parameters, `N` is the next page group entry, `s×N` and `ss×N` are storage items of N
    // pages of segment headers and super segment headers. Page group 1 is temporary.
    //
    // page group 0: H, P, s×3, s×2, N
    // page group 2: H, s×2, ss×4, N
    // page group 3: H, ss×6, N
    // page group 4: H, ss×3, -, -, -, -
    //
    // A batch of four pages of segment headers is split where the first page group ends, and a
    // batch of 13 pages of super segment headers, more than a page group holds, is split into
    // three storage items
    let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
    let database = open_database(&storage_backend);
    let segment_page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
    let super_segment_page_end = NUM_SUPER_SEGMENT_HEADERS_PER_PAGE;
    let num_segment_headers = 7 * segment_page_end + 1;
    let num_super_segment_headers = 13 * super_segment_page_end + 1;
    block_on(database.persist_segment_headers(segment_headers(0..3 * segment_page_end))).unwrap();
    block_on(
        database
            .persist_segment_headers(segment_headers(3 * segment_page_end..num_segment_headers)),
    )
    .unwrap();
    block_on(database.persist_super_segments(&super_segments(0..num_super_segment_headers)))
        .unwrap();

    let database = reopen(database, &storage_backend);
    assert_eq!(
        num_headers_in_pages(&storage_backend),
        (7 * segment_page_end, 13 * super_segment_page_end)
    );
    for local_segment_index in 0..num_segment_headers {
        assert_eq!(
            database.get_segment_header(LocalSegmentIndex::from(local_segment_index)),
            Some(segment_header(local_segment_index))
        );
    }
    for super_segment_index in 0..num_super_segment_headers {
        assert_eq!(
            database.get_super_segment_header(SuperSegmentIndex::from(super_segment_index)),
            Some(super_segment_header(super_segment_index))
        );
    }
    drop(database);

    let written_headers = WrittenHeaders::read(&storage_backend);
    assert_eq!(
        written_headers.permanent_segment_headers,
        [0..3, 3..5, 5..7].map(|pages: Range<u64>| segment_headers(
            pages.start * segment_page_end..pages.end * segment_page_end
        ))
    );
    assert_eq!(
        written_headers.permanent_super_segment_headers,
        [0..4, 4..10, 10..13].map(|pages: Range<u64>| super_segment_headers(
            pages.start * super_segment_page_end..pages.end * super_segment_page_end
        ))
    );
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn super_segment_is_not_replayed_without_all_of_its_writes() {
    // The last super segment fills a page of super segment headers. The write of that page or of
    // the storage item with the highest local segment indices of shards after it, which commits
    // the page, is lost, while the segment header after them reaches the pages.
    for lost_write in [0, 1] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let page_end = NUM_SUPER_SEGMENT_HEADERS_PER_PAGE;
        block_on(database.persist_super_segments(&super_segments(0..page_end - 1))).unwrap();

        let last_super_segment = super_segment(page_end - 1, &[(ShardIndex::BEACON_CHAIN, 0)]);
        let num_writes_before = storage_backend.writes().len();
        storage_backend.fail_write(lost_write, Fault::Tear { num_pages: 0 });
        block_on(database.persist_super_segments(slice::from_ref(&last_super_segment))).unwrap();
        block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
        // The page in the first page group is written first
        assert_eq!(
            storage_backend.writes()[num_writes_before],
            (2, 1),
            "Lost write {lost_write}"
        );

        // Nothing from the lost write on is replayed
        let database = reopen(database, &storage_backend);
        assert_eq!(
            database.last_super_segment_header(),
            Some(super_segment_header(page_end - 2)),
            "Lost write {lost_write}"
        );
        assert_eq!(
            num_headers_in_pages(&storage_backend).1,
            0,
            "Lost write {lost_write}"
        );
        assert_eq!(
            database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
            None,
            "Lost write {lost_write}"
        );
        assert_eq!(
            database.last_segment_header(),
            None,
            "Lost write {lost_write}"
        );

        // The super segment is persisted again when its block is imported again, and the page is
        // written in place of the one that is not committed
        assert!(
            block_on(database.persist_super_segments(slice::from_ref(&last_super_segment)))
                .unwrap()
        );
        let database = reopen(database, &storage_backend);
        assert_eq!(
            database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
            Some(LocalSegmentIndex::ZERO),
            "Lost write {lost_write}"
        );
        assert_eq!(
            num_headers_in_pages(&storage_backend).1,
            page_end,
            "Lost write {lost_write}"
        );
        // Formatting, the chain parameters, then the page twice
        assert_eq!(
            permanent_writes(&storage_backend),
            [(0, 1), (1, 1), (2, 1), (2, 1)],
            "Lost write {lost_write}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn headers_after_a_lost_page_are_not_replayed() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
    block_on(database.persist_segment_headers(segment_headers(0..page_end - 1))).unwrap();

    // The page is lost, while the segment header that commits it and later storage items reach the
    // pages
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    block_on(database.persist_segment_headers(segment_headers(page_end - 1..page_end + 1)))
        .unwrap();
    block_on(database.persist_segment_headers(segment_headers(page_end + 1..page_end + 2)))
        .unwrap();

    let database = reopen(database, &storage_backend);
    assert_eq!(
        database.last_segment_header(),
        Some(segment_header(page_end - 2))
    );
    assert_eq!(num_headers_in_pages(&storage_backend).0, 0);

    block_on(database.persist_segment_headers(segment_headers(page_end - 1..page_end + 2)))
        .unwrap();
    let database = reopen(database, &storage_backend);
    assert_eq!(
        database.last_segment_header(),
        Some(segment_header(page_end + 1))
    );
    assert_eq!(num_headers_in_pages(&storage_backend).0, page_end);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn pages_of_headers_split_between_page_groups_are_not_replayed_without_all_of_their_writes() {
    // In page groups of 8 pages, three pages of segment headers are written to permanent page group
    // 0. The next four pages are split into a storage item of two pages that ends page group 0 and
    // one of two pages in permanent page group 2, behind the next page group entry. One of these
    // writes is lost or torn, while the storage item with the header after the pages, which commits
    // them, reaches the disk.
    for (fault_write, fault) in [
        // The first storage item is torn after its first page
        (0, Fault::Tear { num_pages: 1 }),
        // The next page group entry is lost
        (1, Fault::Tear { num_pages: 0 }),
        // The second storage item is lost, together with the page group header in front of it
        (2, Fault::Tear { num_pages: 0 }),
        // The second storage item is torn after its first page
        (2, Fault::Tear { num_pages: 2 }),
    ] {
        let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
        let database = open_database(&storage_backend);
        let page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
        block_on(database.persist_segment_headers(segment_headers(0..3 * page_end + 1))).unwrap();

        let num_writes_before = storage_backend.writes().len();
        storage_backend.fail_write(fault_write, fault);
        block_on(
            database.persist_segment_headers(segment_headers(3 * page_end + 1..7 * page_end + 1)),
        )
        .unwrap();
        // The first storage item, the next page group entry, then the page group header and the
        // second storage item, and the storage item with the header after the pages in temporary
        // page group 1
        let header_page_writes = [(5, 2), (7, 1), (2 * MIN_PAGE_GROUP_SIZE.get(), 3)];
        let writes = &storage_backend.writes()[num_writes_before..];
        assert_eq!(writes.len(), 4, "Fault {fault:?} of write {fault_write}");
        assert_eq!(
            writes[..3],
            header_page_writes,
            "Fault {fault:?} of write {fault_write}"
        );
        let (page_offset, num_pages) = writes[3];
        assert_eq!(
            (page_offset / MIN_PAGE_GROUP_SIZE, num_pages),
            (1, 1),
            "Fault {fault:?} of write {fault_write}"
        );

        // The temporary log ends in front of the storage item that commits the pages, so neither
        // of the two storage items is replayed
        let database = reopen(database, &storage_backend);
        assert_eq!(
            database.last_segment_header(),
            Some(segment_header(3 * page_end)),
            "Fault {fault:?} of write {fault_write}"
        );
        assert_eq!(
            num_headers_in_pages(&storage_backend).0,
            3 * page_end,
            "Fault {fault:?} of write {fault_write}"
        );

        // Persisting the headers again writes the pages in place of the ones that are not
        // committed and takes permanent page group 2 again
        let num_writes_before = storage_backend.writes().len();
        block_on(
            database.persist_segment_headers(segment_headers(3 * page_end + 1..7 * page_end + 1)),
        )
        .unwrap();
        assert_eq!(
            storage_backend.writes()[num_writes_before..][..3],
            header_page_writes,
            "Fault {fault:?} of write {fault_write}"
        );
        let database = reopen(database, &storage_backend);
        assert_eq!(
            database.last_segment_header(),
            Some(segment_header(7 * page_end)),
            "Fault {fault:?} of write {fault_write}"
        );
        drop(database);
        assert_eq!(
            WrittenHeaders::read(&storage_backend).permanent_segment_headers,
            [0..3, 3..5, 5..7].map(|pages: Range<u64>| segment_headers(
                pages.start * page_end..pages.end * page_end
            )),
            "Fault {fault:?} of write {fault_write}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn headers_that_do_not_follow_pages_are_rejected() {
    /// Write a storage item with `write` after a page of each kind of headers and check that
    /// opening the database rejects it at its page offset with `expected_error`
    fn assert_rejected<Write>(
        write: Write,
        expected_storage_item: &str,
        expected_error: InvalidStorageItemError,
    ) where
        Write: FnOnce(&MemoryStorageBackend) -> io::Result<WriteLocation>,
    {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        block_on(
            database.persist_segment_headers(segment_headers(0..NUM_SEGMENT_HEADERS_PER_PAGE)),
        )
        .unwrap();
        block_on(
            database.persist_super_segments(&super_segments(0..NUM_SUPER_SEGMENT_HEADERS_PER_PAGE)),
        )
        .unwrap();
        // Genesis is written with `c3` and commits the pages
        let genesis_root = database.best_root();
        persist_chain(&database, genesis_root, 1..=3, 0);
        drop(database);
        let location = write(&storage_backend).unwrap();

        let result = open_database_with_options(database_options(&storage_backend));
        let Err(ClientDatabaseError::InvalidStorageItem {
            storage_item,
            page_offset,
            error,
        }) = result
        else {
            panic!("Unexpected result: {:?}", result.err());
        };
        assert_eq!(
            (storage_item, page_offset, error.to_string()),
            (
                expected_storage_item,
                location.page_offset,
                expected_error.to_string()
            )
        );
    }

    let segment_page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
    let super_segment_page_end = NUM_SUPER_SEGMENT_HEADERS_PER_PAGE;
    let num_segment_headers_per_page =
        usize::from(StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE);
    let num_super_segment_headers_per_page =
        usize::from(StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE);
    let segment_header_page = |local_segment_indices| {
        StorageItemPermanent::SegmentHeaders(StorageItemSlice {
            entries: segment_headers(local_segment_indices),
        })
    };
    let permanent_storage_items = [
        // The same page again
        (
            segment_header_page(0..segment_page_end),
            "segment headers",
            InvalidStorageItemError::HeadersAfterPages {
                first_header_position: 0,
                num_headers_in_pages: num_segment_headers_per_page,
            },
        ),
        // A page that doesn't start right after the previous one
        (
            segment_header_page(segment_page_end + 1..2 * segment_page_end + 1),
            "segment headers",
            InvalidStorageItemError::HeadersAfterPages {
                first_header_position: segment_page_end + 1,
                num_headers_in_pages: num_segment_headers_per_page,
            },
        ),
        // A page that is not full
        (
            segment_header_page(segment_page_end..2 * segment_page_end - 1),
            "segment headers",
            InvalidStorageItemError::HeaderPage {
                num_headers: num_segment_headers_per_page - 1,
                num_headers_per_page: num_segment_headers_per_page,
            },
        ),
        // Two pages that are one header short
        (
            segment_header_page(segment_page_end..3 * segment_page_end - 1),
            "segment headers",
            InvalidStorageItemError::HeaderPage {
                num_headers: 2 * num_segment_headers_per_page - 1,
                num_headers_per_page: num_segment_headers_per_page,
            },
        ),
        // No headers
        (
            segment_header_page(segment_page_end..segment_page_end),
            "segment headers",
            InvalidStorageItemError::HeaderPage {
                num_headers: 0,
                num_headers_per_page: num_segment_headers_per_page,
            },
        ),
        // A page of super segment headers that is not full
        (
            StorageItemPermanent::SuperSegmentHeaders(StorageItemSlice {
                entries: super_segment_headers(
                    super_segment_page_end..2 * super_segment_page_end - 1,
                ),
            }),
            "super segment headers",
            InvalidStorageItemError::HeaderPage {
                num_headers: num_super_segment_headers_per_page - 1,
                num_headers_per_page: num_super_segment_headers_per_page,
            },
        ),
    ];
    for (storage_item, expected_storage_item, expected_error) in permanent_storage_items {
        assert_rejected(
            |storage_backend| write_permanent_storage_item(storage_backend, storage_item),
            expected_storage_item,
            expected_error,
        );
    }
    // Headers after the last page that start before its end or skip a header
    let temporary_storage_items = [
        (
            temporary_segment_headers(segment_headers(segment_page_end - 1..segment_page_end + 1)),
            "segment headers",
            InvalidStorageItemError::HeadersAfterPages {
                first_header_position: segment_page_end - 1,
                num_headers_in_pages: num_segment_headers_per_page,
            },
        ),
        (
            StorageItemTemporary::Segments(StorageItemTemporarySegments {
                super_segment_headers: super_segment_headers(
                    super_segment_page_end - 1..super_segment_page_end + 1,
                ),
                ..Default::default()
            }),
            "super segment headers",
            InvalidStorageItemError::HeadersAfterPages {
                first_header_position: super_segment_page_end - 1,
                num_headers_in_pages: num_super_segment_headers_per_page,
            },
        ),
        (
            temporary_segment_headers(
                [segment_page_end, segment_page_end + 2]
                    .map(segment_header)
                    .to_vec(),
            ),
            "segment headers",
            InvalidStorageItemError::SegmentHeaders {
                error: PersistSegmentHeadersError::MustFollowLastSegmentIndex {
                    local_segment_index: LocalSegmentIndex::from(segment_page_end + 2),
                    last_local_segment_index: LocalSegmentIndex::from(segment_page_end),
                },
            },
        ),
        (
            StorageItemTemporary::Segments(StorageItemTemporarySegments {
                super_segment_headers: [super_segment_page_end, super_segment_page_end + 2]
                    .map(super_segment_header)
                    .to_vec(),
                ..Default::default()
            }),
            "super segment headers",
            InvalidStorageItemError::SuperSegmentHeaders {
                error: PersistSuperSegmentsError::MustFollowLastSegmentIndex {
                    super_segment_index: SuperSegmentIndex::from(super_segment_page_end + 2),
                    last_super_segment_index: SuperSegmentIndex::from(super_segment_page_end),
                },
            },
        ),
    ];
    for (storage_item, expected_storage_item, expected_error) in temporary_storage_items {
        assert_rejected(
            |storage_backend| write_temporary_storage_item(storage_backend, storage_item),
            expected_storage_item,
            expected_error,
        );
    }
}

/// Check that blocks from genesis on have `shard_segment_roots`
fn assert_shard_segment_roots(database: &Database, shard_segment_roots: &[&[ShardSegmentRoot]]) {
    for (number, shard_segment_roots) in (0..).zip(shard_segment_roots) {
        assert_eq!(
            *database
                .shard_segment_roots(BlockNumber::from(number), &database.best_root())
                .unwrap(),
            **shard_segment_roots,
            "{number}"
        );
    }
}

#[test]
fn shard_segment_roots_are_read_through_ancestry_of_forks() {
    // genesis -+- c1 -+- c2 - c3 (best block)
    //          |      \- b2
    //          \- a1 - a2
    //
    // `a1`, `a2` and `b2` include the same segment, which is only repeated in `a2`. `c1` has
    // another one with the same local segment index.
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let shard_index = ShardIndex::new(1).unwrap();
    let block_with_segment = |number, parent_root, root| {
        beacon_chain_block_with_shard_segments(
            number,
            parent_root,
            &[IntermediateShardBlockSegments {
                shard_index,
                own_segments: &[(LocalSegmentIndex::ZERO, SegmentRoot::from([root; _]))],
                leaf_shard_blocks: &[],
            }],
        )
    };
    let shard_segment_roots = |root, is_new| {
        [ShardSegmentRoot {
            shard_index,
            segment_index: LocalSegmentIndex::ZERO,
            segment_root: SegmentRoot::from([root; _]),
            is_new,
        }]
    };

    let genesis_root = database.best_root();
    let c1 = persist_owned_block(&database, block_with_segment(1, genesis_root, 1)).unwrap();
    let c3 = *persist_chain(&database, c1, 2..=3, 0).last().unwrap();
    let a1 = persist_owned_block(&database, block_with_segment(1, genesis_root, 2)).unwrap();
    let a2 = persist_owned_block(&database, block_with_segment(2, a1, 2)).unwrap();
    let b2 = persist_owned_block(&database, block_with_segment(2, c1, 2)).unwrap();
    assert_eq!(database.best_root(), c3);

    for (descendant_block_root, root) in [(c3, 1), (c1, 1), (a2, 2), (a1, 2)] {
        assert_eq!(
            *database
                .shard_segment_roots(BlockNumber::ONE, &descendant_block_root)
                .unwrap(),
            shard_segment_roots(root, true),
        );
    }
    for (block_root, is_new) in [(a2, false), (b2, true)] {
        assert_eq!(
            *database
                .shard_segment_roots(BlockNumber::from(2), &block_root)
                .unwrap(),
            shard_segment_roots(2, is_new),
        );
    }
    assert_matches!(
        database.shard_segment_roots(BlockNumber::from(2), &a1),
        Err(ShardSegmentRootsError::BlockMissing { block_number }) if block_number == BlockNumber::from(2)
    );
}

#[test]
fn repeated_shard_segments_are_not_new() {
    /// Local segment index, root and whether the segment is new
    type Segment = (u64, u8, bool);

    // Segments of each block
    let test_cases: [&[&[Segment]]; _] = [
        // Repeated with the same root, also from more than one block back and out of a longer list
        &[
            &[(7, 1, true), (8, 1, true)],
            &[(8, 1, false), (9, 1, true)],
            &[(7, 1, false), (8, 1, false), (9, 1, false)],
        ],
        // Segment 7 is repeated before segment 8 is
        &[
            &[(7, 1, true), (8, 1, true)],
            &[(7, 1, false)],
            &[(8, 1, false)],
        ],
        // Replaced, then repeated with the new root
        &[
            &[(7, 1, true)],
            &[(7, 2, true), (8, 2, true)],
            &[(7, 2, false), (8, 2, false)],
        ],
        // Segment 8 has the same root as before, but segment 7 was replaced since
        &[
            &[(7, 1, true), (8, 1, true)],
            &[(7, 2, true)],
            &[(8, 1, true)],
        ],
        // The same, but segment 7 is replaced in the same block
        &[&[(7, 1, true), (8, 1, true)], &[(7, 2, true), (8, 1, true)]],
    ];

    for blocks in test_cases {
        let database = open_database(&MemoryStorageBackend::new());
        let shard_index = ShardIndex::new(1).unwrap();
        let mut parent_root = database.best_root();
        for (number, segments) in (1..).zip(blocks) {
            let own_segments = segments
                .iter()
                .map(|&(local_segment_index, root, _is_new)| {
                    (
                        LocalSegmentIndex::from(local_segment_index),
                        SegmentRoot::from([root; _]),
                    )
                })
                .collect::<Vec<_>>();
            parent_root = persist_owned_block(
                &database,
                beacon_chain_block_with_shard_segments(
                    number,
                    parent_root,
                    &[IntermediateShardBlockSegments {
                        shard_index,
                        own_segments: &own_segments,
                        leaf_shard_blocks: &[],
                    }],
                ),
            )
            .unwrap();

            let is_new = database
                .shard_segment_roots(BlockNumber::from(number), &parent_root)
                .unwrap()
                .iter()
                .map(|shard_segment_root| shard_segment_root.is_new)
                .collect::<Vec<_>>();
            let expected_is_new = segments
                .iter()
                .map(|&(_local_segment_index, _root, is_new)| is_new)
                .collect::<Vec<_>>();
            assert_eq!(is_new, expected_is_new, "{number} {blocks:?}");
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn shard_segment_roots_survive_persisting_and_reopen() {
    // genesis - c1 (segments of intermediate and leaf shards) - c2 (no segments) - c3 (segments of
    // an intermediate shard, the first one is in `c1` already) - c4 .. c6 (`c3` is written at soft
    // confirmation depth, `c1` is confirmed, `c4 .. c6` are not persisted)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let intermediate_shard_1 = ShardIndex::new(1).unwrap();
    let intermediate_shard_2 = ShardIndex::new(2).unwrap();
    // Leaf shards are children of intermediate shards with the same least significant bits
    let leaf_shard_1_1 = ShardIndex::new(1 | (1 << 10)).unwrap();
    let leaf_shard_1_2 = ShardIndex::new(1 | (2 << 10)).unwrap();
    let leaf_shard_2_1 = ShardIndex::new(2 | (1 << 10)).unwrap();
    let segment = |local_segment_index, root| {
        (
            LocalSegmentIndex::from(local_segment_index),
            SegmentRoot::from([root; _]),
        )
    };
    let shard_segment_root = |shard_index, local_segment_index, root, is_new| ShardSegmentRoot {
        shard_index,
        segment_index: LocalSegmentIndex::from(local_segment_index),
        segment_root: SegmentRoot::from([root; _]),
        is_new,
    };

    let mut chain = vec![database.best_root()];
    chain.push(
        persist_owned_block(
            &database,
            beacon_chain_block_with_shard_segments(
                1,
                chain[0],
                &[
                    IntermediateShardBlockSegments {
                        shard_index: intermediate_shard_1,
                        own_segments: &[segment(0, 1)],
                        leaf_shard_blocks: &[
                            (leaf_shard_1_1, &[]),
                            (leaf_shard_1_1, &[segment(0, 2), segment(1, 3)]),
                            (leaf_shard_1_2, &[segment(5, 4)]),
                        ],
                    },
                    IntermediateShardBlockSegments {
                        shard_index: intermediate_shard_1,
                        own_segments: &[segment(1, 5)],
                        leaf_shard_blocks: &[],
                    },
                    IntermediateShardBlockSegments {
                        shard_index: intermediate_shard_2,
                        own_segments: &[],
                        leaf_shard_blocks: &[(leaf_shard_2_1, &[segment(0, 6)])],
                    },
                ],
            ),
        )
        .unwrap(),
    );
    chain.push(persist_block(&database, 2, chain[1], 0).unwrap());
    chain.push(
        persist_owned_block(
            &database,
            beacon_chain_block_with_shard_segments(
                3,
                chain[2],
                &[IntermediateShardBlockSegments {
                    shard_index: intermediate_shard_1,
                    own_segments: &[segment(1, 5), segment(2, 7)],
                    leaf_shard_blocks: &[],
                }],
            ),
        )
        .unwrap(),
    );
    // Own segments of each intermediate shard block are followed by segments of its leaf shards
    let shard_segment_roots = [
        &[][..],
        &[
            shard_segment_root(intermediate_shard_1, 0, 1, true),
            shard_segment_root(leaf_shard_1_1, 0, 2, true),
            shard_segment_root(leaf_shard_1_1, 1, 3, true),
            shard_segment_root(leaf_shard_1_2, 5, 4, true),
            shard_segment_root(intermediate_shard_1, 1, 5, true),
            shard_segment_root(leaf_shard_2_1, 0, 6, true),
        ],
        &[],
        &[
            shard_segment_root(intermediate_shard_1, 1, 5, false),
            shard_segment_root(intermediate_shard_1, 2, 7, true),
        ],
    ];
    assert_shard_segment_roots(&database, &shard_segment_roots);

    chain.extend(persist_chain(&database, chain[3], 4..=6, 0));
    {
        let state = database.inner.state.read_blocking();
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        let persisted = matches!(
            state.block_tree.blocks()[3],
            [ClientDatabaseBlock::Persisted { .. }]
        );
        assert!(persisted);
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        let confirmed = matches!(
            state.block_tree.blocks()[5],
            [ClientDatabaseBlock::PersistedConfirmed { .. }]
        );
        assert!(confirmed);
    }
    assert_shard_segment_roots(&database, &shard_segment_roots);

    // Bodies are read back up to `c3`
    let database = reopen(database, &storage_backend);
    assert_eq!(database.best_root(), chain[3]);
    assert_shard_segment_roots(&database, &shard_segment_roots);
}

#[test]
fn rejected_segment_headers_are_not_added() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);

    assert_matches!(
        block_on(database.persist_segment_headers(vec![segment_header(1)])),
        Err(PersistSegmentHeadersError::FirstSegmentIndexZero { local_segment_index })
            if local_segment_index == LocalSegmentIndex::ONE
    );
    assert_eq!(database.last_segment_header(), None);

    block_on(database.persist_segment_headers(vec![segment_header(0), segment_header(1)])).unwrap();
    // Segment header `2` follows the stored ones, but the batch is rejected as a whole
    assert_matches!(
        block_on(database.persist_segment_headers(vec![segment_header(2), segment_header(4)])),
        Err(PersistSegmentHeadersError::MustFollowLastSegmentIndex {
            local_segment_index,
            last_local_segment_index,
        }) if local_segment_index == LocalSegmentIndex::from(4)
            && last_local_segment_index == LocalSegmentIndex::from(2)
    );
    assert_eq!(database.last_segment_header(), Some(segment_header(1)));
    assert_eq!(
        database.get_segment_header(LocalSegmentIndex::from(2)),
        None
    );

    block_on(database.persist_segment_headers(vec![segment_header(2)])).unwrap();

    let database = reopen(database, &storage_backend);

    assert_eq!(database.last_segment_header(), Some(segment_header(2)));
}

#[test]
fn rejected_super_segments_are_not_added() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);

    assert_matches!(
        block_on(database.persist_super_segments(&[super_segment(1, &[])])),
        Err(PersistSuperSegmentsError::FirstSegmentIndexZero { super_segment_index })
            if super_segment_index == SuperSegmentIndex::ONE
    );
    assert_eq!(database.last_super_segment_header(), None);

    block_on(database.persist_super_segments(&[super_segment(0, &[]), super_segment(1, &[])]))
        .unwrap();
    // Super segment `2` follows the stored ones, but the batch is rejected as a whole
    assert_matches!(
        block_on(database.persist_super_segments(&[
            super_segment(2, &[(ShardIndex::BEACON_CHAIN, 5)]),
            super_segment(4, &[]),
        ])),
        Err(PersistSuperSegmentsError::MustFollowLastSegmentIndex {
            super_segment_index,
            last_super_segment_index,
        }) if super_segment_index == SuperSegmentIndex::from(4)
            && last_super_segment_index == SuperSegmentIndex::from(2)
    );
    assert_eq!(
        database.last_super_segment_header(),
        Some(super_segment_header(1))
    );
    assert_eq!(
        database.get_super_segment_header(SuperSegmentIndex::from(2)),
        None
    );
    assert_eq!(
        database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
        None
    );

    assert!(block_on(database.persist_super_segments(&[super_segment(2, &[])])).unwrap());

    let database = reopen(database, &storage_backend);

    assert_eq!(
        database.last_super_segment_header(),
        Some(super_segment_header(2))
    );
    assert_eq!(
        database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
        None
    );
}

#[test]
fn fork_below_best_block_keeps_best_block() {
    // genesis - c1 .. c3 -+- c4 - c5 - c6 (best block)
    //                     \- a4 - a5 (imported below the best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=5, 0));
    let c5 = chain[5];

    let a4 = persist_block(&database, 4, chain[3], 1).unwrap();

    assert_eq!(database.best_root(), c5);
    assert!(database.header(&a4).is_some());

    // Both the best chain and the fork can still be extended
    let c6 = persist_block(&database, 6, c5, 0).unwrap();
    assert_eq!(database.best_root(), c6);
    persist_block(&database, 5, a4, 1).unwrap();
    assert_eq!(database.best_root(), c6);
}

#[test]
fn persisted_block_indicates_new_best_block() {
    // genesis - c1 -+- c2
    //               \- a2 - a3 (the new best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let is_new_best = |block: OwnedBeaconChainBlock| {
        let block_details = BlockDetails {
            mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
            system_contract_states: [].into_iter().collect(),
        };
        block_on(database.persist_block(block, block_details))
            .unwrap()
            .is_new_best
    };

    let c1 = beacon_chain_block(1, database.best_root(), 0);
    let c1_root = *c1.header.root();
    assert!(is_new_best(c1));
    assert!(is_new_best(beacon_chain_block(2, c1_root, 0)));

    let a2 = beacon_chain_block(2, c1_root, 1);
    let a2_root = *a2.header.root();
    assert!(!is_new_best(a2));

    let a3 = beacon_chain_block(3, a2_root, 1);
    let a3_root = *a3.header.root();
    assert!(is_new_best(a3));
    assert_eq!(database.best_root(), a3_root);
}

#[test]
fn pruned_fork_tip_is_unknown() {
    // genesis - c1 - c2 -+- c3 (best block)
    //                    +- a3 (oldest fork tip, pruned)
    //                    +- b3
    //                    \- d3 (added last, exceeds `max_fork_tips` together with the best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=3, 0));

    let a3 = persist_block(&database, 3, chain[2], 1).unwrap();
    let [b3, d3] = [2, 3].map(|salt| persist_block(&database, 3, chain[2], salt).unwrap());

    assert!(database.header(&a3).is_none());
    assert_matches!(
        block_on(database.block(&a3)),
        Err(ReadBlockError::UnknownBlockRoot)
    );
    for block_root in [b3, d3] {
        assert!(database.header(&block_root).is_some());
        block_on(database.block(&block_root)).unwrap();
    }
    assert_eq!(database.best_root(), chain[3]);
}

#[test]
fn pruned_fork_tip_keeps_parent_with_other_children() {
    // genesis -+- c1 -+- c2
    //          |      \- d2 (added last, exceeds `max_fork_tips`)
    //          \- a1 -+- a2 (oldest fork tip, pruned)
    //                 \- b2 (keeps `a1`, then extended with `b3`, the new best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();

    let c1 = persist_block(&database, 1, genesis_root, 0).unwrap();
    let a1 = persist_block(&database, 1, genesis_root, 1).unwrap();
    persist_block(&database, 2, c1, 0).unwrap();
    let a2 = persist_block(&database, 2, a1, 1).unwrap();
    let b2 = persist_block(&database, 2, a1, 2).unwrap();
    persist_block(&database, 2, c1, 3).unwrap();

    assert!(database.header(&a2).is_none());
    assert!(database.header(&a1).is_some());
    assert_eq!(
        database
            .ancestor_header(BlockNumber::ONE, &b2)
            .map(|header| *header.root()),
        Some(a1)
    );

    let b3 = persist_block(&database, 3, b2, 0).unwrap();
    assert_eq!(database.best_root(), b3);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn ancestor_header_includes_descendant() {
    // genesis - c1 - c2 -+- c3 - c4 -+- c5 (best block)
    //                    \- b3       \- a5
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=5, 0));

    // Levels without forks, at and below the best block
    for (number, block_root) in [(5, chain[5]), (3, chain[3])] {
        assert_eq!(
            ancestor_root(&database, number, &block_root),
            Some(block_root)
        );
    }

    // Levels with forks `a5` and `b3`, at and below the best block
    for (number, parent_root, block_root) in [(5, chain[4], chain[5]), (3, chain[2], chain[3])] {
        let fork_root = persist_block(&database, number, parent_root, 1).unwrap();
        for descendant_root in [block_root, fork_root] {
            assert_eq!(
                ancestor_root(&database, number, &descendant_root),
                Some(descendant_root)
            );
        }
    }
    assert_eq!(database.best_root(), chain[5]);

    assert_eq!(ancestor_root(&database, 4, &chain[3]), None);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reorgs_move_new_best_chain_to_fork_offset_zero() {
    // genesis - c1 .. c(fork_number) -+- c(fork_number + 1) .. c6 - c7 - c8 (best block again)
    //                                 \- a(fork_number + 1) .. a7 (best block first)
    //
    // Fork points `fork_number` from right below the best block to the deepest one that still
    // allows reorging back, which replaces `a(fork_number + 1) .. a7`, that is
    // `block_confirmation_depth - 1` blocks
    let block_confirmation_depth =
        u64::from(database_options(&MemoryStorageBackend::new()).block_confirmation_depth);
    let deepest_fork_number = usize::try_from(7 - (block_confirmation_depth - 1)).unwrap();
    for fork_number in deepest_fork_number..=5 {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=6, 0));

        // Fork reaching the best block number and then overtaking it
        let mut fork_chain = chain[..=fork_number].to_vec();
        fork_chain.extend(persist_chain(
            &database,
            chain[fork_number],
            u64::try_from(fork_number).unwrap() + 1..=7,
            1,
        ));
        assert_best_chain(&database, &fork_chain);

        // Reorg back to the original chain
        chain.extend(persist_chain(&database, chain[6], 7..=8, 0));
        assert_best_chain(&database, &chain);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_moves_best_chain_to_fork_offset_zero() {
    // genesis - c1 .. c3 -+- c4 .. c7 (best block, `c7` is not persisted)
    //                     \- a4 (written before `c4`)
    //
    // Blocks are written at block offset 1, so `a4` is above the fork pruning block offset from the
    // best block before reopening
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database_with_options(DatabaseOptions {
        soft_confirmation_depth: BlockNumber::ONE,
        ..database_options(&storage_backend)
    })
    .unwrap();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=4, 0));
    let a4 = persist_block(&database, 4, chain[3], 1).unwrap();
    // Persists `a4`, which ends up below the highest persisted block number
    chain.extend(persist_chain(&database, chain[4], 5..=7, 0));

    let database = reopen(database, &storage_backend);

    let persisted_best_number = highest_persisted_number(&database, 7);
    chain.truncate(usize::try_from(persisted_best_number + 1).unwrap());
    assert_best_chain(&database, &chain);
    assert!(database.header(&a4).is_some());
    persist_block(
        &database,
        persisted_best_number + 1,
        *chain.last().unwrap(),
        0,
    )
    .unwrap();
}

#[test]
fn block_with_unknown_parent_is_rejected() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();
    let unknown_root = *beacon_chain_block(0, BlockRoot::default(), 1).header.root();

    // With only the genesis block and with more blocks in memory
    for number in 1..=2 {
        assert_matches!(
            persist_block(&database, number, unknown_root, 0),
            Err(PersistBlockError::MissingParent)
        );
        persist_block(&database, number, database.best_root(), 0).unwrap();
    }
    assert_eq!(
        ancestor_root(&database, 0, &database.best_root()),
        Some(genesis_root)
    );
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn fork_with_unknown_parent_is_rejected() {
    // genesis - c1 - c2 -+- c3 - c4 (best block)
    //                    +- a3 (oldest fork tip, pruned) - a4 (rejected)
    //                    +- b3
    //                    \- d3 (added last, exceeds `max_fork_tips` together with the best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=3, 0));
    let a3 = persist_block(&database, 3, chain[2], 1).unwrap();
    for salt in [2, 3] {
        persist_block(&database, 3, chain[2], salt).unwrap();
    }
    assert!(database.header(&a3).is_none());
    chain.push(persist_block(&database, 4, chain[3], 0).unwrap());

    assert_matches!(
        persist_block(&database, 4, a3, 1),
        Err(PersistBlockError::MissingParent)
    );
    assert_best_chain(&database, &chain);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn known_block_is_rejected() {
    // genesis - c1 .. c10 (best block), then `c(10 - B)` is persisted again
    //
    // The original block is still in memory below block offset `soft_confirmation_depth` (3 in
    // tests) and already written from there on. A copy would be written to disk up to block offset
    // `soft_confirmation_depth`, because the next persist walk goes on from there through blocks in
    // memory, and would only be kept in memory deeper than that. `B` = 2 and 3 straddle the first
    // boundary, 3 and `block_confirmation_depth - 2` lie on either side of the second, and
    // `block_confirmation_depth - 2` is the deepest block offset where fork blocks are accepted.
    let block_confirmation_depth = 8;
    for block_offset in [2, 3, block_confirmation_depth - 2] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database_with_options(DatabaseOptions {
            block_confirmation_depth: BlockNumber::from(block_confirmation_depth),
            ..database_options(&storage_backend)
        })
        .unwrap();
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=10, 0));

        let number = 10 - block_offset;
        let parent_root = chain[usize::try_from(number - 1).unwrap()];
        let roots_before = block_and_fork_tip_roots(&database);
        assert_matches!(
            persist_block(&database, number, parent_root, 0),
            Err(PersistBlockError::AlreadyKnown),
            "{block_offset}"
        );
        assert_eq!(block_and_fork_tip_roots(&database), roots_before);
        assert!(
            database
                .header(&chain[usize::try_from(number).unwrap()])
                .is_some()
        );
        assert_best_chain(&database, &chain);
        assert_consistent(&database, 10);

        // Past the block offset where the copy would have been pruned together with the original
        // block
        extend_and_reopen(database, &storage_backend, block_confirmation_depth, 1);
    }
}

#[test]
fn known_genesis_block_is_rejected() {
    // The genesis block on a fresh database takes the same path as the first block synced on top
    // of it, which replaces the whole state
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();
    let roots_before = block_and_fork_tip_roots(&database);

    assert_matches!(
        persist_block(&database, 0, BlockRoot::default(), 0),
        Err(PersistBlockError::AlreadyKnown)
    );
    assert_eq!(block_and_fork_tip_roots(&database), roots_before);
    assert!(database.header(&genesis_root).is_some());
    assert_best_chain(&database, &[genesis_root]);
    persist_block(&database, 1, genesis_root, 0).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_after_fork_at_boundary_heights() {
    // genesis - c1 .. c(F-1) -+- cF .. c25 (best block)
    //                         \- aF (written before `cF`)
    //
    // Reopening reads blocks up to `c22` and prunes `aF` once `c(F + 4)` is read (the fork pruning
    // block offset is `block_confirmation_depth - 1`, 4 in tests). `F` is the first block after
    // genesis, the last height pruned while reopening and the deepest one that is still a fork
    // after reopening. Each is reopened, then extended and reopened again.
    for fork_number in [1, 18, 19] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=fork_number, 0));
        // Sibling of the best block, persisted together with it, but written before it
        let parent_root = chain[usize::try_from(fork_number - 1).unwrap()];
        persist_block(&database, fork_number, parent_root, 1).unwrap();
        let best_number = 25;
        persist_chain(
            &database,
            *chain.last().unwrap(),
            fork_number + 1..=best_number,
            0,
        );

        let database = reopen(database, &storage_backend);
        assert_consistent(&database, highest_persisted_number(&database, best_number));
        extend_and_reopen(database, &storage_backend, 10, 2);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_after_reorg_before_persisting() {
    // genesis - c1 .. c5 -+- c6
    //                     \- a6 .. a20 (best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=6, 0));
    // `c6` and `a6` are persisted together after the reorg, `a6` last
    let a6 = persist_block(&database, 6, chain[5], 1).unwrap();
    persist_chain(&database, a6, 7..=20, 1);

    let database = reopen(database, &storage_backend);
    assert_consistent(&database, highest_persisted_number(&database, 20));
    let database = extend_and_reopen(database, &storage_backend, 10, 2);
    extend_and_reopen(database, &storage_backend, 10, 3);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_after_reorg_after_persisting() {
    // genesis - c1 .. c16 -+- c17 .. c20
    //                      \- a17 .. a21 (best block, reorg of `block_confirmation_depth - 1`
    //                                     blocks)
    //
    // The fork is persisted after the original best chain or at the same time
    for fork_persisted_together in [false, true] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let mut chain = vec![database.best_root()];
        let fork_root = if fork_persisted_together {
            chain.extend(persist_chain(&database, chain[0], 1..=16, 0));
            let mut fork_root = chain[16];
            for number in 17..=18 {
                chain.push(persist_block(&database, number, *chain.last().unwrap(), 0).unwrap());
                fork_root = persist_block(&database, number, fork_root, 1).unwrap();
            }
            // The fork briefly leads with `a19` and the original best chain takes over again with
            // `c20`, `a17` is written right before `c17`
            fork_root = persist_block(&database, 19, fork_root, 1).unwrap();
            for number in 19..=20 {
                chain.push(persist_block(&database, number, *chain.last().unwrap(), 0).unwrap());
            }
            persist_block(&database, 20, fork_root, 1).unwrap()
        } else {
            chain.extend(persist_chain(&database, chain[0], 1..=20, 0));
            // `a17` and `a18` are written after `c17`, with the reorg below
            *persist_chain(&database, chain[16], 17..=20, 1)
                .last()
                .unwrap()
        };
        // Reorg
        let best_number = 21;
        persist_block(&database, best_number, fork_root, 1).unwrap();

        let database = reopen(database, &storage_backend);
        assert_consistent(&database, highest_persisted_number(&database, best_number));
        let database = extend_and_reopen(database, &storage_backend, 10, 2);
        extend_and_reopen(database, &storage_backend, 10, 3);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_after_late_fork() {
    // genesis - c1 .. c5 -+- c6 .. c9 - c10 .. c20 (without `reorg`, `a6` is pruned unwritten)
    //                     \- a6 - a7 .. a20 (with `reorg`, `a6` is written after `c6`)
    for reorg in [false, true] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=9, 0));
        // `c6` was already persisted, so `a6` can only be written after it
        let a6 = persist_block(&database, 6, chain[5], 1).unwrap();
        assert_eq!(database.best_root(), chain[9]);
        let (best_root, best_number) = if reorg {
            let fork_chain = persist_chain(&database, a6, 7..=10, 1);
            (*fork_chain.last().unwrap(), 10)
        } else {
            (chain[9], 9)
        };
        persist_chain(&database, best_root, best_number + 1..=20, 2);

        let database = reopen(database, &storage_backend);
        assert_consistent(&database, highest_persisted_number(&database, 20));
        extend_and_reopen(database, &storage_backend, 10, 3);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn consecutive_reopens_with_shallow_fork() {
    // genesis - c1 .. c14 -+- c15 .. c20 (best block)
    //                      \- a15 (written before `c15`)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=15, 0));
    // `a15` is too close to the top to be confirmed on the first reopen
    persist_block(&database, 15, chain[14], 1).unwrap();
    persist_chain(&database, chain[15], 16..=20, 0);

    let database = reopen(database, &storage_backend);
    assert_consistent(&database, highest_persisted_number(&database, 20));
    let database = extend_and_reopen(database, &storage_backend, 10, 2);
    extend_and_reopen(database, &storage_backend, 10, 3);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_after_fork_at_reopened_top() {
    // genesis - c1 .. c(P-1) -+- cP -+- c(P+1) .. c20 (lost on the first reopen)
    //                         |      \- b(P+1) .. b20 (without `reorg`)
    //                         \- aP (written after `cP` is read) - a(P+1) .. a20 (with `reorg`)
    //
    // `P` is the highest persisted block number on the first reopen
    for reorg in [false, true] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=20, 0));
        let persisted_best_number = highest_persisted_number(&database, 20);
        let database = reopen(database, &storage_backend);
        assert_consistent(&database, persisted_best_number);

        // `aP` is persisted after `cP` was read when reopening
        let persisted_best_index = usize::try_from(persisted_best_number).unwrap();
        let parent_root = chain[persisted_best_index - 1];
        let fork_root = persist_block(&database, persisted_best_number, parent_root, 1).unwrap();
        if reorg {
            persist_chain(&database, fork_root, persisted_best_number + 1..=20, 1);
        } else {
            let best_root = chain[persisted_best_index];
            persist_chain(&database, best_root, persisted_best_number + 1..=20, 2);
        }

        let database = reopen(database, &storage_backend);
        assert_consistent(&database, highest_persisted_number(&database, 20));
        let database = extend_and_reopen(database, &storage_backend, 10, 3);
        extend_and_reopen(database, &storage_backend, 10, 4);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_after_interrupted_writes() {
    // genesis - c1 .. c4 -+- c5 .. c12 -+- c13 .. c16
    //                     \- a5         \- b13 .. b17 (reorg, writes cut short)
    //
    // The reorg to `b17` prunes `c13 .. c16` and writes two blocks: `b13`, then `b14`
    for num_writes in 0..=2 {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=5, 0));
        // `a5` is pruned while reopening, once `c9` is read
        persist_block(&database, 5, chain[4], 1).unwrap();
        chain.extend(persist_chain(&database, chain[5], 6..=16, 0));
        let b16 = *persist_chain(&database, chain[12], 13..=16, 1)
            .last()
            .unwrap();

        storage_backend.limit_writes(Some(num_writes));
        persist_block(&database, 17, b16, 1).unwrap();
        storage_backend.limit_writes(None);

        // The new highest block number only reaches the disk with the second write
        let persisted_best_number = if num_writes < 2 {
            highest_persisted_number(&database, 16)
        } else {
            highest_persisted_number(&database, 17)
        };
        let database = reopen(database, &storage_backend);
        assert_consistent(&database, persisted_best_number);
        extend_and_reopen(database, &storage_backend, 10, 2);
    }
}

/// What a database knows from storage items of all kinds
#[derive(Debug, Clone, PartialEq)]
struct ReadStorageItems {
    /// See [`block_and_fork_tip_roots()`]
    block_and_fork_tip_roots: (Vec<Vec<BlockRoot>>, Vec<BlockRoot>),
    last_segment_header: Option<SegmentHeader>,
    last_super_segment_header: Option<SuperSegmentHeader>,
    beacon_chain_max_local_segment_index: Option<LocalSegmentIndex>,
}

impl ReadStorageItems {
    fn new(database: &Database) -> Self {
        Self {
            block_and_fork_tip_roots: block_and_fork_tip_roots(database),
            last_segment_header: database.last_segment_header(),
            last_super_segment_header: database.last_super_segment_header(),
            beacon_chain_max_local_segment_index: database
                .shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
        }
    }

    /// Root of the oldest canonical block
    fn oldest_block_root(&self) -> BlockRoot {
        self.block_and_fork_tip_roots.0.last().unwrap()[0]
    }

    /// Without blocks older than `oldest_root`
    fn blocks_from(&self, oldest_root: BlockRoot) -> Self {
        let mut read = self.clone();
        let num_block_offsets = read
            .block_and_fork_tip_roots
            .0
            .iter()
            .position(|block_roots| block_roots.contains(&oldest_root))
            .unwrap()
            + 1;
        read.block_and_fork_tip_roots.0.truncate(num_block_offsets);

        read
    }
}

/// Temporary page group header of page group `page_group_index` of `storage_backend` with its
/// sequence number, `None` if it doesn't have one
fn temporary_page_group_header(
    storage_backend: &MemoryStorageBackend,
    page_group_index: u32,
) -> Option<StorageItemContainer<StorageItemPageGroupHeader>> {
    let page_group_size = block_on(read_database_parameters(storage_backend))
        .unwrap()
        .page_group_size;

    block_on(read_storage_item_at::<_, StorageItemPageGroupHeader>(
        storage_backend,
        &mut OwnedPages::default(),
        page_group_index * page_group_size,
    ))
    .unwrap()
    .filter(|container| container.storage_item.page_group_kind == PageGroupKind::Temporary)
}

/// Base block page offset recorded in the temporary page group header of the page group of
/// `page_offset`
fn recorded_base_page_offset(storage_backend: &MemoryStorageBackend, page_offset: u32) -> u32 {
    let page_group_size = block_on(read_database_parameters(storage_backend))
        .unwrap()
        .page_group_size;

    temporary_page_group_header(storage_backend, page_offset / page_group_size)
        .unwrap()
        .storage_item
        .base_page_offset()
        .unwrap()
}

/// Indices of page groups whose page group headers `writes` write, in that order
fn page_groups_of_page_group_headers(
    writes: &[(u32, u32)],
    page_group_size: NonZeroU32,
) -> Vec<u32> {
    writes
        .iter()
        .filter(|&&(page_offset, _num_pages)| page_offset.is_multiple_of(page_group_size.get()))
        .map(|&(page_offset, _num_pages)| page_offset / page_group_size)
        .collect()
}

/// What [`crash_and_reopen_twice()`] read
struct ReadAfterReopeningTwice {
    /// Storage items read after the first reopen
    first: ReadStorageItems,
    /// Page offset and number of pages of each write before the first reopen
    writes: Vec<(u32, u32)>,
    /// Storage items read after the second reopen
    second: ReadStorageItems,
    /// Whether losing the first write after the segment header loses nothing, because the
    /// temporary log starts after it
    nothing_lost: bool,
}

/// Write storage items of all kinds into a new database with [`CRASH_PAGE_GROUP_SIZE`] after
/// `fault` of the write at the given index (counted from the first write of a storage item) and
/// with only `num_writes` writes reaching the pages, as if the process was killed. Reopen and check
/// that the database is consistent. Then write a segment header and blocks, reopen and check again.
/// With `lose_write`, the first write after the segment header is lost while later ones reach the
/// pages.
fn crash_and_reopen_twice(
    fault: Option<(usize, Fault)>,
    num_writes: Option<usize>,
    lose_write: bool,
) -> ReadAfterReopeningTwice {
    // genesis - c1 .. c5 -+- c6 - c7
    //                     \- a6 .. a12 (best block)
    //
    // With segment headers and super segments in between, a few storage items fill a page group
    let storage_backend = MemoryStorageBackend::with_min_size(CRASH_PAGE_GROUP_SIZE);
    let num_writes_before = storage_backend.writes().len();
    if let Some((write_index, fault)) = fault {
        storage_backend.fail_write(write_index, fault);
    }
    storage_backend.limit_writes(num_writes);
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=7, 0));
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    let a6 = persist_block(&database, 6, chain[5], 1).unwrap();
    block_on(
        database.persist_super_segments(&[super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)])]),
    )
    .unwrap();
    // Fills a page, which goes to the permanent log, the rest goes to the temporary log
    block_on(database.persist_segment_headers((1..=48).map(segment_header).collect())).unwrap();
    // Reorg with `a8`
    persist_chain(&database, a6, 7..=12, 1);
    let writes = storage_backend.writes().split_off(num_writes_before);
    storage_backend.limit_writes(None);

    let database = reopen(database, &storage_backend);
    let best_number = u64::from(database.best_header().header().prefix.number);
    assert_consistent(&database, best_number);
    let first = ReadStorageItems::new(&database);

    // Segment headers are written at the end of the log. A segment header may be the same as the
    // one with the same index written before the crash, which may still be in the pages after the
    // end of the log with storage items after it, and those storage items must not continue the
    // log. Two storage items of one segment header each are written, so in a database that starts
    // empty, the first write after them is the next page group entry in front of genesis.
    let next_local_segment_index = database.last_segment_header().map_or(0, |segment_header| {
        u64::from(segment_header.index.as_inner()) + 1
    });
    let next_segment_headers =
        [next_local_segment_index, next_local_segment_index + 1].map(segment_header);
    for next_segment_header in next_segment_headers {
        block_on(database.persist_segment_headers(vec![next_segment_header])).unwrap();
    }
    let num_writes_before = storage_backend.writes().len();
    if lose_write {
        storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    }
    let new_best_number = best_number + 22;
    persist_chain(
        &database,
        database.best_root(),
        best_number + 1..=new_best_number,
        2,
    );
    let writes_after_segment_header = storage_backend.writes().split_off(num_writes_before);
    // The temporary log starts at the base block recorded in the temporary page group header of the
    // page group of the last write
    let (last_page_offset, _num_pages) = *writes_after_segment_header.last().unwrap();
    let base_page_offset = recorded_base_page_offset(&storage_backend, last_page_offset);
    let nothing_lost =
        page_groups_of_page_group_headers(&writes_after_segment_header[1..], CRASH_PAGE_GROUP_SIZE)
            .contains(&(base_page_offset / CRASH_PAGE_GROUP_SIZE));

    let database = reopen(database, &storage_backend);
    let (_oldest_number, reopened_best_number) = assert_consistent_retained(&database);
    assert_eq!(
        database.last_segment_header(),
        Some(next_segment_headers[1])
    );
    let second = ReadStorageItems::new(&database);
    if !lose_write {
        assert_eq!(
            reopened_best_number,
            highest_persisted_number(&database, new_best_number)
        );
        assert_eq!(
            persisted_write_location(&database, &second.oldest_block_root()).page_offset,
            base_page_offset
        );
    }

    ReadAfterReopeningTwice {
        first,
        writes,
        second,
        nothing_lost,
    }
}

/// [`crash_and_reopen_twice()`] without and with the write after the segment header lost, checks
/// what is read after losing it and returns the run without loss
fn crash_and_reopen(
    fault: Option<(usize, Fault)>,
    num_writes: Option<usize>,
) -> ReadAfterReopeningTwice {
    let without_loss = crash_and_reopen_twice(fault, num_writes, false);
    let with_loss = crash_and_reopen_twice(fault, num_writes, true);
    // Unless nothing is lost, the log ends in front of the lost write, and blocks written after it
    // are not read
    let expected_read = if without_loss.nothing_lost {
        without_loss.second.clone()
    } else {
        ReadStorageItems {
            last_segment_header: without_loss.second.last_segment_header,
            ..without_loss.first.clone()
        }
    };
    assert_eq!(with_loss.second, expected_read);

    without_loss
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Reopening many times is safe code, too slow under Miri"
)]
fn crash_at_any_write_leaves_consistent_database() {
    // Whether losing the write after the segment header in `crash_and_reopen()` loses nothing, for
    // every call. Both outcomes occur.
    let mut nothing_lost_outcomes = Vec::new();
    let without_crash = crash_and_reopen(None, None);
    nothing_lost_outcomes.push(without_crash.nothing_lost);
    let writes = without_crash.writes;
    // The chain parameters and the page of segment headers are the only writes to the first page
    // group, which holds the permanent log
    assert_eq!(
        writes
            .iter()
            .filter(|&&(page_offset, _num_pages)| page_offset < CRASH_PAGE_GROUP_SIZE.get())
            .collect::<Vec<_>>(),
        [&(1, 1), &(2, 1)]
    );
    // Storage items read when only the writes in front of the write at each index reached the
    // pages, as if the process was killed right after them
    let read_after_writes = (0..writes.len())
        .map(|num_writes| {
            let reopened = crash_and_reopen(None, Some(num_writes));
            nothing_lost_outcomes.push(reopened.nothing_lost);
            reopened.first
        })
        .collect::<Vec<_>>();

    for (write_index, (_page_offset, num_pages)) in writes.into_iter().enumerate() {
        // The write is lost while later ones reach the pages, so the log ends in front of it
        let reopened = crash_and_reopen(Some((write_index, Fault::Tear { num_pages: 0 })), None);
        nothing_lost_outcomes.push(reopened.nothing_lost);
        assert_eq!(
            reopened.first, read_after_writes[write_index],
            "Lost write {write_index}"
        );
        // Only the first page of the write reaches the pages and later writes are lost, so the log
        // ends in front of the storage item of the write. A write of a single page can't be torn,
        // stopping right after it is the same.
        if num_pages > 1 {
            let reopened = crash_and_reopen(
                Some((write_index, Fault::Tear { num_pages: 1 })),
                Some(write_index + 1),
            );
            nothing_lost_outcomes.push(reopened.nothing_lost);
            assert_eq!(
                reopened.first, read_after_writes[write_index],
                "Torn write {write_index}"
            );
        }
    }
    assert!(nothing_lost_outcomes.contains(&true) && nothing_lost_outcomes.contains(&false));
}

/// Persist a canonical chain (`c`) and a fork (`a`) that split after `c3`: for every block number
/// in `4..=interleave_until` a canonical block and then a fork block, after that only fork blocks
/// up to `fork_until`. Returns roots of the canonical chain from genesis and the result of
/// persisting the last fork block.
fn interleaved_fork(
    database: &Database,
    interleave_until: u64,
    fork_until: u64,
) -> (Vec<BlockRoot>, Result<BlockRoot, PersistBlockError>) {
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(database, chain[0], 1..=3, 0));
    let mut fork_root = chain[3];
    let mut result = Ok(fork_root);
    for number in 4..=fork_until {
        if number <= interleave_until {
            chain.push(persist_block(database, number, *chain.last().unwrap(), 0).unwrap());
        }
        result = persist_block(database, number, fork_root, 1);
        match &result {
            Ok(block_root) => fork_root = *block_root,
            Err(_) => break,
        }
    }

    (chain, result)
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reorg_of_confirmation_depth_minus_one_blocks() {
    // genesis - c1 .. c3 -+- c4 .. c7
    //                     \- a4 .. a8 (best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let (_chain, result) = interleaved_fork(
        &database,
        3 + block_confirmation_depth - 1,
        3 + block_confirmation_depth,
    );
    assert_eq!(database.best_root(), result.unwrap());
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reorgs_of_confirmation_depth_blocks_and_deeper_are_rejected() {
    // genesis - c1 .. c3 -+- c4 .. c(3 + block_confirmation_depth + extra) (best block)
    //                     \- a4 .. (pruned with `a4` once `c(3 + block_confirmation_depth)` is the
    //                            best block)
    //
    // `extra` is `0` for a reorg of `block_confirmation_depth` blocks and `1` for a reorg of
    // `block_confirmation_depth + 1` blocks
    for extra in [0, 1] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        let block_confirmation_depth = block_confirmation_depth(&database);
        let (chain, result) = interleaved_fork(
            &database,
            3 + block_confirmation_depth + extra,
            3 + block_confirmation_depth + extra + 1,
        );
        assert!(result.is_err(), "{extra}: {result:?}");
        assert_best_chain(&database, &chain);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn forks_are_only_accepted_above_fork_pruning_block_offset() {
    // genesis - c1 .. c3 -+- c4 -+- c5 .. c8 (best block)
    //                     |      \- b5 (block offset `block_confirmation_depth - 2`) - b6 .. b9
    //                     |          (best block, reorg)
    //                     \- a4 (block offset `block_confirmation_depth - 1`, rejected)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(
        &database,
        chain[0],
        1..=3 + block_confirmation_depth,
        0,
    ));

    assert_matches!(
        persist_block(&database, 4, chain[3], 1),
        Err(PersistBlockError::OutsideAcceptableRange)
    );
    assert_best_chain(&database, &chain);

    let mut fork_chain = chain[..=4].to_vec();
    fork_chain.extend(persist_chain(
        &database,
        chain[4],
        5..=4 + block_confirmation_depth,
        2,
    ));
    assert_best_chain(&database, &fork_chain);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn forks_at_fork_pruning_block_offset_are_pruned_with_descendants() {
    // genesis - c1 -+- c2 .. c4 -+- c5 (best block) - c6 (new best block)
    //               |            \- b5 (kept) - b6
    //               \- a2 -+- a3 - a4 (pruned with `a2`) - a5 (rejected)
    //                      \- d3 (pruned with `a2`)
    //
    // `max_fork_tips` keeps all four fork tips until `a2` is pruned
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database_with_options(DatabaseOptions {
        max_fork_tips: NonZeroUsize::new(4).unwrap(),
        ..database_options(&storage_backend)
    })
    .unwrap();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=5, 0));
    let fork_chain = persist_chain(&database, chain[1], 2..=4, 1);
    let d3 = persist_block(&database, 3, fork_chain[0], 2).unwrap();
    let b5 = persist_block(&database, 5, chain[4], 3).unwrap();
    for block_root in fork_chain.iter().chain([&d3]) {
        assert!(database.header(block_root).is_some());
    }

    chain.push(persist_block(&database, 6, chain[5], 0).unwrap());

    for block_root in fork_chain.iter().chain([&d3]) {
        assert!(database.header(block_root).is_none());
    }
    assert_matches!(
        persist_block(&database, 5, fork_chain[2], 1),
        Err(PersistBlockError::MissingParent)
    );
    assert!(database.header(&b5).is_some());
    persist_block(&database, 6, b5, 3).unwrap();
    assert_best_chain(&database, &chain);
}

#[test]
fn block_details_are_dropped_from_memory_at_block_confirmation_depth() {
    // genesis - c1 .. c4 -+- c5 .. c(3 + block_confirmation_depth) (best block)
    //                     \- a5 (block offset `block_confirmation_depth - 2`, the deepest accepted
    //                         fork block, block details of its parent `c4` are still in memory)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let best_number = 3 + block_confirmation_depth;
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=best_number, 0));

    {
        let state = database.inner.state.read_blocking();
        let block_offset = usize::try_from(block_confirmation_depth).unwrap();
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        let confirmed = matches!(
            state.block_tree.blocks()[block_offset],
            [ClientDatabaseBlock::PersistedConfirmed { .. }]
        );
        assert!(confirmed);
    }
    for (number, block_root) in (0..).zip(&chain) {
        let block_offset = best_number - number;
        assert_eq!(
            database.header_with_details(block_root).is_some(),
            block_offset < block_confirmation_depth,
            "{block_offset}"
        );
        assert!(database.header(block_root).is_some(), "{block_offset}");
    }

    // The deepest fork block that is accepted, block import reads block details of its parent
    let fork_block_offset =
        u64::try_from(database.inner.options.fork_pruning_block_offset()).unwrap() - 1;
    let fork_number = best_number - fork_block_offset;
    let parent_root = chain[usize::try_from(fork_number - 1).unwrap()];
    assert!(database.header_with_details(&parent_root).is_some());
    persist_block(&database, fork_number, parent_root, 1).unwrap();
}

#[test]
fn retention_depth_covers_lookups_of_consensus_and_reopen_slack() {
    // With `block_confirmation_depth = 5` and `soft_confirmation_depth = 3`, the values of each
    // case make one term of the beacon chain the largest. Intermediate and leaf shards look up
    // blocks down to `block_confirmation_depth` in every case.
    for (
        (
            retarget_interval,
            entropy_injection_interval,
            entropy_injection_lookback_depth,
            shard_rotation_interval,
            shard_rotation_delay,
            shard_confirmation_depth,
            write_buffer_size,
        ),
        expected_beacon_chain_lookback_depth,
        expected_reopen_slack,
    ) in [
        // `2 * 5 + 0 - 2` for shard segment roots
        ((0, 0, 1, 0, 0, 0, 0), 8, 4),
        // `5 - 2 + 7` for the retarget interval
        ((7, 0, 1, 0, 0, 0, 0), 10, 4),
        // `5 - 2 + 3 * 3` for entropy injection
        ((0, 3, 3, 0, 0, 0, 0), 12, 4),
        // `5 - 2 + 6 + 5 - 1` for shard rotation
        ((0, 0, 1, 5, 6, 0, 0), 13, 4),
        // `2 * 5 + 9 - 2` for shard segment roots
        ((0, 0, 1, 0, 0, 9, 0), 17, 4),
        // `3 + 2` writes in flight
        ((0, 0, 1, 0, 0, 0, 2), 8, 5),
    ] {
        let options = ClientDatabaseInnerOptions {
            write_buffer_size,
            block_confirmation_depth: BlockNumber::from(5),
            shard_confirmation_depth: BlockNumber::from(shard_confirmation_depth),
            retarget_interval: BlockNumber::from(retarget_interval),
            entropy_injection_interval: BlockNumber::from(entropy_injection_interval),
            entropy_injection_lookback_depth: NonZeroU8::new(entropy_injection_lookback_depth)
                .unwrap(),
            shard_rotation_interval: BlockNumber::from(shard_rotation_interval),
            shard_rotation_delay: BlockNumber::from(shard_rotation_delay),
            retained_segments: NonZeroU64::MIN,
            max_block_size: MAX_BLOCK_SIZE,
            upper_bound_history_size: UPPER_BOUND_HISTORY_SIZE,
            upper_bound_global_history_size: UPPER_BOUND_GLOBAL_HISTORY_SIZE,
            orphaned_blocks_budget: ORPHANED_BLOCKS_BUDGET,
            segment_size: SEGMENT_SIZE,
            soft_confirmation_depth: BlockNumber::from(3),
            max_fork_tips: NonZeroUsize::MIN,
            max_fork_tip_distance: BlockNumber::ONE,
        };

        for shard_kind in [RealShardKind::IntermediateShard, RealShardKind::LeafShard] {
            assert_eq!(
                options.lookback_depth(shard_kind),
                BlockNumber::from(5),
                "{shard_kind:?} {options:?}"
            );
        }
        assert_eq!(
            options.lookback_depth(RealShardKind::BeaconChain),
            BlockNumber::from(expected_beacon_chain_lookback_depth),
            "{options:?}"
        );
        assert_eq!(
            options.reopen_slack(options.soft_confirmation_depth),
            BlockNumber::from(expected_reopen_slack),
            "{options:?}"
        );
    }
}

/// Block offset of the oldest block retained by [`retention_database()`] when segments don't limit
/// retention: lookback depth `2 * 2 + 1 - 2` for shard segment roots and reopen slack `1 + 1`. The
/// archiver resumes from the newest segment whose last archived block is at most `best - 4`, after
/// reopen slack and block confirmation depth `2`.
const RETENTION_DEPTH: u64 = 5;

/// Database on `storage_backend` with the smallest depths that retains `retained_segments` segments
fn retention_database(storage_backend: &MemoryStorageBackend, retained_segments: u64) -> Database {
    open_database_with_options(retention_options(storage_backend, retained_segments)).unwrap()
}

/// Options of [`retention_database()`] for a database on `storage_backend`
fn retention_options<StorageBackend>(
    storage_backend: &StorageBackend,
    retained_segments: u64,
) -> DatabaseOptions<StorageBackend>
where
    StorageBackend: Clone,
{
    DatabaseOptions {
        block_confirmation_depth: BlockNumber::from(2),
        shard_confirmation_depth: BlockNumber::ONE,
        retarget_interval: BlockNumber::ONE,
        entropy_injection_interval: BlockNumber::ONE,
        entropy_injection_lookback_depth: NonZeroU8::MIN,
        shard_rotation_interval: BlockNumber::ONE,
        shard_rotation_delay: BlockNumber::ONE,
        retained_segments: NonZeroU64::new(retained_segments).unwrap(),
        soft_confirmation_depth: BlockNumber::ONE,
        ..database_options(storage_backend)
    }
}

/// Persist segment headers starting with segment `0`, whose last archived blocks are
/// `last_archived_block_numbers`
fn persist_segments(database: &Database, last_archived_block_numbers: &[u64]) {
    let segment_headers = (0..)
        .zip(last_archived_block_numbers)
        .map(
            |(local_segment_index, &last_archived_block_number)| SegmentHeader {
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::from(last_archived_block_number).into(),
                    archived_progress: ArchivedBlockProgress::new_complete(),
                },
                ..segment_header(local_segment_index)
            },
        )
        .collect();

    block_on(database.persist_segment_headers(segment_headers)).unwrap();
}

/// Check whether the block at `number` of `chain` (which starts with genesis) is retained, and that
/// all ways to read it agree
fn assert_retained(database: &Database, chain: &[BlockRoot], number: u64, retained: bool) {
    let block_root = chain[usize::try_from(number).unwrap()];
    let block_number = BlockNumber::from(number);
    let best_root = database.best_root();

    assert_eq!(database.header(&block_root).is_some(), retained, "{number}");
    assert_eq!(
        ancestor_root(database, number, &best_root),
        retained.then_some(block_root),
        "{number}"
    );
    let result = database.shard_segment_roots(block_number, &best_root);
    if retained {
        assert!(result.is_ok(), "{number}");
        assert_eq!(
            *block_on(database.block(&block_root)).unwrap().header.root(),
            block_root
        );
    } else {
        assert_matches!(
            result,
            Err(ShardSegmentRootsError::BlockMissing { block_number: missing_block_number })
                if missing_block_number == block_number,
            "{number}"
        );
        assert_matches!(
            block_on(database.block(&block_root)),
            Err(ReadBlockError::UnknownBlockRoot),
            "{number}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Retention is safe code, too slow under Miri")]
fn blocks_below_retention_depth_are_dropped() {
    // genesis - c1 .. c7, segments whose last archived blocks are `3` are added at `c6`. The
    // archiver resumes from segment `1` at `c7` and a single segment is retained, which keeps
    // blocks from `c3` on, so segments don't limit retention there.
    let storage_backend = MemoryStorageBackend::new();
    let database = retention_database(&storage_backend, 1);
    let mut chain = vec![database.best_root()];

    // Nothing is dropped without segment headers
    chain.extend(persist_chain(&database, chain[0], 1..=6, 0));
    assert_retained(&database, &chain, 0, true);
    persist_segments(&database, &[3, 3]);

    chain.push(persist_block(&database, 7, chain[6], 0).unwrap());
    assert_retained(&database, &chain, 7 - RETENTION_DEPTH - 1, false);
    assert_retained(&database, &chain, 7 - RETENTION_DEPTH, true);
}

#[test]
#[cfg_attr(miri, ignore = "Retention is safe code, too slow under Miri")]
fn blocks_of_retained_segments_are_kept() {
    // genesis - c1 .. c9, segments whose last archived blocks are `1`, `2`, `4` and `6` and two
    // segments are retained. A segment is recreated from the last archived block of the segment
    // before it.
    let storage_backend = MemoryStorageBackend::new();
    let database = retention_database(&storage_backend, 2);
    persist_segments(&database, &[1, 2, 4, 6]);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=7, 0));

    // The archiver resumes from segment `1`, there is no segment two segments before it
    assert_retained(&database, &chain, 0, true);

    // The archiver resumes from segment `2`, segments `1` and `2` are recreated from the last
    // archived block of segment `0`
    chain.push(persist_block(&database, 8, chain[7], 0).unwrap());
    assert_retained(&database, &chain, 0, false);
    assert_retained(&database, &chain, 1, true);
    chain.push(persist_block(&database, 9, chain[8], 0).unwrap());
    assert_retained(&database, &chain, 1, true);
}

#[test]
#[cfg_attr(miri, ignore = "Retention is safe code, too slow under Miri")]
fn referenced_block_is_retained_until_the_reference_is_dropped() {
    // genesis - c1 .. c8, `c1` is referenced until `c8` is imported. Segments don't limit
    // retention, like in `blocks_below_retention_depth_are_dropped()`.
    let storage_backend = MemoryStorageBackend::new();
    let database = retention_database(&storage_backend, 1);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=6, 0));
    persist_segments(&database, &[3, 3]);
    let header = database.header(&chain[1]).unwrap();

    chain.push(persist_block(&database, 7, chain[6], 0).unwrap());
    assert_retained(&database, &chain, 0, false);
    assert_retained(&database, &chain, 1, true);

    drop(header);
    chain.push(persist_block(&database, 8, chain[7], 0).unwrap());
    assert_retained(&database, &chain, 1, false);
}

#[test]
#[cfg_attr(miri, ignore = "Retention is safe code, too slow under Miri")]
fn blocks_not_written_yet_are_retained() {
    // genesis - c1 .. c8, `c1` is made a block that is only in memory before `c7` and one that is
    // being written before `c8`, as if its writes failed or didn't finish. Segments don't limit
    // retention, like in `blocks_below_retention_depth_are_dropped()`.
    let storage_backend = MemoryStorageBackend::new();
    let database = retention_database(&storage_backend, 1);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=6, 0));
    persist_segments(&database, &[3, 3]);
    let c1 = chain[1];
    let replace_c1 = |writing: bool| {
        let block = block_on(database.block(&c1)).unwrap();
        let mut state = database.inner.state.write_blocking();
        let c1_block = state.block_tree_mut().block_mut(&c1).unwrap();
        let block_details = BlockDetails {
            mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
            system_contract_states: [].into_iter().collect(),
        };
        let beacon_chain_block_details = Some(BeaconChainBlockDetails::new(block.body.body(), []));
        *c1_block = if writing {
            ClientDatabaseBlock::Writing {
                block,
                block_details,
                beacon_chain_block_details,
            }
        } else {
            ClientDatabaseBlock::InMemory {
                block,
                block_details,
                beacon_chain_block_details,
            }
        };
    };

    replace_c1(false);
    chain.push(persist_block(&database, 7, chain[6], 0).unwrap());
    assert_retained(&database, &chain, 0, false);
    assert_retained(&database, &chain, 1, true);

    replace_c1(true);
    chain.push(persist_block(&database, 8, chain[7], 0).unwrap());
    assert_retained(&database, &chain, 1, true);
}

/// Page group size of [`database_freeing_page_groups()`]. Eight storage items of one page fit after
/// the temporary page group header, more than the storage item of up to three pages written again
/// for each base block. In smaller page groups, the minimum size counts fewer usable pages per page
/// group, so many more blocks are needed before page groups are reused.
const FREEING_PAGE_GROUP_SIZE: NonZeroU32 = NonZeroU32::new(10).unwrap();
/// The number of blocks each segment of [`persist_chain_with_segments()`] archives
const FREEING_SEGMENT_SIZE: u64 = 4;

/// [`retention_database()`] retaining one segment on a storage backend of its minimum size with
/// page groups of [`FREEING_PAGE_GROUP_SIZE`] pages.
///
/// Like the archiver does on a new database, segment `0` with genesis as its last archived block
/// is persisted before genesis is written, with a super segment that includes it and shard 1
/// segment 3.
fn database_freeing_page_groups() -> (MemoryStorageBackend, Database) {
    let storage_backend = MemoryStorageBackend::with_size(
        min_num_pages(&retention_options(&(), 1), FREEING_PAGE_GROUP_SIZE),
        FREEING_PAGE_GROUP_SIZE,
    );
    let database = retention_database(&storage_backend, 1);
    persist_segments(&database, &[0]);
    block_on(database.persist_super_segments(&[super_segment(
        0,
        &[
            (ShardIndex::BEACON_CHAIN, 0),
            (ShardIndex::new(1).unwrap(), 3),
        ],
    )]))
    .unwrap();

    (storage_backend, database)
}

/// [`persist_chain()`] that also persists segments like on a real chain.
///
/// Each block confirms the block [`block_confirmation_depth()`] below it. Once the number of the
/// confirmed block is a multiple of [`FREEING_SEGMENT_SIZE`], a segment that ends with that block
/// is persisted, with a super segment that includes it. Segments that the database has already are
/// skipped.
fn persist_chain_with_segments(
    database: &Database,
    mut parent_root: BlockRoot,
    numbers: RangeInclusive<u64>,
    salt: u64,
) -> Vec<BlockRoot> {
    numbers
        .map(|number| {
            parent_root = persist_block(database, number, parent_root, salt).unwrap();
            if let Some(confirmed_number) = number.checked_sub(block_confirmation_depth(database))
                && confirmed_number.is_multiple_of(FREEING_SEGMENT_SIZE)
            {
                let local_segment_index = confirmed_number / FREEING_SEGMENT_SIZE;
                block_on(database.persist_segment_headers(vec![SegmentHeader {
                    last_archived_block: LastArchivedBlock {
                        number: BlockNumber::from(confirmed_number).into(),
                        archived_progress: ArchivedBlockProgress::new_complete(),
                    },
                    ..segment_header(local_segment_index)
                }]))
                .unwrap();
                block_on(database.persist_super_segments(&[super_segment(
                    local_segment_index,
                    &[(ShardIndex::BEACON_CHAIN, local_segment_index)],
                )]))
                .unwrap();
            }

            parent_root
        })
        .collect()
}

/// Segment headers and super segment headers of a database
#[derive(Debug, PartialEq)]
struct SegmentAndSuperSegmentHeaders {
    segment_headers: Vec<SegmentHeader>,
    super_segment_headers: Vec<SuperSegmentHeader>,
}

impl SegmentAndSuperSegmentHeaders {
    fn new(database: &Database) -> Self {
        let state = database.inner.state.read_blocking();

        Self {
            segment_headers: state.segment_headers_cache.segment_headers().to_vec(),
            super_segment_headers: state
                .super_segment_headers_cache
                .super_segment_headers()
                .to_vec(),
        }
    }
}

/// Indices of page groups whose page group headers `writes` write more than once
fn reused_page_groups(writes: &[(u32, u32)]) -> Vec<u32> {
    let mut page_group_indices = page_groups_of_page_group_headers(writes, FREEING_PAGE_GROUP_SIZE);
    page_group_indices.sort_unstable();
    page_group_indices
        .chunk_by(|left, right| left == right)
        .filter(|same| same.len() > 1)
        .map(|same| same[0])
        .collect()
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn database_keeps_accepting_blocks_as_temporary_page_groups_are_freed() {
    // Blocks up to `c120`, their segments and the storage item written again when the base block
    // moves take more pages than temporary page groups of the minimum size hold, so freed page
    // groups are reused
    let (storage_backend, database) = database_freeing_page_groups();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain_with_segments(&database, chain[0], 1..=120, 0));
    assert!(!reused_page_groups(&storage_backend.writes()).is_empty());
    // The archiver resumes from the segment that ends with `c116`, the newest one at most at
    // `c120 - 4`. Blocks of one segment before it are retained, from `c112` on.
    let (oldest_number_before, _best_number) = assert_consistent_retained(&database);
    assert_eq!(oldest_number_before, 112);
    let segment_and_super_segment_headers_before = SegmentAndSuperSegmentHeaders::new(&database);
    assert_eq!(
        segment_and_super_segment_headers_before
            .segment_headers
            .len(),
        30
    );

    // The temporary log starts at a base block that is not newer than the oldest block in memory
    // before reopening, and blocks in front of it are not replayed
    let database = reopen(database, &storage_backend);
    let (oldest_number, _best_number) = assert_consistent_retained(&database);
    assert_eq!(database.best_root(), chain[119]);
    assert!(oldest_number > 0 && oldest_number <= oldest_number_before);
    assert_retained(&database, &chain, oldest_number - 1, false);
    assert_eq!(
        SegmentAndSuperSegmentHeaders::new(&database),
        segment_and_super_segment_headers_before
    );

    persist_block(&database, 120, chain[119], 1).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn shard_max_local_segment_indices_survive_freeing_of_their_page_groups() {
    // The highest local segment index of shard 1 is in the first temporary page group, which is
    // freed and reused while blocks are persisted. Each time, it is written again first, also
    // after reopening.
    let assert_shard_max_local_segment_indices = |database: &Database| {
        assert_eq!(
            database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
            database
                .last_segment_header()
                .map(|segment_header| segment_header.index.as_inner())
        );
        assert_eq!(
            database.shard_max_local_segment_index(ShardIndex::new(1).unwrap()),
            Some(LocalSegmentIndex::from(3))
        );
    };
    let (storage_backend, database) = database_freeing_page_groups();
    persist_chain_with_segments(&database, database.best_root(), 1..=130, 0);
    let reused_page_groups = reused_page_groups(&storage_backend.writes());
    assert!(reused_page_groups.contains(&1) && reused_page_groups.contains(&2));
    let database = reopen(database, &storage_backend);
    assert_shard_max_local_segment_indices(&database);

    // More storage items than temporary page groups hold
    let best_number = u64::from(database.best_header().header().prefix.number);
    persist_chain_with_segments(
        &database,
        database.best_root(),
        best_number + 1..=best_number + 120,
        0,
    );
    let database = reopen(database, &storage_backend);
    assert_shard_max_local_segment_indices(&database);
}

/// Like Snap sync, store segments that end at `c0, c4 .. c{last_archived_block_number}` and super
/// segments that include them in `database`, then insert the block at `number`, which replaces
/// genesis. Returns the page offset where the segment headers after the last full page were
/// written, and the root of the block.
fn snap_sync(
    storage_backend: &MemoryStorageBackend,
    database: &Database,
    last_archived_block_number: u64,
    number: u64,
) -> (u32, BlockRoot) {
    let genesis_root = database.best_root();
    persist_segments(
        database,
        &(0..=last_archived_block_number)
            .step_by(4)
            .collect::<Vec<_>>(),
    );
    let (segment_headers_page_offset, _num_pages) = *storage_backend.writes().last().unwrap();
    block_on(
        database.persist_super_segments(
            &(0..=last_archived_block_number / 4)
                .map(|super_segment_index| {
                    super_segment(
                        super_segment_index,
                        &[(ShardIndex::BEACON_CHAIN, super_segment_index)],
                    )
                })
                .collect::<Vec<_>>(),
        ),
    )
    .unwrap();
    let block_root = persist_block(database, number, BlockRoot::default(), 0).unwrap();
    assert!(database.header(&genesis_root).is_none());

    (segment_headers_page_offset, block_root)
}

/// Sync [`database_freeing_page_groups()`] like Snap sync up to `c60`, persist blocks up to `c180`
/// and check that segment headers, super segment headers and the highest local segment indices of
/// shards survive freeing of the page groups Snap sync wrote them to. With `genesis_written`,
/// genesis is written and the database is reopened with only genesis first.
fn snap_sync_keeps_segment_and_super_segment_headers(genesis_written: bool) {
    let (storage_backend, mut database) = database_freeing_page_groups();
    if genesis_written {
        // `c1` writes genesis, but is not written itself
        let genesis_root = database.best_root();
        persist_block(&database, 1, genesis_root, 0).unwrap();
        database = reopen(database, &storage_backend);
        assert_eq!(database.best_root(), genesis_root);
    }

    let (segment_headers_page_offset, block_root) = snap_sync(&storage_backend, &database, 60, 60);
    let mut chain = vec![block_root];
    chain.extend(persist_chain_with_segments(
        &database,
        chain[0],
        61..=180,
        0,
    ));
    assert!(
        reused_page_groups(&storage_backend.writes())
            .contains(&(segment_headers_page_offset / FREEING_PAGE_GROUP_SIZE))
    );
    let segment_and_super_segment_headers_before = SegmentAndSuperSegmentHeaders::new(&database);

    let database = reopen(database, &storage_backend);
    let (oldest_number, _best_number) = assert_consistent_retained(&database);
    assert_eq!(database.best_root(), chain[119]);
    assert!(oldest_number > 60);
    assert_eq!(
        SegmentAndSuperSegmentHeaders::new(&database),
        segment_and_super_segment_headers_before
    );
    assert_eq!(
        database.shard_max_local_segment_index(ShardIndex::new(1).unwrap()),
        Some(LocalSegmentIndex::from(3))
    );
    persist_block(&database, 180, chain[119], 1).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn snap_sync_on_new_database_keeps_segment_and_super_segment_headers() {
    snap_sync_keeps_segment_and_super_segment_headers(false);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn snap_sync_on_reopened_database_with_only_genesis_keeps_segment_and_super_segment_headers() {
    snap_sync_keeps_segment_and_super_segment_headers(true);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn snap_sync_with_segments_ahead_of_its_block_keeps_segment_and_super_segment_headers() {
    // Snap sync inserts `c24`, the last archived block of a segment it stored, while it stored
    // segments up to the one that ends with `c180`. Blocks up to `c185` only make the archiver
    // create segments the database has already, so no new segment header or super segment header
    // is persisted after `c24`. They are only written again with each base block. The page group
    // Snap sync wrote them to is freed and reused all the same.
    let (storage_backend, database) = database_freeing_page_groups();
    let (segment_headers_page_offset, block_root) = snap_sync(&storage_backend, &database, 180, 24);
    let mut chain = vec![block_root];
    chain.extend(persist_chain_with_segments(
        &database,
        chain[0],
        25..=185,
        0,
    ));
    assert_eq!(
        database
            .last_segment_header()
            .map(|segment_header| segment_header.index.as_inner()),
        Some(LocalSegmentIndex::from(45))
    );
    assert!(
        reused_page_groups(&storage_backend.writes())
            .contains(&(segment_headers_page_offset / FREEING_PAGE_GROUP_SIZE))
    );
    let segment_and_super_segment_headers_before = SegmentAndSuperSegmentHeaders::new(&database);

    let database = reopen(database, &storage_backend);
    let (oldest_number, _best_number) = assert_consistent_retained(&database);
    assert_eq!(database.best_root(), chain[160]);
    assert!(oldest_number > 24);
    assert_eq!(
        SegmentAndSuperSegmentHeaders::new(&database),
        segment_and_super_segment_headers_before
    );
    persist_block(&database, 185, chain[160], 1).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn lost_segment_headers_written_again_with_the_first_base_block_are_read_from_before_it() {
    // Snap sync inserts `c24`, then super segments fill its page group. When `c24` becomes the base
    // block, the storage item written again starts the next page group. Only the temporary page
    // group header in front of it reaches the pages. The only other copy of the segment headers in
    // that storage item is in front of the page group of `c24`, so that temporary page group header
    // must not record `c24` yet.
    let (storage_backend, database) = database_freeing_page_groups();
    let (_segment_headers_page_offset, block_root) = snap_sync(&storage_backend, &database, 60, 24);
    for super_segment_index in 16..=26 {
        block_on(database.persist_super_segments(&[super_segment(
            super_segment_index,
            &[(ShardIndex::new(1).unwrap(), super_segment_index)],
        )]))
        .unwrap();
    }
    let segment_and_super_segment_headers_before = SegmentAndSuperSegmentHeaders::new(&database);
    let num_writes_before = storage_backend.writes().len();
    storage_backend.fail_write(2, Fault::Tear { num_pages: 1 });
    persist_chain(&database, block_root, 25..=33, 0);
    let writes = storage_backend.writes().split_off(num_writes_before);
    // `c24`, the next page group entry, then the temporary page group header with the storage item
    // written again
    assert_eq!(writes[..3], [(28, 1), (29, 1), (30, 2)]);
    // A later temporary page group header records `c24`
    let (last_page_offset, _num_pages) = *writes.last().unwrap();
    assert_eq!(
        recorded_base_page_offset(&storage_backend, last_page_offset),
        28
    );

    let database = reopen(database, &storage_backend);
    assert_eq!(
        SegmentAndSuperSegmentHeaders::new(&database),
        segment_and_super_segment_headers_before
    );
}

/// Confirmed block numbers of the highest local segment indices of shards of `database`
fn shard_max_local_segment_index_confirmed_numbers(
    database: &Database,
) -> Vec<(ShardIndex, Option<u64>)> {
    database
        .inner
        .state
        .read_blocking()
        .shard_max_local_segment_indices
        .max_local_segment_indices()
        .iter()
        .map(|(&shard_index, max_local_segment_index)| {
            (
                shard_index,
                max_local_segment_index
                    .maybe_confirmed_number
                    .map(u64::from),
            )
        })
        .collect()
}

/// [`State::new_base()`] of `database` with the block at `base_number` of `chain` as the oldest
/// block, as if no base block was sent to the worker before
///
/// [`State::new_base()`]: crate::state::State::new_base
fn new_base_at(database: &Database, chain: &[BlockRoot], base_number: u64) -> NewBase {
    let base_root = chain[usize::try_from(base_number).unwrap()];
    let base_page_offset = persisted_write_location(database, &base_root).page_offset;
    let mut state = database.inner.state.write_blocking();
    state
        .block_tree_mut()
        .drop_blocks_below(BlockNumber::from(base_number));
    state.forget_base_block();
    let new_base = state
        .new_base(database.inner.options.block_confirmation_depth)
        .unwrap();
    assert_eq!(new_base.page_offset, base_page_offset);

    new_base
}

#[test]
fn shard_max_local_segment_indices_written_in_front_of_the_base_block_are_written_again() {
    // With block confirmation depth 5, the highest local segment index of shard 1 is written
    // before any block is confirmed, that of shard 2 at confirmed block number 0 and that of shard
    // 3 at confirmed block number 1. Then genesis and `c1` become the base block in turn.
    let database = open_database(&MemoryStorageBackend::new());
    let [shard_index_1, shard_index_2, shard_index_3] =
        [1, 2, 3].map(|shard_index| ShardIndex::new(shard_index).unwrap());
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=4, 0));
    block_on(database.persist_super_segments(&[super_segment(0, &[(shard_index_1, 0)])])).unwrap();
    chain.push(persist_block(&database, 5, chain[4], 0).unwrap());
    block_on(database.persist_super_segments(&[super_segment(1, &[(shard_index_2, 0)])])).unwrap();
    chain.push(persist_block(&database, 6, chain[5], 0).unwrap());
    block_on(database.persist_super_segments(&[super_segment(2, &[(shard_index_3, 0)])])).unwrap();
    persist_block(&database, 7, chain[6], 0).unwrap();
    assert_eq!(
        shard_max_local_segment_index_confirmed_numbers(&database),
        [
            (shard_index_1, None),
            (shard_index_2, Some(0)),
            (shard_index_3, Some(1)),
        ]
    );

    // Shard indices of the entries written again with the block at `base_number` as the base block
    let shard_indices_written_again = |base_number: u64| {
        new_base_at(&database, &chain, base_number)
            .segments
            .shard_max_local_segment_indices
            .iter()
            .map(|entry| entry.shard_index)
            .collect::<Vec<_>>()
    };
    assert_eq!(shard_indices_written_again(0), [shard_index_1]);
    assert_eq!(shard_indices_written_again(1), [shard_index_2]);
    // Entries written again are written at confirmed block number 2
    assert_eq!(
        shard_max_local_segment_index_confirmed_numbers(&database),
        [
            (shard_index_1, Some(2)),
            (shard_index_2, Some(2)),
            (shard_index_3, Some(1)),
        ]
    );
}

#[test]
fn segment_and_super_segment_headers_after_last_page_are_written_again_with_each_base_block() {
    // A page of segment headers and a page of super segment headers leave nothing after the last
    // page. One more of each is written again with each base block, also when it was written after
    // the base block.
    let database = open_database(&MemoryStorageBackend::new());
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=7, 0));
    block_on(database.persist_segment_headers(segment_headers(0..NUM_SEGMENT_HEADERS_PER_PAGE)))
        .unwrap();
    block_on(
        database.persist_super_segments(&super_segments(0..NUM_SUPER_SEGMENT_HEADERS_PER_PAGE)),
    )
    .unwrap();
    // Segment headers and super segment headers written again with the block at `base_number` as
    // the base block
    let segment_and_super_segment_headers_written_again = |base_number: u64| {
        let new_base = new_base_at(&database, &chain, base_number);

        SegmentAndSuperSegmentHeaders {
            segment_headers: new_base.segments.segment_headers,
            super_segment_headers: new_base.segments.super_segment_headers,
        }
    };
    assert_eq!(
        segment_and_super_segment_headers_written_again(0),
        SegmentAndSuperSegmentHeaders {
            segment_headers: Vec::new(),
            super_segment_headers: Vec::new(),
        }
    );
    block_on(database.persist_segment_headers(segment_headers(
        NUM_SEGMENT_HEADERS_PER_PAGE..NUM_SEGMENT_HEADERS_PER_PAGE + 1,
    )))
    .unwrap();
    block_on(database.persist_super_segments(&super_segments(
        NUM_SUPER_SEGMENT_HEADERS_PER_PAGE..NUM_SUPER_SEGMENT_HEADERS_PER_PAGE + 1,
    )))
    .unwrap();
    let expected = SegmentAndSuperSegmentHeaders {
        segment_headers: segment_headers(
            NUM_SEGMENT_HEADERS_PER_PAGE..NUM_SEGMENT_HEADERS_PER_PAGE + 1,
        ),
        super_segment_headers: super_segment_headers(
            NUM_SUPER_SEGMENT_HEADERS_PER_PAGE..NUM_SUPER_SEGMENT_HEADERS_PER_PAGE + 1,
        ),
    };
    assert_eq!(segment_and_super_segment_headers_written_again(1), expected);
    assert_eq!(segment_and_super_segment_headers_written_again(2), expected);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn replayed_shard_max_local_segment_index_takes_confirmed_block_number_at_best_replayed_block() {
    // With block confirmation depth 5 and soft confirmation depth 3, the highest local segment
    // index of shard 1 is written at best block `c9`, after `c6` was written. Replay takes the
    // confirmed block number at best block `c6`, the best block replayed so far.
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let shard_index = ShardIndex::new(1).unwrap();
    persist_chain(&database, database.best_root(), 1..=9, 0);
    block_on(database.persist_super_segments(&[super_segment(0, &[(shard_index, 3)])])).unwrap();
    assert_eq!(
        shard_max_local_segment_index_confirmed_numbers(&database),
        [(shard_index, Some(4))]
    );

    let database = reopen(database, &storage_backend);
    assert_eq!(
        shard_max_local_segment_index_confirmed_numbers(&database),
        [(shard_index, Some(1))]
    );
}

/// Database reopened by [`crash_and_reopen_while_freeing()`]
struct ReopenedWhileFreeing {
    storage_backend: MemoryStorageBackend,
    database: Database,
    /// Page offset and number of pages of each write up to `c130`
    writes_before: Vec<(u32, u32)>,
    /// Page offset and number of pages of each write after `c130`
    writes: Vec<(u32, u32)>,
}

/// Persist blocks up to `c130` into [`database_freeing_page_groups()`]. Then persist blocks up to
/// `c146`, with `fault` of the write at the given index (counted from the first write after `c130`)
/// and only `num_writes` of those writes reaching the pages, as if the process was killed. Reopen
/// and check that the database is consistent.
///
/// Page groups freed before `c130` are reused before and after it. Page groups freed after `c130`
/// are not reused before the end, since there are more free page groups in front of them than the
/// blocks after `c130` take.
fn crash_and_reopen_while_freeing(
    fault: Option<(usize, Fault)>,
    num_writes: Option<usize>,
) -> ReopenedWhileFreeing {
    let (storage_backend, database) = database_freeing_page_groups();
    let chain = persist_chain_with_segments(&database, database.best_root(), 1..=130, 0);
    assert!(!reused_page_groups(&storage_backend.writes()).is_empty());
    let num_writes_before = storage_backend.writes().len();
    if let Some((write_index, fault)) = fault {
        storage_backend.fail_write(write_index, fault);
    }
    storage_backend.limit_writes(num_writes);
    persist_chain_with_segments(&database, chain[129], 131..=146, 0);
    let mut writes_before = storage_backend.writes();
    let writes = writes_before.split_off(num_writes_before);
    storage_backend.limit_writes(None);

    let database = reopen(database, &storage_backend);
    let (oldest_number, best_number) = assert_consistent_retained(&database);
    // Consensus looks up blocks down to block offset 3 with the options of `retention_database()`
    assert!(oldest_number + 3 <= best_number);

    ReopenedWhileFreeing {
        storage_backend,
        database,
        writes_before,
        writes,
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Reopening many times is safe code, too slow under Miri"
)]
fn crash_at_any_write_while_freeing_leaves_consistent_database() {
    let ReopenedWhileFreeing {
        storage_backend,
        database,
        writes_before,
        writes,
    } = crash_and_reopen_while_freeing(None, None);
    let read_without_crash = ReadStorageItems::new(&database);
    // Page groups are not reused during the sequence: the temporary log at `c130` starts in the
    // page group of its base block, and from there on no page group header is written twice
    let (last_page_offset_before, _num_pages) = *writes_before.last().unwrap();
    let base_page_group_index_before =
        recorded_base_page_offset(&storage_backend, last_page_offset_before)
            / FREEING_PAGE_GROUP_SIZE;
    let num_writes_in_front = writes_before
        .iter()
        .rposition(|&(page_offset, _num_pages)| {
            page_offset == base_page_group_index_before * FREEING_PAGE_GROUP_SIZE.get()
        })
        .unwrap();
    let log_writes = [&writes_before[num_writes_in_front..], &writes].concat();
    assert_eq!(reused_page_groups(&log_writes), []);
    // Storage items read when only the writes in front of the write at each index reached the
    // pages, as if the process was killed right after them
    let read_after_writes = (0..=writes.len())
        .map(|num_writes| {
            ReadStorageItems::new(&crash_and_reopen_while_freeing(None, Some(num_writes)).database)
        })
        .collect::<Vec<_>>();
    // The temporary log starts at the base block recorded in the temporary page group header of the
    // page group of the last write, which is the oldest block read. The temporary page group header
    // of its page group is written during the sequence, but not first, so lost writes have both
    // outcomes below.
    let (last_page_offset, _num_pages) = *writes.last().unwrap();
    let base_page_offset = recorded_base_page_offset(&storage_backend, last_page_offset);
    assert_eq!(
        persisted_write_location(&database, &read_without_crash.oldest_block_root()).page_offset,
        base_page_offset
    );
    let base_page_group_index = base_page_offset / FREEING_PAGE_GROUP_SIZE;
    let base_page_group_header_write_index = writes
        .iter()
        .position(|&(page_offset, _num_pages)| {
            page_offset == base_page_group_index * FREEING_PAGE_GROUP_SIZE.get()
        })
        .unwrap();
    assert_ne!(base_page_group_header_write_index, 0);
    drop(database);

    let mut num_torn_page_group_header_writes = 0;
    for (write_index, &(page_offset, num_pages)) in writes.iter().enumerate() {
        // A lost write ends the log, unless it is in front of the temporary page group header of
        // the base block's page group, where the log starts
        let ReopenedWhileFreeing {
            storage_backend,
            database,
            writes_before: _,
            writes: _,
        } = crash_and_reopen_while_freeing(Some((write_index, Fault::Tear { num_pages: 0 })), None);
        let expected_read = if write_index < base_page_group_header_write_index {
            &read_without_crash
        } else {
            &read_after_writes[write_index]
        };
        assert_eq!(
            ReadStorageItems::new(&database),
            *expected_read,
            "Lost write {write_index}"
        );
        // Blocks persisted after reopening are read after reopening again
        let best_number = u64::from(database.best_header().header().prefix.number);
        let chain = persist_chain_with_segments(
            &database,
            database.best_root(),
            best_number + 1..=best_number + 4,
            1,
        );
        let database = reopen(database, &storage_backend);
        assert_eq!(database.best_root(), chain[2], "Lost write {write_index}");
        assert_consistent_retained(&database);

        // Only the first page of the write reaches the pages and later writes are lost, so the log
        // ends in front of the storage item of the write. A torn temporary page group header may
        // record a later base block, the temporary log then starts there.
        if num_pages > 1 {
            let read = ReadStorageItems::new(
                &crash_and_reopen_while_freeing(
                    Some((write_index, Fault::Tear { num_pages: 1 })),
                    Some(write_index + 1),
                )
                .database,
            );
            let expected_read = if page_offset.is_multiple_of(FREEING_PAGE_GROUP_SIZE.get()) {
                num_torn_page_group_header_writes += 1;
                read_after_writes[write_index]
                    .blocks_from(read_after_writes[write_index + 1].oldest_block_root())
            } else {
                read_after_writes[write_index].clone()
            };
            assert_eq!(read, expected_read, "Torn write {write_index}");
        }
    }
    // The sequence has a torn temporary page group header written with a storage item
    assert_ne!(num_torn_page_group_header_writes, 0);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn temporary_page_group_header_left_from_a_tail_cut_off_after_a_crash_does_not_lose_data() {
    // The write of the third last next page group entry of the temporary log is lost, while the
    // writes after it reach the pages, so the tail of the log after it is cut off. After
    // reopening, blocks of a fork are persisted at the end of the log, which take fewer page
    // groups than the tail did. So a temporary page group header of the tail is left with a higher
    // sequence number than any temporary page group header of the log. Temporary page group
    // headers written after reopening have higher global header indices, so they are tried first.
    let writes = crash_and_reopen_while_freeing(None, None).writes;
    // Writes to the last page of a page group are next page group entries of the temporary log,
    // since the permanent log stays in the first page group and every storage item takes a single
    // page
    let (write_index, _write) = writes
        .iter()
        .enumerate()
        .filter(|&(_write_index, &(page_offset, _num_pages))| {
            page_offset % FREEING_PAGE_GROUP_SIZE == FREEING_PAGE_GROUP_SIZE.get() - 1
        })
        .nth_back(2)
        .unwrap();
    let ReopenedWhileFreeing {
        storage_backend,
        database,
        writes_before: _,
        writes,
    } = crash_and_reopen_while_freeing(Some((write_index, Fault::Tear { num_pages: 0 })), None);
    let tail_page_groups =
        page_groups_of_page_group_headers(&writes[write_index..], FREEING_PAGE_GROUP_SIZE);
    let best_number = u64::from(database.best_header().header().prefix.number);
    let num_writes_before = storage_backend.writes().len();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain_with_segments(
        &database,
        chain[0],
        best_number + 1..=best_number + 4,
        1,
    ));
    let rewritten_page_groups = page_groups_of_page_group_headers(
        &storage_backend.writes()[num_writes_before..],
        FREEING_PAGE_GROUP_SIZE,
    );
    let newest_page_group_index =
        |key: fn(&StorageItemContainer<StorageItemPageGroupHeader>) -> u64| {
            let (_key, newest_page_group_index) = (0..storage_backend.num_pages()
                / FREEING_PAGE_GROUP_SIZE)
                .filter_map(|page_group_index| {
                    let page_group_header =
                        temporary_page_group_header(&storage_backend, page_group_index)?;

                    Some((key(&page_group_header), page_group_index))
                })
                .max()
                .unwrap();

            newest_page_group_index
        };
    let highest_sequence_number_page_group_index =
        newest_page_group_index(|container| container.sequence_number);
    assert!(
        tail_page_groups.contains(&highest_sequence_number_page_group_index)
            && !rewritten_page_groups.contains(&highest_sequence_number_page_group_index)
    );
    assert!(
        rewritten_page_groups.contains(&newest_page_group_index(|container| {
            container.storage_item.global_header_index
        }))
    );

    let database = reopen(database, &storage_backend);
    let (oldest_number, _best_number) = assert_consistent_retained(&database);
    assert_eq!(database.best_root(), chain[3]);
    // Nothing above the retention horizon at the best block before reopening is lost
    assert!(oldest_number <= best_number + 4 - RETENTION_DEPTH);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn reopen_prunes_forks_at_fork_pruning_block_offset() {
    // genesis - c1 .. c4 -+- c5 .. c8 -+- c9 .. c12 (`c10 .. c12` are not persisted)
    //                     |            \- b9 - b10 (above the fork pruning block offset from `c12`)
    //                     +- a5 (written before `c5`, pruned at `c9` and on reopen) - a6 (rejected)
    //                     \- d5 (block offset `block_confirmation_depth - 1` after reopening,
    //                         rejected)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=6, 0));
    let a5 = persist_block(&database, 5, chain[4], 1).unwrap();
    chain.extend(persist_chain(&database, chain[6], 7..=12, 0));
    assert!(database.header(&a5).is_none());

    let database = reopen(database, &storage_backend);
    let persisted_best_number = highest_persisted_number(&database, 12);
    assert_consistent(&database, persisted_best_number);
    chain.truncate(usize::try_from(persisted_best_number + 1).unwrap());
    assert!(database.header(&a5).is_none());
    assert_matches!(
        persist_block(&database, 6, a5, 1),
        Err(PersistBlockError::OutsideAcceptableRange)
    );
    assert_matches!(
        persist_block(
            &database,
            persisted_best_number + 1 - block_confirmation_depth,
            chain[4],
            2
        ),
        Err(PersistBlockError::OutsideAcceptableRange)
    );

    let mut fork_chain = chain[..=8].to_vec();
    fork_chain.extend(persist_chain(
        &database,
        chain[8],
        9..=persisted_best_number + 1,
        3,
    ));
    assert_best_chain(&database, &fork_chain);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn blocks_confirmed_before_reopening_are_not_reverted() {
    // genesis - c1 .. c5 -+- c6 .. c7 -+- c8 -+- c9 .. c12 (`c10 .. c12` are not persisted)
    //                     |            |      \- b9
    //                     |            \- e8 (rejected)
    //                     \- a6 (written before `c6`, pruned at `c10` and on reopen) - a7
    // (rejected)
    //
    // `c9` was written with the best block `c12`, when fork blocks were only accepted above `c8`.
    // After reopening, `c9` is the best block, and fork blocks at `c8` and below are still
    // rejected, although they are above the fork pruning block offset from `c9`.
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=7, 0));
    let a6 = persist_block(&database, 6, chain[5], 1).unwrap();
    chain.extend(persist_chain(&database, chain[7], 8..=12, 0));
    assert!(database.header(&a6).is_none());

    let database = reopen(database, &storage_backend);
    let persisted_best_number = highest_persisted_number(&database, 12);
    assert_eq!(persisted_best_number, 9);
    assert_consistent(&database, persisted_best_number);
    chain.truncate(usize::try_from(persisted_best_number + 1).unwrap());
    // `a6` would be kept without the best block number recorded by `c9`
    assert!(persisted_best_number - 6 < block_confirmation_depth - 1);
    assert!(database.header(&a6).is_none());
    assert_matches!(
        persist_block(&database, 7, a6, 1),
        Err(PersistBlockError::OutsideAcceptableRange)
    );
    assert_matches!(
        persist_block(&database, 8, chain[7], 2),
        Err(PersistBlockError::OutsideAcceptableRange)
    );

    let b9 = persist_block(&database, 9, chain[8], 3).unwrap();
    assert!(database.header(&b9).is_some());
    assert_best_chain(&database, &chain);

    // The next reopen keeps them rejected
    let database = reopen(database, &storage_backend);
    assert_best_chain(&database, &chain);
    assert_matches!(
        persist_block(&database, 8, chain[7], 4),
        Err(PersistBlockError::OutsideAcceptableRange)
    );
}

#[test]
fn block_confirmation_depth_must_be_at_least_two() {
    let storage_backend = MemoryStorageBackend::new();
    // Valid for the smallest valid block confirmation depth
    let options_with_depth = |block_confirmation_depth| DatabaseOptions {
        block_confirmation_depth: BlockNumber::from(block_confirmation_depth),
        soft_confirmation_depth: BlockNumber::ZERO,
        ..database_options(&storage_backend)
    };

    for block_confirmation_depth in [0, 1] {
        assert_matches!(
            open_database_with_options(options_with_depth(block_confirmation_depth)),
            Err(ClientDatabaseError::InvalidBlockConfirmationDepth),
            "{block_confirmation_depth}"
        );
    }
    open_database_with_options(options_with_depth(2)).unwrap();
}

#[test]
fn soft_confirmation_depth_must_be_smaller_than_block_confirmation_depth() {
    let storage_backend = MemoryStorageBackend::new();
    let options = database_options(&storage_backend);
    let block_confirmation_depth = options.block_confirmation_depth;

    assert_matches!(
        open_database_with_options(DatabaseOptions {
            soft_confirmation_depth: block_confirmation_depth,
            ..options.clone()
        }),
        Err(ClientDatabaseError::InvalidSoftConfirmationDepth)
    );
    open_database_with_options(DatabaseOptions {
        soft_confirmation_depth: block_confirmation_depth - BlockNumber::ONE,
        ..options
    })
    .unwrap();
}

#[test]
fn default_max_fork_tip_distance_is_accepted_with_small_block_confirmation_depths() {
    // For all of these the default is larger than `block_confirmation_depth - 2`, from where
    // values have no extra effect
    for block_confirmation_depth in 2..=6 {
        open_database_with_options(DatabaseOptions {
            block_confirmation_depth: BlockNumber::from(block_confirmation_depth),
            shard_confirmation_depth: BlockNumber::ONE,
            retarget_interval: BlockNumber::ONE,
            entropy_injection_interval: BlockNumber::ONE,
            entropy_injection_lookback_depth: NonZeroU8::MIN,
            shard_rotation_interval: BlockNumber::ONE,
            shard_rotation_delay: BlockNumber::ONE,
            retained_segments: NonZeroU64::MIN,
            max_block_size: MAX_BLOCK_SIZE,
            upper_bound_history_size: UPPER_BOUND_HISTORY_SIZE,
            upper_bound_global_history_size: UPPER_BOUND_GLOBAL_HISTORY_SIZE,
            orphaned_blocks_budget: ORPHANED_BLOCKS_BUDGET,
            segment_size: SEGMENT_SIZE,
            soft_confirmation_depth: BlockNumber::ONE,
            genesis_block_builder,
            storage_backend: MemoryStorageBackend::new(),
            ..
        })
        .unwrap();
    }
}

/// Block roots by block offset and fork offset, and fork tip roots
fn block_and_fork_tip_roots(database: &Database) -> (Vec<Vec<BlockRoot>>, Vec<BlockRoot>) {
    let state = database.inner.state.read_blocking();
    let block_roots = state
        .block_tree
        .blocks()
        .iter()
        .map(|block_forks| {
            block_forks
                .iter()
                .map(|block| *block.header().root())
                .collect()
        })
        .collect();
    let fork_tip_roots = state
        .block_tree
        .fork_tips()
        .iter()
        .map(|fork_tip| fork_tip.root)
        .collect();

    (block_roots, fork_tip_roots)
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn max_fork_tip_distance_from_block_confirmation_depth_minus_two_up_has_the_same_effect() {
    // genesis - c1 .. c12 (best block), with the test `block_confirmation_depth` of 5 each best
    // block `c(number)` from `c4` on is followed by two fork blocks:
    //
    // c(number - 4) -+- c(number - 3) .. c(number - 1) -+- c(number) (best block)
    //                |                                  \- b(number)
    //                \- a(number - 3) (block offset `block_confirmation_depth - 2`, the deepest
    //                   accepted one)
    let block_confirmation_depth =
        database_options(&MemoryStorageBackend::new()).block_confirmation_depth;
    let deepest_fork_block_offset = u64::from(block_confirmation_depth) - 2;
    let roots_after_each_best_block = |max_fork_tip_distance| {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database_with_options(DatabaseOptions {
            max_fork_tip_distance,
            ..database_options(&storage_backend)
        })
        .unwrap();
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(
            &database,
            chain[0],
            1..=deepest_fork_block_offset,
            0,
        ));

        (deepest_fork_block_offset + 1..=12)
            .map(|number| {
                let parent_root = *chain.last().unwrap();
                chain.push(persist_block(&database, number, parent_root, 0).unwrap());
                persist_block(&database, number, parent_root, 1).unwrap();
                let fork_number = number - deepest_fork_block_offset;
                let fork_parent_root = chain[usize::try_from(fork_number - 1).unwrap()];
                persist_block(&database, fork_number, fork_parent_root, 2).unwrap();

                block_and_fork_tip_roots(&database)
            })
            .collect::<Vec<_>>()
    };

    assert_eq!(
        roots_after_each_best_block(BlockNumber::from(deepest_fork_block_offset)),
        roots_after_each_best_block(BlockNumber::MAX)
    );
}

/// Whether `block_root` is one of the fork tips
fn is_fork_tip(database: &Database, block_root: &BlockRoot) -> bool {
    let state = database.inner.state.read_blocking();
    state
        .block_tree
        .fork_tips()
        .iter()
        .any(|fork_tip| fork_tip.root == *block_root)
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn fork_beyond_max_fork_tip_distance_is_pruned_before_it_is_written() {
    // genesis - c1 .. c3 -+- c4 .. c7 (`a5` is at distance 2) .. c9 (best block)
    //                     \- a4 - a5 (pruned with `a4` at `c7`, before `a4` is persisted)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database_with_options(DatabaseOptions {
        max_fork_tip_distance: BlockNumber::ONE,
        ..database_options(&storage_backend)
    })
    .unwrap();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=5, 0));
    let a4 = persist_block(&database, 4, chain[3], 1).unwrap();
    let a5 = persist_block(&database, 5, a4, 1).unwrap();

    chain.push(persist_block(&database, 6, chain[5], 0).unwrap());
    assert!(is_fork_tip(&database, &a5));

    chain.push(persist_block(&database, 7, chain[6], 0).unwrap());
    for block_root in [a4, a5] {
        assert!(database.header(&block_root).is_none());
    }
    assert_matches!(
        persist_block(&database, 6, a5, 1),
        Err(PersistBlockError::MissingParent)
    );

    chain.extend(persist_chain(&database, chain[7], 8..=9, 0));
    let database = reopen(database, &storage_backend);
    assert_consistent(&database, highest_persisted_number(&database, 9));
    for block_root in [a4, a5] {
        assert!(database.header(&block_root).is_none());
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn fork_in_use_is_kept_beyond_max_fork_tip_distance() {
    // genesis - c1 .. c3 -+- c4 .. c8 (best block)
    //                     +- a4 (in use until `c6`, pruned at `c7`)
    //                     \- b4 (in use, pruned at `c8` at block offset
    //                         `block_confirmation_depth - 1` nevertheless)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database_with_options(DatabaseOptions {
        max_fork_tip_distance: BlockNumber::ONE,
        ..database_options(&storage_backend)
    })
    .unwrap();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=4, 0));
    let [a4, b4] = [1, 2].map(|salt| persist_block(&database, 4, chain[3], salt).unwrap());
    let [a4_header, b4_header] = [a4, b4].map(|block_root| database.header(&block_root).unwrap());

    chain.extend(persist_chain(&database, chain[4], 5..=6, 0));
    for block_root in [a4, b4] {
        assert!(database.header(&block_root).is_some());
        assert!(is_fork_tip(&database, &block_root));
    }

    drop(a4_header);
    chain.push(persist_block(&database, 7, chain[6], 0).unwrap());
    assert!(database.header(&a4).is_none());
    assert!(database.header(&b4).is_some());

    chain.push(persist_block(&database, 8, chain[7], 0).unwrap());
    assert!(database.header(&b4).is_none());
    assert_eq!(*b4_header.root(), b4);
    assert_best_chain(&database, &chain);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn persisted_fork_beyond_max_fork_tip_distance_is_kept_until_fork_pruning_block_offset() {
    // genesis - c1 - c2 -+- c3 .. c7 (best block)
    //                    \- a3 (written at `c4`, no longer a fork tip at `c5`, pruned at `c7`)
    //
    // The write of `a3` either finishes right away or is still in flight when the fork tip is
    // pruned
    for writes_in_flight in [false, true] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database_with_options(DatabaseOptions {
            write_buffer_size: 16,
            soft_confirmation_depth: BlockNumber::ONE,
            max_fork_tip_distance: BlockNumber::ONE,
            ..database_options(&storage_backend)
        })
        .unwrap();
        if writes_in_flight {
            storage_backend.hold_writes();
        }
        let mut chain = vec![database.best_root()];
        chain.extend(persist_chain(&database, chain[0], 1..=3, 0));
        let a3 = persist_block(&database, 3, chain[2], 1).unwrap();

        chain.extend(persist_chain(&database, chain[3], 4..=5, 0));
        assert!(!is_fork_tip(&database, &a3), "{writes_in_flight}");
        let block = block_on(database.block(&a3)).unwrap();
        assert_eq!(*block.header.root(), a3, "{writes_in_flight}");

        chain.push(persist_block(&database, 6, chain[5], 0).unwrap());
        assert!(database.header(&a3).is_some(), "{writes_in_flight}");

        chain.push(persist_block(&database, 7, chain[6], 0).unwrap());
        assert!(database.header(&a3).is_none(), "{writes_in_flight}");
        assert_best_chain(&database, &chain);

        storage_backend.release_writes();
        run_workers();
        assert!(database.header(&a3).is_none(), "{writes_in_flight}");
        assert_best_chain(&database, &chain);
        assert!(take_worker_error().is_none(), "{writes_in_flight}");
    }
}

#[test]
fn format_without_force_only_formats_unformatted_storage() {
    let storage_backend = MemoryStorageBackend::new();
    let options = ClientDatabaseFormatOptions {
        page_group_size: PAGE_GROUP_SIZE,
        force: false,
    };

    assert_matches!(
        block_on(Database::format(&storage_backend, options)),
        Err(ClientDatabaseFormatError::AlreadyFormatted)
    );

    // Erase the page group header, as if the storage was never formatted
    block_on(storage_backend.write(OwnedPages::zeroed(OwnedPages::ALIGN).into_shared(), 0))
        .unwrap()
        .0
        .unwrap();
    block_on(Database::format(&storage_backend, options)).unwrap();
    open_database(&storage_backend);

    assert_matches!(
        block_on(Database::format(&storage_backend, options)),
        Err(ClientDatabaseFormatError::AlreadyFormatted)
    );
}

#[test]
fn format_rejects_invalid_page_group_size() {
    let storage_backend = MemoryStorageBackend::new();
    let num_pages = storage_backend.num_pages();

    assert_matches!(
        block_on(Database::format(
            &storage_backend,
            ClientDatabaseFormatOptions {
                page_group_size: NonZeroU32::new(2).unwrap(),
                force: true,
            },
        )),
        Err(ClientDatabaseFormatError::InvalidPageGroupSize {
            error: PageGroupSizeError::TooSmall { page_group_size: 2 }
        })
    );

    let page_group_size = num_pages + 1;
    let result = block_on(Database::format(
        &storage_backend,
        ClientDatabaseFormatOptions {
            page_group_size: NonZeroU32::new(page_group_size).unwrap(),
            force: true,
        },
    ));
    let Err(ClientDatabaseFormatError::InvalidPageGroupSize {
        error:
            PageGroupSizeError::TooLarge {
                page_group_size: error_page_group_size,
                num_pages: error_num_pages,
            },
    }) = result
    else {
        panic!("Unexpected result: {result:?}");
    };
    assert_eq!(
        (error_page_group_size, error_num_pages),
        (page_group_size, num_pages)
    );

    // Storage backend is large enough, but the page group doesn't fit into a buffer for reading it
    let result = block_on(ClientDatabase::<OwnedBeaconChainBlock, _>::format(
        &MemoryStorageBackend::new_unformatted(u32::MAX),
        ClientDatabaseFormatOptions {
            page_group_size: NonZeroU32::MAX,
            force: true,
        },
    ));
    assert_matches!(
        result,
        Err(ClientDatabaseFormatError::InvalidPageGroupSize {
            error: PageGroupSizeError::ExceedsBufferCapacity {
                page_group_size: u32::MAX
            }
        })
    );

    // The previously formatted database is left intact
    open_database(&storage_backend);
}

/// Chain parameters read from permanent storage items of the database on `storage_backend` with
/// their page offsets
fn read_chain_parameters(
    storage_backend: &MemoryStorageBackend,
) -> Vec<(u32, StorageItemPermanentChainParameters)> {
    let mut all_chain_parameters = Vec::new();
    block_on(StorageBackendAdapter::open(
        database_parameters(storage_backend),
        0,
        |storage_item| {
            if let ReplayedStorageItem::Start = storage_item {
                all_chain_parameters.clear();
            } else if let ReplayedStorageItem::Permanent(arg) = storage_item
                && let StorageItemPermanent::ChainParameters(chain_parameters) = arg.storage_item
            {
                all_chain_parameters.push((arg.page_offset, chain_parameters));
            }
            Ok(())
        },
        storage_backend.clone(),
    ))
    .unwrap();

    all_chain_parameters
}

#[test]
fn chain_parameters_are_written_when_the_database_is_opened_for_the_first_time() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    // Not committed before a temporary storage item is written after them
    assert_eq!(read_chain_parameters(&storage_backend), []);

    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    let database = reopen(database, &storage_backend);
    // Follows the page group header of the first page group
    assert_eq!(
        read_chain_parameters(&storage_backend),
        [(1, *CHAIN_PARAMETERS)]
    );

    reopen(database, &storage_backend);
    assert_eq!(
        read_chain_parameters(&storage_backend),
        [(1, *CHAIN_PARAMETERS)]
    );
}

#[test]
fn open_rejects_another_genesis_root_or_block_confirmation_depth() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    // Commits the chain parameters
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    drop(database);

    // Genesis block of another chain
    let result = open_database_with_options(DatabaseOptions {
        genesis_block_builder: || GenesisBlockBuilderResult {
            block: beacon_chain_block(0, BlockRoot::default(), 1),
            system_contract_states: [].into_iter().collect(),
        },
        ..database_options(&storage_backend)
    });
    let other_genesis_root = *beacon_chain_block(0, BlockRoot::default(), 1).header.root();
    assert_matches!(
        result.err(),
        Some(ClientDatabaseError::GenesisRootMismatch { expected, stored })
            if expected == other_genesis_root && stored == CHAIN_PARAMETERS.genesis_root
    );

    let result = open_database_with_options(DatabaseOptions {
        block_confirmation_depth: BlockNumber::from(6),
        ..database_options(&storage_backend)
    });
    assert_matches!(
        result.err(),
        Some(ClientDatabaseError::BlockConfirmationDepthMismatch { expected, stored })
            if expected == BlockNumber::from(6) && stored == BlockNumber::from(5)
    );

    // Rejected openings leave the database intact
    open_database(&storage_backend);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn database_whose_chain_parameters_were_lost_is_empty() {
    // The write of the chain parameters is lost, while blocks written after them reach the pages,
    // as if the process was killed while the writes were in flight
    let storage_backend = MemoryStorageBackend::new();
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();
    let lost_chain = persist_chain(&database, genesis_root, 1..=5, 0);
    assert_eq!(highest_persisted_number(&database, 5), 2);

    // A database without chain parameters is empty
    let database = reopen(database, &storage_backend);
    assert_eq!(database.best_root(), genesis_root);
    assert!(database.header(&lost_chain[0]).is_none());

    // The chain parameters are written again in place of the lost ones, and blocks written after
    // them continue the log, while the ones written after the lost chain parameters don't
    let chain = persist_chain(&database, genesis_root, 1..=5, 1);
    let database = reopen(database, &storage_backend);
    assert_eq!(database.best_root(), chain[1]);
    assert!(database.header(&lost_chain[0]).is_none());
    assert_eq!(
        read_chain_parameters(&storage_backend),
        [(1, *CHAIN_PARAMETERS)]
    );
}

#[test]
fn opening_does_not_write_the_header_of_the_first_page_group() {
    // Only formatting writes the header that identifies the database. The chain parameters go right
    // after it, also when they are written again because they were not committed.
    let storage_backend = MemoryStorageBackend::new();
    let read_first_page = || {
        let (result, page) = block_on(storage_backend.read(OwnedPages::EMPTY, 1, 0)).unwrap();
        result.unwrap();
        page.as_slice().to_vec()
    };
    let first_page = read_first_page();

    drop(open_database(&storage_backend));
    assert_eq!(read_chain_parameters(&storage_backend), []);
    let database = open_database(&storage_backend);
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    drop(database);
    assert_eq!(
        read_chain_parameters(&storage_backend),
        [(1, *CHAIN_PARAMETERS)]
    );
    assert_eq!(read_first_page(), first_page);
}

#[test]
fn chain_parameters_left_from_an_opening_without_temporary_storage_items_are_not_committed() {
    // Nothing is written after chain parameters `A`, so they are not committed, the database is
    // empty and can be opened with another block confirmation depth, which writes chain parameters
    // `B` in place of `A`. The write of `B` is lost, while the segment header written after it
    // reaches the pages. The permanent log has `A` where the segment header expects `B`, so the
    // database is still empty and opens with the new block confirmation depth.
    let storage_backend = MemoryStorageBackend::new();
    let new_database_options = || DatabaseOptions {
        block_confirmation_depth: BlockNumber::from(6),
        ..database_options(&storage_backend)
    };
    drop(open_database(&storage_backend));
    assert_eq!(read_chain_parameters(&storage_backend), []);

    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    let database = open_database_with_options(new_database_options()).unwrap();
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    drop(database);
    assert_eq!(read_chain_parameters(&storage_backend), []);

    let database = open_database_with_options(new_database_options()).unwrap();
    assert_eq!(database.last_segment_header(), None);
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    drop(database);
    assert_eq!(
        read_chain_parameters(&storage_backend),
        [(
            1,
            StorageItemPermanentChainParameters {
                block_confirmation_depth: BlockNumber::from(6),
                ..*CHAIN_PARAMETERS
            }
        )]
    );
}

#[test]
fn block_with_too_large_system_contract_states_is_not_written() {
    // genesis - c1 (system contract states over `u32::MAX` bytes) - c2 .. c4 (`c1` is written
    // when `c4` is imported)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let c1 = beacon_chain_block(1, database.best_root(), 0);
    let c1_root = *c1.header.root();
    let block_details = BlockDetails {
        mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
        // All states share the same contents to keep memory usage low
        system_contract_states: iter::repeat_n(
            ContractSlotState {
                owner: Address::NULL,
                contract: Address::SYSTEM_STATE,
                contents: SharedAlignedBuffer::from_bytes(&vec![0; 1024 * 1024]),
            },
            4096,
        )
        .collect(),
    };
    block_on(database.persist_block(c1, block_details)).unwrap();
    let chain = persist_chain(&database, c1_root, 2..=3, 0);
    assert_eq!(highest_persisted_number(&database, 4), 1);

    assert_matches!(
        persist_block(&database, 4, chain[1], 0),
        Err(PersistBlockError::Unavailable)
    );
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::QuotaExceeded);
    assert_matches!(
        *error.into_inner().unwrap().downcast().unwrap(),
        StorageItemError::StorageItemTooLarge
    );
}

/// Options for a database on `storage_backend` that buffers `write_buffer_size` writes
fn buffered_database_options(
    storage_backend: &MemoryStorageBackend,
    write_buffer_size: usize,
) -> DatabaseOptions {
    DatabaseOptions {
        write_buffer_size,
        ..database_options(storage_backend)
    }
}

/// Check that `block` is the block built by [`beacon_chain_block()`] at `number` of `chain`, which
/// starts with genesis and was built with zero salt
fn assert_chain_block(block: &OwnedBeaconChainBlock, chain: &[BlockRoot], number: u64) {
    let parent_root = number
        .checked_sub(1)
        .map_or_else(BlockRoot::default, |parent_number| {
            chain[usize::try_from(parent_number).unwrap()]
        });
    let expected = beacon_chain_block(number, parent_root, 0);
    assert_eq!(
        block.header.buffer().as_slice(),
        expected.header.buffer().as_slice(),
        "{number}"
    );
    assert_eq!(
        block.body.buffer().as_slice(),
        expected.body.buffer().as_slice(),
        "{number}"
    );
}

/// Check that all blocks of `chain`, which starts with genesis and was built with zero salt, can be
/// read
fn assert_chain_blocks(database: &Database, chain: &[BlockRoot]) {
    for (number, block_root) in (0..).zip(chain) {
        let block = block_on(database.block(block_root)).unwrap();
        assert_chain_block(&block, chain, number);
    }
}

#[test]
fn blocks_are_read_from_memory_after_their_writes_failed() {
    // genesis - c1 .. c9, writes of blocks up to `c5` fail, so the worker exits and nothing is
    // written afterwards
    let storage_backend = MemoryStorageBackend::new();
    let database =
        open_database_with_options(buffered_database_options(&storage_backend, 6)).unwrap();
    storage_backend.hold_writes();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=8, 0));
    storage_backend.fail_held_writes();

    assert_matches!(
        persist_block(&database, 9, chain[8], 0),
        Err(PersistBlockError::Unavailable)
    );
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::Other);
    assert_chain_blocks(&database, &chain);
}

#[test]
fn blocks_are_read_from_memory_until_their_writes_finish() {
    // genesis - c1 .. c5, blocks up to `c2` are written while writes are held back. Once the writes
    // finish, blocks are persisted and read from the storage backend, and genesis block at block
    // offset `block_confirmation_depth` is confirmed right away.
    let storage_backend = MemoryStorageBackend::new();
    let database =
        open_database_with_options(buffered_database_options(&storage_backend, 16)).unwrap();
    storage_backend.hold_writes();
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=5, 0));
    {
        let state = database.inner.state.read_blocking();
        // Blocks from block offset `soft_confirmation_depth = 3` were sent to the worker
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        let sent_to_worker = state
            .block_tree
            .blocks()
            .iter()
            .map(|block_forks| match *block_forks {
                [ClientDatabaseBlock::InMemory { .. }] => false,
                [ClientDatabaseBlock::Writing { .. }] => true,
                block_forks => panic!("Unexpected blocks: {block_forks:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(sent_to_worker, [false, false, false, true, true, true]);
    }
    assert_chain_blocks(&database, &chain);

    storage_backend.release_writes();
    run_workers();
    assert_consistent(&database, 5);
    for block_root in &chain[1..=2] {
        persisted_write_location(&database, block_root);
    }
    assert_chain_blocks(&database, &chain);
}

/// Write location of the persisted block with `block_root`
fn persisted_write_location(database: &Database, block_root: &BlockRoot) -> WriteLocation {
    let state = database.inner.state.read_blocking();
    let block = state.block_tree.block(block_root).unwrap();
    let FullBlock::Persisted { write_location } = block.full_block() else {
        panic!("Block {block_root} is not persisted");
    };

    write_location
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn block_read_takes_the_header_again_after_the_disk_read() {
    // genesis - c1 - c2 - c3 and fork `f1` of `c1`, which is persisted at `c2` and pruned at `c3`
    // while it is read
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database_with_options(DatabaseOptions {
        block_confirmation_depth: BlockNumber::from(3),
        soft_confirmation_depth: BlockNumber::ZERO,
        ..database_options(&storage_backend)
    })
    .unwrap();
    let genesis_root = database.best_root();
    let c1 = persist_block(&database, 1, genesis_root, 0).unwrap();
    let f1 = persist_block(&database, 1, genesis_root, 1).unwrap();
    let c2 = persist_block(&database, 2, c1, 0).unwrap();
    storage_backend.hold_reads();
    let mut context = Context::from_waker(Waker::noop());
    let mut read = pin!(database.block(&f1));
    assert!(read.as_mut().poll(&mut context).is_pending());

    // Only the state holds the header during the disk read, and block import continues
    assert_eq!(
        database
            .inner
            .state
            .read_blocking()
            .block_tree
            .block(&f1)
            .unwrap()
            .header()
            .ref_count(),
        1
    );
    persist_block(&database, 3, c2, 0).unwrap();
    assert!(database.header(&f1).is_none());
    storage_backend.release_reads();

    assert_matches!(
        read.as_mut().poll(&mut context),
        Poll::Ready(Err(ReadBlockError::UnknownBlockRoot))
    );
}

/// Error of the worker that failed to write `segment_headers`, persisting of which is unavailable
/// once the worker exited
fn persist_segment_headers_worker_error(
    database: &Database,
    segment_headers: Vec<SegmentHeader>,
) -> io::Error {
    assert_matches!(
        block_on(database.persist_segment_headers(segment_headers)),
        Err(PersistSegmentHeadersError::Unavailable)
    );
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();

    error
}

/// Check that every method that writes is refused, since the worker exited. `database` only has
/// genesis block and no super segments, `segment_headers` are not persisted yet.
fn assert_refused_after_worker_exited(database: &Database, segment_headers: Vec<SegmentHeader>) {
    assert_matches!(
        persist_block(database, 1, database.best_root(), 0),
        Err(PersistBlockError::Unavailable)
    );
    assert_matches!(
        block_on(database.persist_segment_headers(segment_headers)),
        Err(PersistSegmentHeadersError::Unavailable)
    );
    assert_matches!(
        block_on(
            database.persist_super_segments(&[super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)])])
        ),
        Err(PersistSuperSegmentsError::Unavailable)
    );
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn storage_items_of_all_kinds_survive_reopen_across_page_groups() {
    // Storage items in page groups of 8 pages, `H` is the page group header, `P` is the chain
    // parameters, `N` is the next page group entry, `-` is an unused page. `S` is a temporary
    // storage item of what it lists: shard max local segment indices `M`, segment headers `sN` and
    // super segment headers `ssN` after the last full page.
    //
    // page group 0: H (permanent), P, segment headers 0..=93 (2 pages) and 94..=140, -, -, -
    // page group 1: H, S(s0), S(s0..=1), S(s0..=2), S(s0..=3), S(s0..=4), S(M, ss0), N
    // page group 2: H, genesis, S(M, s0..=4, ss0), c1, c2, S(s94), N (`c3` doesn't fit), -
    // page group 3: H, c3 (3 pages), S(s141), S(M, ss0..=1), S(s141..=142), -
    //
    // Once genesis is persisted, it is the base block, so the shard max local segment indices,
    // segment headers 0..=4 and super segment header 0 are written again in page group 2. Page
    // group 1 is freed with the temporary page group header of page group 3. Genesis is still the
    // base block after reopening, so nothing is written again.
    let storage_backend = MemoryStorageBackend::with_min_size(NonZeroU32::new(8).unwrap());
    let database = open_database(&storage_backend);
    let shard_index = ShardIndex::new(1).unwrap();
    let mut chain = vec![database.best_root()];

    for local_segment_index in 0..=4 {
        block_on(database.persist_segment_headers(vec![segment_header(local_segment_index)]))
            .unwrap();
    }
    block_on(
        database.persist_super_segments(&[super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)])]),
    )
    .unwrap();
    chain.extend(persist_chain(&database, chain[0], 1..=2, 0));
    // System contract states make `c3` take 3 pages
    let c3 = beacon_chain_block(3, chain[2], 0);
    chain.push(*c3.header.root());
    block_on(
        database.persist_block(
            c3,
            BlockDetails {
                mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
                system_contract_states: [ContractSlotState {
                    owner: Address::NULL,
                    contract: Address::SYSTEM_STATE,
                    contents: SharedAlignedBuffer::from_bytes(&[1; 2 * OwnedPages::ALIGN as usize]),
                }]
                .into_iter()
                .collect(),
            },
        ),
    )
    .unwrap();
    chain.extend(persist_chain(&database, chain[3], 4..=5, 0));
    block_on(database.persist_segment_headers((5..=94).map(segment_header).collect())).unwrap();
    chain.push(persist_block(&database, 6, chain[5], 0).unwrap());
    block_on(database.persist_segment_headers((95..=141).map(segment_header).collect())).unwrap();
    block_on(database.persist_super_segments(&[super_segment(
        1,
        &[(ShardIndex::BEACON_CHAIN, 1), (shard_index, 0)],
    )]))
    .unwrap();

    let database = reopen(database, &storage_backend);
    let num_writes_before = storage_backend.writes().len();

    let write_locations = chain[..=3]
        .iter()
        .map(|block_root| persisted_write_location(&database, block_root))
        .collect::<Vec<_>>();
    assert_eq!(
        write_locations,
        [(17, 1), (19, 1), (20, 1), (25, 3)].map(|(page_offset, num_pages)| WriteLocation {
            page_offset,
            num_pages,
        })
    );
    assert_eq!(num_headers_in_pages(&storage_backend).0, 141);
    assert_eq!(database.last_segment_header(), Some(segment_header(141)));
    for local_segment_index in 0..=141 {
        assert_eq!(
            database.get_segment_header(LocalSegmentIndex::from(local_segment_index)),
            Some(segment_header(local_segment_index))
        );
    }
    assert_eq!(
        database.last_super_segment_header(),
        Some(super_segment_header(1))
    );
    for super_segment_index in 0..=1 {
        assert_eq!(
            database.get_super_segment_header(SuperSegmentIndex::from(super_segment_index)),
            Some(super_segment_header(super_segment_index))
        );
    }
    assert_eq!(
        database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
        Some(LocalSegmentIndex::ONE)
    );
    assert_eq!(
        database.shard_max_local_segment_index(shard_index),
        Some(LocalSegmentIndex::ZERO)
    );
    assert_persisted_chain(&database, chain, 6);

    // Writing continues at the end of the temporary log, the block persisted after reopening is
    // not written yet
    block_on(database.persist_segment_headers(vec![segment_header(142)])).unwrap();
    assert_eq!(storage_backend.writes()[num_writes_before..], [(30, 1)]);
    let database = reopen(database, &storage_backend);
    assert_eq!(database.last_segment_header(), Some(segment_header(142)));
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn writes_are_refused_once_storage_is_full() {
    // Nothing is freed without blocks, so segment headers persisted one at a time fill the
    // temporary page groups of a database of the minimum size. Each of them takes a page, so fewer
    // of them than pages fit.
    let storage_backend = MemoryStorageBackend::with_min_size(NonZeroU32::new(16).unwrap());
    let database = open_database(&storage_backend);
    let num_segment_headers = (0..u64::from(storage_backend.num_pages()))
        .find(|&local_segment_index| {
            block_on(database.persist_segment_headers(vec![segment_header(local_segment_index)]))
                .is_err()
        })
        .unwrap();

    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert_refused_after_worker_exited(&database, vec![segment_header(num_segment_headers)]);

    let database = reopen(database, &storage_backend);
    assert_eq!(
        database.last_segment_header(),
        Some(segment_header(num_segment_headers - 1))
    );
    for local_segment_index in 0..num_segment_headers {
        assert_eq!(
            database.get_segment_header(LocalSegmentIndex::from(local_segment_index)),
            Some(segment_header(local_segment_index))
        );
    }
}

#[test]
fn storage_backend_below_the_minimum_size_is_rejected() {
    // Nothing is written to a storage backend one page below the minimum size, while one of exactly
    // the minimum size is opened
    let page_group_size = NonZeroU32::new(16).unwrap();
    let min_num_pages = min_num_pages(&database_options(&()), page_group_size);
    let storage_backend = MemoryStorageBackend::with_size(min_num_pages - 1, page_group_size);

    let result = open_database_with_options(database_options(&storage_backend));
    assert_matches!(
        result.err(),
        Some(ClientDatabaseError::StorageBackendTooSmall {
            num_pages,
            min_num_pages: error_min_num_pages,
            num_permanent_page_groups,
            num_temporary_page_groups,
        }) if num_pages == min_num_pages - 1
            && error_min_num_pages == min_num_pages
            && (num_permanent_page_groups + num_temporary_page_groups) * page_group_size.get()
                == min_num_pages
    );
    assert_eq!(read_chain_parameters(&storage_backend), []);

    let storage_backend = MemoryStorageBackend::with_size(min_num_pages, page_group_size);
    let database = open_database(&storage_backend);
    // Commits the chain parameters
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    drop(database);
    assert_eq!(
        read_chain_parameters(&storage_backend),
        [(1, *CHAIN_PARAMETERS)]
    );
}

#[test]
fn page_group_too_small_for_storage_items_is_rejected() {
    // Page groups of the test options need at least 8 pages, see `MIN_PAGE_GROUP_SIZE`
    let page_group_size = NonZeroU32::new(7).unwrap();
    assert_matches!(
        ClientDatabase::<OwnedBeaconChainBlock, ()>::min_num_pages(
            &database_options(&()),
            page_group_size
        ),
        Err(ClientDatabaseError::PageGroupTooSmallForStorageItems {
            page_group_size: 7,
            min_page_group_size: 8,
        })
    );
    let storage_backend =
        MemoryStorageBackend::with_size(64 * page_group_size.get(), page_group_size);
    assert_matches!(
        open_database_with_options(database_options(&storage_backend)).err(),
        Some(ClientDatabaseError::PageGroupTooSmallForStorageItems {
            page_group_size: 7,
            min_page_group_size: 8,
        })
    );
    min_num_pages(&database_options(&()), MIN_PAGE_GROUP_SIZE);
}

#[test]
#[cfg_attr(miri, ignore = "Size checks are safe code, too slow under Miri")]
fn storage_item_must_fit_into_page_group_with_page_group_header() {
    // With page groups of 8 pages, the largest storage item takes 6 pages next to the page group
    // header and the next page group entry. The highest local segment indices of shards are the
    // first field.
    let max_num_entries = (6 * OwnedPages::ALIGN - SHARD_MAX_LOCAL_SEGMENT_INDICES_OFFSET)
        / ShardMaxLocalSegmentIndex::SIZE;
    let new_storage_backend = || {
        let storage_backend = MemoryStorageBackend::with_min_size(NonZeroU32::new(8).unwrap());
        drop(open_database(&storage_backend));
        storage_backend
    };
    let write_entries = |storage_backend: &MemoryStorageBackend, num_entries| {
        write_temporary_storage_item(
            storage_backend,
            StorageItemTemporary::Segments(StorageItemTemporarySegments {
                shard_max_local_segment_indices: (0..num_entries)
                    .map(|shard_index| ShardMaxLocalSegmentIndex {
                        shard_index: ShardIndex::new(shard_index).unwrap(),
                        local_segment_index: Unaligned::from(LocalSegmentIndex::ONE),
                    })
                    .collect(),
                ..Default::default()
            }),
        )
    };

    let storage_backend = new_storage_backend();
    write_entries(&storage_backend, max_num_entries).unwrap();
    let database = open_database(&storage_backend);
    assert_eq!(
        database.shard_max_local_segment_index(ShardIndex::new(max_num_entries - 1).unwrap()),
        Some(LocalSegmentIndex::ONE)
    );

    let storage_backend = new_storage_backend();
    let error = write_entries(&storage_backend, max_num_entries + 1).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::QuotaExceeded);
    assert_eq!(
        error.to_string(),
        "Storage item is too large: 7 pages, max supported is 6 pages"
    );
}

#[test]
fn writes_are_refused_after_a_write_failure() {
    for (fault, expected_error) in [
        (Fault::Error, (io::ErrorKind::Other, "Write failed")),
        (
            Fault::Cancel,
            (
                io::ErrorKind::Interrupted,
                "Storage backend write was aborted",
            ),
        ),
    ] {
        let storage_backend = MemoryStorageBackend::new();
        let database = open_database(&storage_backend);
        block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();

        storage_backend.fail_write(0, fault);
        let error = persist_segment_headers_worker_error(&database, vec![segment_header(1)]);
        assert_eq!(
            (error.kind(), error.to_string().as_str()),
            expected_error,
            "{fault:?}"
        );
        assert_refused_after_worker_exited(&database, vec![segment_header(1)]);

        let database = reopen(database, &storage_backend);
        assert_eq!(
            database.last_segment_header(),
            Some(segment_header(0)),
            "{fault:?}"
        );
    }
}

#[test]
fn writes_are_refused_after_the_write_of_a_page_failed() {
    let page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    block_on(database.persist_segment_headers(segment_headers(0..page_end - 1))).unwrap();
    storage_backend.fail_write(0, Fault::Error);

    let error =
        persist_segment_headers_worker_error(&database, segment_headers(page_end - 1..page_end));
    assert_eq!(
        (error.kind(), error.to_string().as_str()),
        (io::ErrorKind::Other, "Write failed")
    );
    assert_refused_after_worker_exited(&database, segment_headers(page_end - 1..page_end));
}

#[test]
fn persisting_super_segments_fails_once_their_write_failed() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    storage_backend.fail_write(0, Fault::Error);

    assert_matches!(
        block_on(
            database.persist_super_segments(&[super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)])])
        ),
        Err(PersistSuperSegmentsError::Unavailable)
    );
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.to_string(), "Write failed");
}

#[test]
fn writes_wait_for_a_free_write_buffer_entry() {
    // The only write buffer entry is occupied by a write that is held back
    let storage_backend = MemoryStorageBackend::new();
    let database =
        open_database_with_options(buffered_database_options(&storage_backend, 1)).unwrap();
    storage_backend.hold_writes();
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();

    {
        let mut persist = pin!(database.persist_segment_headers(vec![segment_header(1)]));
        let mut context = Context::from_waker(Waker::noop());
        assert!(persist.as_mut().poll(&mut context).is_pending());
        run_workers();
        assert!(persist.as_mut().poll(&mut context).is_pending());

        storage_backend.release_writes();
        run_workers();
        assert_matches!(persist.as_mut().poll(&mut context), Poll::Ready(Ok(())));
    }

    let database = reopen(database, &storage_backend);
    assert_eq!(database.last_segment_header(), Some(segment_header(1)));
}

/// Database on a small storage backend that buffers a single write, with
/// `soft_confirmation_depth = 0`, so the first new best block writes genesis block and itself
fn database_with_single_write_buffer_entry() -> (MemoryStorageBackend, Database) {
    fn options<StorageBackend>(storage_backend: &StorageBackend) -> DatabaseOptions<StorageBackend>
    where
        StorageBackend: Clone,
    {
        DatabaseOptions {
            write_buffer_size: 1,
            soft_confirmation_depth: BlockNumber::ZERO,
            ..database_options(storage_backend)
        }
    }

    let page_group_size = NonZeroU32::new(8).unwrap();
    let storage_backend = MemoryStorageBackend::with_size(
        min_num_pages(&options(&()), page_group_size),
        page_group_size,
    );
    let database = open_database_with_options(options(&storage_backend)).unwrap();

    (storage_backend, database)
}

#[test]
fn future_dropped_before_sending_its_task_changes_nothing() {
    // A future that reserved space in the channel waits for the state lock and is dropped. Then the
    // task of segment header `0` waits in the channel, so other futures wait for space in it and
    // are dropped.
    let (storage_backend, database) = database_with_single_write_buffer_entry();
    let genesis_root = database.best_root();
    {
        let _state = database.inner.state.read_blocking();
        assert!(
            database
                .persist_segment_headers(vec![segment_header(1)])
                .now_or_never()
                .is_none()
        );
    }
    assert!(
        database
            .persist_segment_headers(vec![segment_header(0)])
            .now_or_never()
            .is_none()
    );
    assert!(
        database
            .persist_segment_headers(vec![segment_header(1)])
            .now_or_never()
            .is_none()
    );
    assert!(
        database
            .persist_super_segments(&[super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)])])
            .now_or_never()
            .is_none()
    );
    let block_details = BlockDetails {
        mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
        system_contract_states: [].into_iter().collect(),
    };
    assert!(
        database
            .persist_block(beacon_chain_block(1, genesis_root, 0), block_details)
            .now_or_never()
            .is_none()
    );

    let assert_unchanged = |database: &Database| {
        assert_eq!(database.last_segment_header(), Some(segment_header(0)));
        assert_eq!(database.last_super_segment_header(), None);
        assert_eq!(
            database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
            None
        );
        assert_eq!(database.best_root(), genesis_root);
    };
    assert_unchanged(&database);
    let database = reopen(database, &storage_backend);
    assert_unchanged(&database);
}

#[test]
#[cfg_attr(miri, ignore = "Cancellation is safe code, too slow under Miri")]
fn future_dropped_after_sending_its_task_is_written_completely() {
    // Each future is dropped while the worker waits to write the first storage item of its task,
    // since a held back write of segment headers persisted right before occupies the only write
    // buffer entry, so all storage items of the task are written after the drop
    let (storage_backend, database) = database_with_single_write_buffer_entry();
    let genesis_root = database.best_root();
    let c1 = beacon_chain_block(1, genesis_root, 0);
    let c1_root = *c1.header.root();
    let block_details = BlockDetails {
        mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
        system_contract_states: [].into_iter().collect(),
    };
    let page_end = NUM_SEGMENT_HEADERS_PER_PAGE;
    let super_segment_0 = super_segment(0, &[(ShardIndex::BEACON_CHAIN, 0)]);

    let drop_while_written =
        |segment_headers_before: Vec<SegmentHeader>,
         num_task_writes: usize,
         mut future: Pin<Box<dyn Future<Output = ()> + '_>>| {
            storage_backend.hold_writes();
            block_on(database.persist_segment_headers(segment_headers_before)).unwrap();
            assert!(
                future
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            run_workers();
            let num_writes = storage_backend.writes().len();
            drop(future);
            storage_backend.release_writes();
            run_workers();
            assert!(storage_backend.writes().len() - num_writes >= num_task_writes);
        };
    // Genesis block and `c1`
    drop_while_written(
        vec![segment_header(0)],
        2,
        Box::pin(
            database
                .persist_block(c1, block_details)
                .map(|result| assert!(result.unwrap().is_new_best)),
        ),
    );
    // A page of segment headers and the segment header after it
    drop_while_written(
        segment_headers(1..page_end - 1),
        2,
        Box::pin(
            database
                .persist_segment_headers(segment_headers(page_end - 1..page_end + 1))
                .map(Result::unwrap),
        ),
    );
    // The highest local segment indices of shards and super segment header `0`
    drop_while_written(
        vec![segment_header(page_end + 1)],
        2,
        Box::pin(
            database
                .persist_super_segments(slice::from_ref(&super_segment_0))
                .map(|result| assert!(result.unwrap())),
        ),
    );

    let assert_written = |database: &Database| {
        assert_eq!(database.best_root(), c1_root);
        assert_eq!(
            database.last_segment_header(),
            Some(segment_header(page_end + 1))
        );
        assert_eq!(
            database.last_super_segment_header(),
            Some(super_segment_header(0))
        );
        assert_eq!(
            database.shard_max_local_segment_index(ShardIndex::BEACON_CHAIN),
            Some(LocalSegmentIndex::ZERO)
        );
    };
    assert_written(&database);
    let database = reopen(database, &storage_backend);
    assert_written(&database);
    assert_eq!(num_headers_in_pages(&storage_backend), (page_end, 0));
}

#[test]
fn task_sent_after_worker_returned_is_refused() {
    // A future reserves space in the channel and waits for the state lock, while the worker
    // returns since the held back write of segment header `0` fails
    let (storage_backend, database) = database_with_single_write_buffer_entry();
    storage_backend.hold_writes();
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    let mut persist = pin!(database.persist_segment_headers(vec![segment_header(1)]));
    let mut context = Context::from_waker(Waker::noop());
    {
        let _state = database.inner.state.read_blocking();
        assert!(persist.as_mut().poll(&mut context).is_pending());
        storage_backend.fail_held_writes();
        run_workers();
    }
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.to_string(), "Write failed");

    assert_matches!(
        persist.as_mut().poll(&mut context),
        Poll::Ready(Err(PersistSegmentHeadersError::Unavailable))
    );
}

#[test]
fn task_scheduled_before_worker_returned_is_written() {
    // The worker schedules the write of segment header `1`, then returns since the held back write
    // of segment header `0` fails
    let storage_backend = MemoryStorageBackend::new();
    let database =
        open_database_with_options(buffered_database_options(&storage_backend, 2)).unwrap();
    storage_backend.hold_writes();
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    let mut persist = pin!(database.persist_segment_headers(vec![segment_header(1)]));
    let mut context = Context::from_waker(Waker::noop());
    assert!(persist.as_mut().poll(&mut context).is_pending());
    run_workers();
    storage_backend.fail_held_writes();
    run_workers();
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.to_string(), "Write failed");

    assert_matches!(persist.as_mut().poll(&mut context), Poll::Ready(Ok(())));
}

#[test]
fn worker_waits_for_writes_in_flight_once_database_is_dropped() {
    let (storage_backend, database) = database_with_single_write_buffer_entry();
    storage_backend.hold_writes();
    block_on(database.persist_segment_headers(vec![segment_header(0)])).unwrap();
    drop(database);
    run_workers();
    assert!(take_worker_error().is_none());

    storage_backend.fail_held_writes();
    run_workers();
    let ClientDatabaseWorkerError::StorageItemWriteError { error } = take_worker_error().unwrap();
    assert_eq!(error.to_string(), "Write failed");
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn block_written_twice_is_an_error() {
    // Genesis block is written again after `c4`
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();
    persist_chain(&database, genesis_root, 1..=4, 0);
    drop(database);
    let GenesisBlockBuilderResult {
        block: genesis_block,
        system_contract_states,
    } = genesis_block_builder();
    let location = write_temporary_storage_item(
        &storage_backend,
        StorageItemTemporary::Block(StorageItemTemporaryBlock {
            best_number: BlockNumber::ZERO,
            header: genesis_block.header.buffer().clone(),
            body: genesis_block.body.buffer().clone(),
            mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
            new_shard_segments_bits: Vec::new(),
            system_contract_states,
        }),
    )
    .unwrap();

    let result = open_database_with_options(database_options(&storage_backend));
    let Err(ClientDatabaseError::InvalidStorageItem {
        storage_item,
        page_offset,
        error: InvalidStorageItemError::BlockAlreadyKnown { block_root },
    }) = result
    else {
        panic!("Unexpected result: {:?}", result.err());
    };
    assert_eq!(
        (storage_item, page_offset, block_root),
        ("block", location.page_offset, genesis_root)
    );
}

#[test]
fn segment_headers_are_included_block_confirmation_depth_plus_one_after_last_archived_block() {
    // Segment `2` ends in the middle of block 20, which segment `3` completes
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let segment_headers = [0, 10, 20, 20, 30]
        .into_iter()
        .zip(0..)
        .map(
            |(last_archived_block_number, local_segment_index)| SegmentHeader {
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::from(last_archived_block_number).into(),
                    archived_progress: if local_segment_index == 2 {
                        ArchivedBlockProgress::new_partial(NonZeroU32::MIN)
                    } else {
                        ArchivedBlockProgress::new_complete()
                    },
                },
                ..segment_header(local_segment_index)
            },
        )
        .collect::<Vec<_>>();
    let assert_segment_headers_for_block = |cases: &[(u64, &[usize])]| {
        for &(block_number, local_segment_indices) in cases {
            let expected = local_segment_indices
                .iter()
                .map(|&local_segment_index| segment_headers[local_segment_index])
                .collect::<Vec<_>>();
            assert_eq!(
                database.segment_headers_for_block(BlockNumber::from(block_number)),
                expected,
                "{block_number}"
            );
        }
    };

    assert_segment_headers_for_block(&[(1, &[])]);

    // The genesis segment is only included in block 1
    block_on(database.persist_segment_headers(segment_headers[..1].to_vec())).unwrap();
    assert_segment_headers_for_block(&[(1, &[0]), (1 + block_confirmation_depth, &[])]);

    block_on(database.persist_segment_headers(segment_headers[1..].to_vec())).unwrap();
    assert_segment_headers_for_block(&[
        (0, &[]),
        (1, &[0]),
        (1 + block_confirmation_depth, &[]),
        (10 + block_confirmation_depth, &[]),
        (11 + block_confirmation_depth, &[1]),
        (12 + block_confirmation_depth, &[]),
        (21 + block_confirmation_depth, &[2, 3]),
        (31 + block_confirmation_depth, &[4]),
        (32 + block_confirmation_depth, &[]),
    ]);
}

#[test]
fn first_segment_header_of_a_shard_is_included_like_any_other() {
    // Segment `0` of intermediate shard 1 ends in the middle of block 5, which segment `1`
    // completes
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let block_confirmation_depth = block_confirmation_depth(&database);
    let intermediate_shard =
        open_intermediate_shard(&database, ShardIndex::new(1).unwrap()).unwrap();
    let segment_headers = [5, 5, 10]
        .into_iter()
        .zip(0..)
        .map(
            |(last_archived_block_number, local_segment_index)| SegmentHeader {
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::from(last_archived_block_number).into(),
                    archived_progress: if local_segment_index == 0 {
                        ArchivedBlockProgress::new_partial(NonZeroU32::MIN)
                    } else {
                        ArchivedBlockProgress::new_complete()
                    },
                },
                ..segment_header(local_segment_index)
            },
        )
        .collect::<Vec<_>>();
    let assert_segment_headers_for_block = |cases: &[(u64, &[usize])]| {
        for &(block_number, local_segment_indices) in cases {
            let expected = local_segment_indices
                .iter()
                .map(|&local_segment_index| segment_headers[local_segment_index])
                .collect::<Vec<_>>();
            assert_eq!(
                intermediate_shard.segment_headers_for_block(BlockNumber::from(block_number)),
                expected,
                "{block_number}"
            );
        }
    };

    block_on(intermediate_shard.persist_segment_headers(segment_headers[..1].to_vec())).unwrap();
    assert_segment_headers_for_block(&[
        (1, &[]),
        (5 + block_confirmation_depth, &[]),
        (6 + block_confirmation_depth, &[0]),
        (7 + block_confirmation_depth, &[]),
    ]);

    block_on(intermediate_shard.persist_segment_headers(segment_headers[1..].to_vec())).unwrap();
    assert_segment_headers_for_block(&[
        (1, &[]),
        (6 + block_confirmation_depth, &[0, 1]),
        (11 + block_confirmation_depth, &[2]),
    ]);
}

#[test]
fn super_segment_headers_are_found_by_block_number_and_segment_index() {
    // Super segments with segments `0`, `1 ..= 3` and `4` target blocks 4, 8 and 12. A super
    // segment never targets the genesis block, there is no history before it to archive.
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let super_segment_headers = [(0, 1, 4), (3, 3, 8), (4, 1, 12)]
        .into_iter()
        .zip(0..)
        .map(
            |((max_segment_index, num_segments, target_block_number), super_segment_index)| {
                SuperSegmentHeader {
                    max_segment_index: SegmentIndex::from(max_segment_index).into(),
                    target_beacon_chain_block_number: BlockNumber::from(target_block_number).into(),
                    num_segments,
                    ..super_segment_header(super_segment_index)
                }
            },
        )
        .collect::<Vec<_>>();
    let previous_super_segment_header =
        |block_number| database.previous_super_segment_header(BlockNumber::from(block_number));
    let super_segment_header_for_segment_index = |segment_index| {
        database.get_super_segment_header_for_segment_index(SegmentIndex::from(segment_index))
    };

    assert_eq!(previous_super_segment_header(5), None);
    assert_eq!(super_segment_header_for_segment_index(0), None);

    block_on(
        database.persist_super_segments(
            &super_segment_headers
                .iter()
                .map(|&header| SuperSegment {
                    header,
                    segment_roots: [].into(),
                })
                .collect::<Vec<_>>(),
        ),
    )
    .unwrap();

    for (block_number, expected) in [
        (0, None),
        (1, None),
        (4, None),
        (5, Some(0)),
        (8, Some(0)),
        (9, Some(1)),
        (12, Some(1)),
        (13, Some(2)),
        (100, Some(2)),
    ] {
        assert_eq!(
            previous_super_segment_header(block_number),
            expected.map(|index: usize| super_segment_headers[index]),
            "{block_number}"
        );
    }
    for (segment_index, expected) in [
        (0, Some(0)),
        (1, Some(1)),
        (2, Some(1)),
        (3, Some(1)),
        (4, Some(2)),
        (5, None),
    ] {
        assert_eq!(
            super_segment_header_for_segment_index(segment_index),
            expected.map(|index: usize| super_segment_headers[index]),
            "{segment_index}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn first_block_on_fresh_database_replaces_genesis_block() {
    // c100 (with an unknown parent, replaces genesis) - c101 .. c106 (best block, `c100 .. c103`
    // are persisted)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();

    let mut chain = vec![persist_block(&database, 100, BlockRoot::default(), 0).unwrap()];
    assert_eq!(database.best_root(), chain[0]);
    assert!(database.header(&genesis_root).is_none());
    chain.extend(persist_chain(&database, chain[0], 101..=106, 0));

    let database = reopen(database, &storage_backend);

    let best_root = chain[3];
    assert_eq!(database.best_root(), best_root);
    assert!(database.header(&genesis_root).is_none());
    assert_eq!(ancestor_root(&database, 99, &best_root), None);
    for (number, block_root) in (100..).zip(&chain[..=3]) {
        assert_eq!(
            ancestor_root(&database, number, &best_root),
            Some(*block_root)
        );
        let block = block_on(database.block(block_root)).unwrap();
        assert_eq!(*block.header.root(), *block_root);
    }
    persist_block(&database, 104, best_root, 0).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn first_block_on_reopened_database_with_only_genesis_block_as_base_block_replaces_it() {
    // genesis (persisted, the base block) - c1 (its write is lost) .. c4, then c100 (with an
    // unknown parent, replaces genesis) - c101 .. c104 (best block, `c100` and `c101` are
    // persisted)
    //
    // Segment headers fill the first temporary page group, genesis is the first storage item of
    // the second one, and segment headers written again and more segment headers fill the rest of
    // it. `c1` is the first storage item of the third temporary page group. The temporary page
    // group header of that page group records genesis as the base block and reaches the pages while
    // `c1` doesn't, so the temporary log starts at genesis as the base block. The first temporary
    // page group is corrupted, as if it was reused after being freed.
    let storage_backend = MemoryStorageBackend::with_min_size(NonZeroU32::new(8).unwrap());
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();
    for local_segment_index in 0..6 {
        block_on(database.persist_segment_headers(vec![segment_header(local_segment_index)]))
            .unwrap();
    }
    // Genesis is written with `c3`
    let chain = persist_chain(&database, genesis_root, 1..=3, 0);
    for local_segment_index in 6..10 {
        block_on(database.persist_segment_headers(vec![segment_header(local_segment_index)]))
            .unwrap();
    }
    let num_writes_before = storage_backend.writes().len();
    storage_backend.fail_write(2, Fault::Tear { num_pages: 1 });
    persist_block(&database, 4, chain[2], 0).unwrap();
    // Segment headers written again with genesis as the base block, the next page group entry,
    // then the temporary page group header of the next page group with `c1`
    assert_eq!(
        storage_backend.writes()[num_writes_before..],
        [(22, 1), (23, 1), (24, 2)]
    );
    storage_backend.flip_byte(9, 0);
    let database = reopen(database, &storage_backend);
    assert_eq!(database.best_root(), genesis_root);
    assert_eq!(database.last_segment_header(), Some(segment_header(9)));

    let mut chain = vec![persist_block(&database, 100, BlockRoot::default(), 0).unwrap()];
    chain.extend(persist_chain(&database, chain[0], 101..=104, 0));

    let database = reopen(database, &storage_backend);
    let best_root = chain[1];
    assert_eq!(database.best_root(), best_root);
    assert!(database.header(&genesis_root).is_none());
    for block_root in &chain[..=1] {
        let block = block_on(database.block(block_root)).unwrap();
        assert_eq!(*block.header.root(), *block_root);
    }
    persist_block(&database, 102, best_root, 0).unwrap();
}

/// Write storage items of `blocks` at the end of the temporary log of the database on
/// `storage_backend`, which must not be open, returns their locations
fn write_blocks(
    storage_backend: &MemoryStorageBackend,
    blocks: &[&OwnedBeaconChainBlock],
) -> Vec<WriteLocation> {
    let mut storage_backend_adapter = open_storage_backend_adapter(storage_backend);

    blocks
        .iter()
        .map(|block| {
            block_on(storage_backend_adapter.write_temporary_storage_item(
                StorageItemTemporary::Block(StorageItemTemporaryBlock {
                    best_number: BlockNumber::ZERO,
                    header: block.header.buffer().clone(),
                    body: block.body.buffer().clone(),
                    mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
                    new_shard_segments_bits: Vec::new(),
                    system_contract_states: [].into_iter().collect(),
                }),
            ))
            .unwrap()
        })
        .collect()
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn replay_keeps_only_the_starting_block_and_its_descendants() {
    // genesis - c100 (replaces genesis, unknown parent) - c101 - c102, then blocks with the same
    // unknown parent as `c100`: `o99` below it, `o100` next to it and `o103` above `c102`
    let storage_backend = MemoryStorageBackend::new();
    drop(open_database(&storage_backend));
    let genesis = genesis_block_builder().block;
    let c100 = beacon_chain_block(100, BlockRoot::default(), 0);
    let c101 = beacon_chain_block(101, *c100.header.root(), 0);
    let c102 = beacon_chain_block(102, *c101.header.root(), 0);
    let [o99, o100, o103] =
        [99, 100, 103].map(|number| beacon_chain_block(number, BlockRoot::default(), 1));
    let chain = [&c100, &c101, &c102].map(|block| *block.header.root());
    let skipped = [&genesis, &o99, &o100, &o103].map(|block| *block.header.root());
    write_blocks(
        &storage_backend,
        &[&genesis, &c100, &c101, &c102, &o99, &o100, &o103],
    );

    let database = open_database(&storage_backend);

    assert_eq!(database.best_root(), chain[2]);
    for block_root in &chain {
        let block = block_on(database.block(block_root)).unwrap();
        assert_eq!(*block.header.root(), *block_root);
    }
    for block_root in &skipped {
        assert!(database.header(block_root).is_none());
        assert_matches!(
            block_on(database.block(block_root)),
            Err(ReadBlockError::UnknownBlockRoot)
        );
    }
    assert_matches!(
        persist_owned_block(&database, o103),
        Err(PersistBlockError::MissingParent)
    );
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn block_whose_number_does_not_follow_its_parent_is_an_error() {
    // genesis - c1 - b, where `b` has the number of its parent or is one block too high
    for number in [1, 3] {
        let storage_backend = MemoryStorageBackend::new();
        drop(open_database(&storage_backend));
        let genesis = genesis_block_builder().block;
        let c1 = beacon_chain_block(1, *genesis.header.root(), 0);
        let block = beacon_chain_block(number, *c1.header.root(), 0);
        let locations = write_blocks(&storage_backend, &[&genesis, &c1, &block]);

        let result = open_database_with_options(database_options(&storage_backend));
        let Err(ClientDatabaseError::InvalidStorageItem {
            storage_item,
            page_offset,
            error:
                InvalidStorageItemError::BlockNumberDoesNotFollowParent {
                    block_number,
                    parent_number,
                },
        }) = result
        else {
            panic!("Unexpected result for {number}: {:?}", result.err());
        };
        assert_eq!(
            (storage_item, page_offset, block_number, parent_number),
            (
                "block",
                locations[2].page_offset,
                BlockNumber::from(number),
                BlockNumber::ONE
            )
        );
    }
}

#[test]
fn ancestor_header_follows_fork_across_several_block_numbers() {
    // genesis -+- c1 .. c4 (best block)
    //          \- a1 - a2 - a3
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=4, 0));
    let mut fork_chain = vec![chain[0]];
    fork_chain.extend(persist_chain(&database, chain[0], 1..=3, 1));
    assert_eq!(database.best_root(), chain[4]);

    for (number, descendant_root, expected_root) in [
        (1, fork_chain[3], fork_chain[1]),
        (2, fork_chain[3], fork_chain[2]),
        (1, fork_chain[2], fork_chain[1]),
        (0, fork_chain[3], chain[0]),
        (1, chain[3], chain[1]),
        (1, chain[4], chain[1]),
    ] {
        assert_eq!(
            ancestor_root(&database, number, &descendant_root),
            Some(expected_root),
            "{number} {descendant_root}"
        );
    }
}

/// Database with a persisted block `c2`, whose root is returned with the storage backend
fn database_with_persisted_block() -> (MemoryStorageBackend, Database, BlockRoot) {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let chain = persist_chain(&database, database.best_root(), 1..=6, 0);
    let block_root = chain[1];
    // Blocks are read from the storage backend once persisted
    block_on(database.block(&block_root)).unwrap();

    (storage_backend, database, block_root)
}

/// Error of reading the block with `block_root`
fn read_block_error(database: &Database, block_root: &BlockRoot) -> io::Error {
    let result = block_on(database.block(block_root));
    let Err(ReadBlockError::StorageItemReadError { error }) = result else {
        panic!("Unexpected result: {result:?}");
    };

    error
}

#[test]
fn persisted_block_read_fails_on_corrupted_page() {
    let (storage_backend, database, block_root) = database_with_persisted_block();
    let WriteLocation {
        page_offset,
        num_pages: _,
    } = persisted_write_location(&database, &block_root);
    let storage_item_error = |byte_offset: usize| {
        let byte_offset = u32::try_from(byte_offset).unwrap();
        storage_backend.flip_byte(page_offset, byte_offset);
        let error = read_block_error(&database, &block_root);
        storage_backend.flip_byte(page_offset, byte_offset);

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        *error
            .into_inner()
            .unwrap()
            .downcast::<StorageItemError>()
            .unwrap()
    };

    // The first byte of the prefix and the first byte of the storage item that follows it
    assert_matches!(
        storage_item_error(0),
        StorageItemError::DescriptorChecksumMismatch {
            expected: _,
            actual: _
        }
    );
    assert_matches!(
        storage_item_error(size_of::<StorageItemPrefix>()),
        StorageItemError::StorageItemChecksumMismatch {
            expected: _,
            actual: _
        }
    );

    block_on(database.block(&block_root)).unwrap();
}

#[test]
fn persisted_block_read_fails_on_failed_backend_read() {
    let (storage_backend, database, block_root) = database_with_persisted_block();

    for (fault, expected_error) in [
        (Fault::Error, (io::ErrorKind::Other, "Read failed")),
        (
            Fault::Cancel,
            (
                io::ErrorKind::Interrupted,
                "Storage backend read was aborted",
            ),
        ),
    ] {
        storage_backend.fail_read(0, fault);
        let error = read_block_error(&database, &block_root);
        assert_eq!(
            (error.kind(), error.to_string().as_str()),
            expected_error,
            "{fault:?}"
        );
    }
    block_on(database.block(&block_root)).unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "Read errors are safe code, too slow under Miri")]
fn persisted_block_read_fails_on_storage_item_that_is_not_block() {
    // The write location of the block is replaced with that of another storage item
    let (storage_backend, database, block_root) = database_with_persisted_block();
    drop(database);
    let storage_item_write_location = write_temporary_storage_item(
        &storage_backend,
        temporary_segment_headers(vec![segment_header(0)]),
    )
    .unwrap();
    let database = open_database(&storage_backend);
    {
        let mut state = database.inner.state.write_blocking();
        let block = state.block_tree_mut().block_mut(&block_root).unwrap();
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not need other fields"
        )]
        let (ClientDatabaseBlock::Persisted { write_location, .. }
        | ClientDatabaseBlock::PersistedConfirmed { write_location, .. }) = block
        else {
            panic!("Block is not persisted");
        };
        *write_location = storage_item_write_location;
    }

    let error = read_block_error(&database, &block_root);
    assert_eq!(error.kind(), io::ErrorKind::Other);
    assert_eq!(error.to_string(), "Storage item is not a block");
}

#[test]
fn min_size_of_test_options() {
    fn min_size<Block>(page_group_size: u32) -> (u32, u32)
    where
        Block: GenericOwnedBlock,
    {
        let options = ClientDatabaseInnerOptions::new(&database_options(&())).unwrap();
        let min_size = MinSize::new::<Block>(&options, page_group_size).unwrap();

        (
            min_size.num_permanent_page_groups,
            min_size.num_temporary_page_groups,
        )
    }

    let min_page_group_size = MIN_PAGE_GROUP_SIZE.get();
    // Golden values, they only change with the minimum size of the database
    assert_eq!(
        min_size::<OwnedBeaconChainBlock>(min_page_group_size),
        (3, 104)
    );
    assert_eq!(min_size::<OwnedBeaconChainBlock>(64), (1, 5));
    assert_eq!(
        min_size::<OwnedIntermediateShardBlock>(min_page_group_size),
        (1, 13)
    );
    assert_eq!(min_size::<OwnedIntermediateShardBlock>(64), (1, 4));
    assert_eq!(
        min_size::<OwnedLeafShardBlock>(min_page_group_size),
        (1, 13)
    );
    assert_eq!(min_size::<OwnedLeafShardBlock>(64), (1, 4));
}

/// Whether the block with `block_root` of `database` is written or being written
#[expect(
    clippy::rest_pattern_accessible_field,
    reason = "Do not need other fields"
)]
fn is_written(database: &Database, block_root: &BlockRoot) -> bool {
    database
        .inner
        .state
        .read_blocking()
        .block_tree
        .block(block_root)
        .is_some_and(|block| !matches!(block, ClientDatabaseBlock::InMemory { .. }))
}

/// The number of pages of orphaned blocks of `database`, see `State::num_orphaned_pages`
fn num_orphaned_pages(database: &Database) -> u64 {
    database.inner.state.read_blocking().num_orphaned_pages
}

/// The number of the oldest block of `database` in memory
fn oldest_number(database: &Database) -> u64 {
    let state = database.inner.state.read_blocking();
    let oldest_block = state.block_tree.blocks().last().unwrap().first().unwrap();

    u64::from(oldest_block.header().header().prefix.number)
}

/// What [`persist_chain_with_orphaned_forks()`] observed after a block
#[derive(Debug, Copy, Clone)]
struct OrphanedForksStep {
    /// Whether the block at block offset `soft_confirmation_depth` is written
    soft_confirmed_written: bool,
    /// The number of pages of orphaned blocks
    num_orphaned_pages: u64,
    /// The number of the oldest block in memory
    oldest_number: u64,
}

/// Persist blocks `c1 ..= c{last_number}` on top of genesis of `database` with
/// [`persist_chain_with_segments()`], and a fork block next to every second of them up to
/// `c{last_fork_number}`. Returns the chain and what was observed after each block.
///
/// Fork blocks are written at block offset 3 along with the blocks at their heights, so each
/// written fork block is counted as an orphaned block.
fn persist_chain_with_orphaned_forks(
    database: &Database,
    last_number: u64,
    last_fork_number: u64,
) -> (Vec<BlockRoot>, Vec<OrphanedForksStep>) {
    let mut chain = vec![database.best_root()];
    let mut steps = Vec::new();
    for number in 1..=last_number {
        let parent_root = *chain.last().unwrap();
        chain.extend(persist_chain_with_segments(
            database,
            parent_root,
            number..=number,
            0,
        ));
        if number.is_multiple_of(2) && number <= last_fork_number {
            persist_block(database, number, parent_root, 1).unwrap();
        }

        steps.push(OrphanedForksStep {
            soft_confirmed_written: is_written(
                database,
                &chain[usize::try_from(number.saturating_sub(3)).unwrap()],
            ),
            num_orphaned_pages: num_orphaned_pages(database),
            oldest_number: oldest_number(database),
        });
    }

    (chain, steps)
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn blocks_are_only_written_once_confirmed_while_orphaned_blocks_exceed_the_budget() {
    // Fork blocks next to `c2 .. c40` would take more than the budget of 8 pages once written.
    // Then blocks are only written at block offset 5, where they are confirmed, until the temporary
    // page groups holding orphaned blocks are freed and orphaned blocks fit into the budget again.
    let storage_backend = MemoryStorageBackend::with_min_size(NonZeroU32::new(8).unwrap());
    let database = open_database(&storage_backend);
    let (chain, steps) = persist_chain_with_orphaned_forks(&database, 80, 40);

    let num_budget_pages = ORPHANED_BLOCKS_BUDGET / u64::from(OwnedPages::ALIGN);
    assert!(
        steps
            .iter()
            .all(|step| step.num_orphaned_pages <= num_budget_pages)
    );
    // Genesis is written with `c3`, from then on blocks are written at block offset 3 until the
    // budget is full
    let first_full_budget_index = steps
        .iter()
        .position(|step| step.num_orphaned_pages == num_budget_pages)
        .unwrap();
    assert!(
        steps[2..=first_full_budget_index]
            .iter()
            .all(|step| step.soft_confirmed_written)
    );
    assert!(
        steps[first_full_budget_index..40]
            .iter()
            .any(|step| !step.soft_confirmed_written)
    );
    // Orphaned blocks are gone once their temporary page groups are freed
    assert!(
        steps[70..]
            .iter()
            .all(|step| step.soft_confirmed_written && step.num_orphaned_pages == 0)
    );

    let database = reopen(database, &storage_backend);
    assert_eq!(
        database.best_root(),
        chain[usize::try_from(highest_persisted_number(&database, 80)).unwrap()]
    );
    assert_eq!(num_orphaned_pages(&database), 0);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn retention_horizon_holds_until_blocks_between_both_writing_depths_are_written() {
    // Blocks are only written once confirmed for a while, like in
    // `blocks_are_only_written_once_confirmed_while_orphaned_blocks_exceed_the_budget()`. Once
    // freeing temporary page groups brings orphaned blocks under the budget, blocks are written at
    // `soft_confirmation_depth` again, and the blocks between `soft_confirmation_depth` and
    // `block_confirmation_depth` are written after the new base block is set. So the retention
    // horizon of the block that switches back still follows `block_confirmation_depth`. A larger
    // retarget interval makes the blocks horizon lower than the segments horizon.
    fn options<StorageBackend>(storage_backend: &StorageBackend) -> DatabaseOptions<StorageBackend>
    where
        StorageBackend: Clone,
    {
        DatabaseOptions {
            retarget_interval: BlockNumber::from(20),
            ..database_options(storage_backend)
        }
    }

    let page_group_size = NonZeroU32::new(8).unwrap();
    let storage_backend = MemoryStorageBackend::with_size(
        min_num_pages(&options(&()), page_group_size),
        page_group_size,
    );
    let database = open_database_with_options(options(&storage_backend)).unwrap();
    let (_chain, steps) = persist_chain_with_orphaned_forks(&database, 50, 40);

    let options = &database.inner.options;
    let min_depth = u64::from(options.lookback_depth(RealShardKind::BeaconChain))
        + u64::from(options.reopen_slack(options.block_confirmation_depth));
    // Steps from `c3` on, when genesis is written
    let switch_back_steps = steps[2..]
        .windows(2)
        .zip(4..)
        .filter(|(steps, _number)| {
            !steps[0].soft_confirmed_written && steps[1].soft_confirmed_written
        })
        .map(|(steps, number)| (number, steps[1].oldest_number))
        .collect::<Vec<_>>();
    assert!(
        switch_back_steps
            .iter()
            .any(|&(number, _oldest_number)| number > min_depth)
    );
    for (number, oldest_number) in switch_back_steps {
        assert!(
            oldest_number <= number.saturating_sub(min_depth),
            "c{number}: oldest c{oldest_number}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn block_written_after_a_pruned_block_at_its_height_is_counted() {
    // Fork blocks next to `c2 .. c16` fill the budget of 8 pages, nothing is dropped without
    // segments. Then a fork of `c19` (block offset 4) with `a20 .. a25` becomes the best chain and
    // prunes `c20`, which was written at block offset 3. Blocks are only written once confirmed, so
    // `a20` is written at block offset 5 and goes over the budget by one page. Only blocks at block
    // offsets from `soft_confirmation_depth` to `block_confirmation_depth - 2` can do that.
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    for number in 1..=23 {
        let parent_root = *chain.last().unwrap();
        chain.push(persist_block(&database, number, parent_root, 0).unwrap());
        if number.is_multiple_of(2) && number <= 16 {
            persist_block(&database, number, parent_root, 1).unwrap();
        }
    }
    let num_budget_pages = ORPHANED_BLOCKS_BUDGET / u64::from(OwnedPages::ALIGN);
    assert_eq!(num_orphaned_pages(&database), num_budget_pages);
    assert!(is_written(&database, &chain[20]));

    let fork = persist_chain(&database, chain[19], 20..=24, 1);
    assert_eq!(database.best_root(), fork[4]);
    assert!(
        !database
            .inner
            .state
            .read_blocking()
            .block_tree
            .contains(&chain[20])
    );
    assert!(!is_written(&database, &fork[0]));
    assert_eq!(num_orphaned_pages(&database), num_budget_pages);

    persist_block(&database, 25, fork[4], 1).unwrap();
    assert!(is_written(&database, &fork[0]));
    // `a21` is at block offset 4
    assert!(!is_written(&database, &fork[1]));
    assert_eq!(num_orphaned_pages(&database), num_budget_pages + 1);

    // Replay counts written blocks the same way, `a21` is lost with the blocks above it
    let database = reopen(database, &storage_backend);
    assert_eq!(database.best_root(), fork[0]);
    assert_eq!(num_orphaned_pages(&database), num_budget_pages + 1);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn restart_and_reorg_cycles_do_not_keep_adding_orphaned_blocks() {
    // Each cycle reopens the database at the highest persisted block `cP`, tries a fork block next
    // to it and extends whichever is accepted by `block_confirmation_depth` blocks, so a fork block
    // is written once confirmed. Without a budget, only the fork block of the first cycle with
    // `block_confirmation_depth = 3` is accepted. It goes over the budget by one block, which the
    // minimum size allows for. Blocks record the best block number when they are written, so later
    // fork blocks next to the highest persisted block are rejected.
    for block_confirmation_depth in [2, 3] {
        let storage_backend = MemoryStorageBackend::new();
        let mut database = open_database_with_options(DatabaseOptions {
            block_confirmation_depth: BlockNumber::from(block_confirmation_depth),
            soft_confirmation_depth: BlockNumber::ONE,
            orphaned_blocks_budget: 0,
            ..database_options(&storage_backend)
        })
        .unwrap();
        let genesis_root = database.best_root();
        persist_chain(&database, genesis_root, 1..=10, 0);

        let mut num_accepted_fork_blocks = 0;
        for cycle in 1..=4 {
            database = reopen(database, &storage_backend);
            let best_header = database.best_header();
            let best_header = best_header.header();
            let best_number = u64::from(best_header.prefix.number);
            let parent_root = match persist_block(
                &database,
                best_number,
                best_header.prefix.parent_root,
                cycle,
            ) {
                Ok(fork_root) => {
                    num_accepted_fork_blocks += 1;
                    fork_root
                }
                Err(error) => {
                    assert_matches!(error, PersistBlockError::OutsideAcceptableRange);
                    *best_header.root()
                }
            };
            persist_chain(
                &database,
                parent_root,
                best_number + 1..=best_number + block_confirmation_depth,
                cycle,
            );
        }

        assert_eq!(num_accepted_fork_blocks, block_confirmation_depth - 2);
        assert_eq!(num_orphaned_pages(&database), block_confirmation_depth - 2);
    }
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn orphaned_blocks_are_counted_until_their_temporary_page_group_is_freed() {
    // Fork blocks next to `c2 .. c12` take a page each. Their heights are dropped before their
    // temporary page groups are freed, which happens before `c40`.
    let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
    let database = open_database(&storage_backend);
    let (_chain, steps) = persist_chain_with_orphaned_forks(&database, 40, 12);

    let num_fork_blocks_in_memory = |step: &OrphanedForksStep| {
        (step.oldest_number.max(1)..=12)
            .filter(|number| number.is_multiple_of(2))
            .count()
    };
    assert!(
        steps.iter().any(|step| step.num_orphaned_pages
            > u64::try_from(num_fork_blocks_in_memory(step)).unwrap())
    );
    assert_eq!(steps.last().unwrap().num_orphaned_pages, 0);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn orphaned_blocks_freed_by_a_segment_header_write_are_subtracted() {
    // Fork blocks next to `c2 .. c12` take a page each. `c21` moves the base block to `c4`. The
    // segment header written next enters a new temporary page group, which frees the one in front
    // of the page group of the base block. No blocks are in flight then.
    let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
    let database = open_database(&storage_backend);
    let (_chain, steps) = persist_chain_with_orphaned_forks(&database, 21, 12);
    let last_step = steps.last().unwrap();
    assert_eq!(last_step.oldest_number, 4);
    assert_eq!(last_step.num_orphaned_pages, 6);

    let last_segment_header = database.last_segment_header().unwrap();
    let local_segment_index = u64::from(last_segment_header.index.as_inner()) + 1;
    let num_writes_before = storage_backend.writes().len();
    block_on(database.persist_segment_headers(vec![segment_header(local_segment_index)])).unwrap();
    assert_eq!(
        page_groups_of_page_group_headers(
            &storage_backend.writes()[num_writes_before..],
            MIN_PAGE_GROUP_SIZE
        )
        .len(),
        1
    );
    assert_eq!(num_orphaned_pages(&database), 5);

    let database = reopen(database, &storage_backend);
    assert_eq!(num_orphaned_pages(&database), 5);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn orphaned_blocks_survive_reopen_in_temporary_page_group_headers() {
    // Fork blocks next to `c2 .. c12` take a page each. After `c30`, the base block is `c12` and
    // the fork blocks next to lower blocks are in freed temporary page groups. The fork block next
    // to `c12` is written in front of it, so replay doesn't read it, the temporary page group
    // header of the next page group recorded it.
    let storage_backend = MemoryStorageBackend::with_min_size(MIN_PAGE_GROUP_SIZE);
    let database = open_database(&storage_backend);
    persist_chain_with_orphaned_forks(&database, 30, 12);

    let database = reopen(database, &storage_backend);
    assert_eq!(oldest_number(&database), 12);
    assert_eq!(num_orphaned_pages(&database), 1);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn orphaned_blocks_of_the_last_temporary_page_group_are_counted_by_replay() {
    // genesis - c1 - c2 - c3 in a single temporary page group, with `f2` next to `c2`, and `x3`
    // next to `c3`, whose parent is unknown. `x3` is written in front of `c3`, so it is replayed
    // before its height exists.
    let storage_backend = MemoryStorageBackend::new();
    drop(open_database(&storage_backend));
    let genesis = genesis_block_builder().block;
    let c1 = beacon_chain_block(1, *genesis.header.root(), 0);
    let c2 = beacon_chain_block(2, *c1.header.root(), 0);
    let f2 = beacon_chain_block(2, *c1.header.root(), 1);
    let x3 = beacon_chain_block(3, BlockRoot::default(), 1);
    let c3 = beacon_chain_block(3, *c2.header.root(), 0);
    let c3_root = *c3.header.root();
    let write_locations = write_blocks(&storage_backend, &[&genesis, &c1, &c2, &f2, &x3, &c3]);
    assert!(
        write_locations
            .iter()
            .all(|write_location| write_location.num_pages == 1)
    );

    // `f2` and `c3` are counted with a page each
    let database = open_database(&storage_backend);
    assert_eq!(database.best_root(), c3_root);
    assert_eq!(num_orphaned_pages(&database), 2);

    // Heights in memory record the blocks written there before opening, so the fork block `g3`
    // next to `c3` is counted once it is written at block offset 3
    persist_block(&database, 3, *c2.header.root(), 2).unwrap();
    persist_chain(&database, c3_root, 4..=6, 0);
    assert_eq!(num_orphaned_pages(&database), 3);
}
