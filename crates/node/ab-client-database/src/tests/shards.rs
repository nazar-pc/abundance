//! Database instances of shards on the storage backend of the beacon chain

use crate::test_utils::{
    Fault, MemoryStorageBackend, PAGE_GROUP_SIZE, block_on, database_options,
    intermediate_shard_block, intermediate_shard_options, leaf_shard_block, num_min_page_groups,
    open_database, open_database_with_closed_shards, open_intermediate_shard, open_leaf_shard,
    persist_chain_with, run_workers, segment_header,
};
use crate::{ClientDatabase, ClientDatabaseError};
use ab_client_api::{BlockDetails, ChainInfo, ChainInfoWrite};
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{
    GenericOwnedBlock, OwnedBeaconChainBlock, OwnedIntermediateShardBlock, OwnedLeafShardBlock,
};
use ab_core_primitives::segments::LocalSegmentIndex;
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use std::assert_matches;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::pin::pin;
use std::task::{Context, Waker};
use triomphe::Arc;

/// Storage backend formatted with page groups of [`PAGE_GROUP_SIZE`] pages, with room for the
/// beacon chain, `num_intermediate_shards` intermediate shards and `num_leaf_shards` leaf shards of
/// the minimum size
fn storage_backend_with_room_for(
    num_intermediate_shards: u32,
    num_leaf_shards: u32,
) -> MemoryStorageBackend {
    let num_page_groups = num_min_page_groups::<OwnedBeaconChainBlock>(PAGE_GROUP_SIZE)
        + num_intermediate_shards
            * num_min_page_groups::<OwnedIntermediateShardBlock>(PAGE_GROUP_SIZE)
        + num_leaf_shards * num_min_page_groups::<OwnedLeafShardBlock>(PAGE_GROUP_SIZE);

    MemoryStorageBackend::with_size(num_page_groups * PAGE_GROUP_SIZE.get(), PAGE_GROUP_SIZE)
}

/// Shard index from `shard_index`
fn shard(shard_index: u32) -> ShardIndex {
    ShardIndex::new(shard_index).unwrap()
}

/// Number of the best block of `database`
fn best_number<Block>(database: &ClientDatabase<Block, MemoryStorageBackend>) -> u64
where
    Block: GenericOwnedBlock,
{
    u64::from(database.best_header().header().prefix.number)
}

/// Persist blocks of intermediate shard `shard_index` with `numbers` on top of the best block of
/// `database`, `salt` makes them unique
fn persist_intermediate_shard_chain(
    database: &ClientDatabase<OwnedIntermediateShardBlock, MemoryStorageBackend>,
    shard_index: ShardIndex,
    numbers: RangeInclusive<u64>,
    salt: u64,
) {
    persist_chain_with(database, numbers, |number, parent_root| {
        intermediate_shard_block(shard_index, number, parent_root, salt)
    });
}

#[test]
#[cfg_attr(miri, ignore = "Opening shards is safe code, too slow under Miri")]
fn shard_is_replayed_when_it_is_opened_again() {
    // Intermediate shard 1 persists blocks 1 to 10, which writes blocks up to 7. Its instance is
    // dropped and opened again right away, then again after the database is reopened, when it is a
    // closed shard. Both times, the written blocks are replayed and the shard continues after them.
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 0);
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=10, 0);
    drop(intermediate_shard);

    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 7);
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 8..=12, 1);
    drop(intermediate_shard);
    drop(database);

    let (database, closed_shards) =
        open_database_with_closed_shards(database_options(&storage_backend)).unwrap();
    assert_eq!(closed_shards, [shard_index]);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 9);
}

#[test]
fn leaf_shard_keeps_its_intermediate_shard_open() {
    // The intermediate shard stays open while its leaf shard is, even without handles of its own.
    // Once both are closed, they are opened again with the blocks they wrote.
    let storage_backend = storage_backend_with_room_for(1, 1);
    let database = open_database(&storage_backend);
    let intermediate_shard_index = shard(1);
    let leaf_shard_index = shard(1025);
    let intermediate_shard = open_intermediate_shard(&database, intermediate_shard_index).unwrap();
    let leaf_shard = open_leaf_shard(&intermediate_shard, leaf_shard_index).unwrap();
    persist_chain_with(&leaf_shard, 1..=5, |number, parent_root| {
        leaf_shard_block(leaf_shard_index, number, parent_root, 0)
    });
    drop(intermediate_shard);

    assert_matches!(
        open_intermediate_shard(&database, intermediate_shard_index).err(),
        Some(ClientDatabaseError::ShardAlreadyOpen { shard_index })
            if shard_index == intermediate_shard_index
    );

    drop(leaf_shard);
    let intermediate_shard = open_intermediate_shard(&database, intermediate_shard_index).unwrap();
    let leaf_shard = open_leaf_shard(&intermediate_shard, leaf_shard_index).unwrap();
    assert_eq!(best_number(&leaf_shard), 2);
}

#[test]
fn shard_that_is_not_a_child_is_not_opened() {
    // Only intermediate shards are children of the beacon chain. Leaf shard 1026 is a child of
    // intermediate shard 2 rather than 1, shard 1024 is a phantom shard.
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    for shard_index in [0, 1024, 1025] {
        assert_matches!(
            open_intermediate_shard(&database, shard(shard_index)).err(),
            Some(ClientDatabaseError::NotChildShard { shard_index: error_shard_index })
                if error_shard_index == shard(shard_index)
        );
    }

    let intermediate_shard = open_intermediate_shard(&database, shard(1)).unwrap();
    for shard_index in [0, 1, 2, 1024, 1026] {
        assert_matches!(
            open_leaf_shard(&intermediate_shard, shard(shard_index)).err(),
            Some(ClientDatabaseError::NotChildShard { shard_index: error_shard_index })
                if error_shard_index == shard(shard_index)
        );
    }
}

#[test]
fn shard_is_not_opened_while_a_handle_of_it_is_alive() {
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    let intermediate_shard_clone = intermediate_shard.clone();
    drop(intermediate_shard);

    assert_matches!(
        open_intermediate_shard(&database, shard_index).err(),
        Some(ClientDatabaseError::ShardAlreadyOpen { shard_index: error_shard_index })
            if error_shard_index == shard_index
    );

    drop(intermediate_shard_clone);
    open_intermediate_shard(&database, shard_index).unwrap();
}

#[test]
fn shard_that_does_not_fit_is_not_opened() {
    // The storage backend is one page group short of the minimum sizes of the beacon chain and an
    // intermediate shard. The beacon chain claims its minimum size even while it holds fewer page
    // groups.
    let num_beacon_chain_page_groups =
        num_min_page_groups::<OwnedBeaconChainBlock>(PAGE_GROUP_SIZE);
    let num_intermediate_shard_page_groups =
        num_min_page_groups::<OwnedIntermediateShardBlock>(PAGE_GROUP_SIZE);
    let num_page_groups = num_beacon_chain_page_groups + num_intermediate_shard_page_groups - 1;
    let storage_backend =
        MemoryStorageBackend::with_size(num_page_groups * PAGE_GROUP_SIZE.get(), PAGE_GROUP_SIZE);
    let database = open_database(&storage_backend);

    assert_matches!(
        open_intermediate_shard(&database, shard(1)).err(),
        Some(ClientDatabaseError::InsufficientCapacity {
            num_page_groups: error_num_page_groups,
            num_claimed_page_groups,
            num_shard_page_groups,
        }) if error_num_page_groups == num_page_groups
            && num_claimed_page_groups == num_beacon_chain_page_groups
            && num_shard_page_groups == num_intermediate_shard_page_groups
    );
}

#[test]
#[cfg_attr(miri, ignore = "Opening shards is safe code, too slow under Miri")]
fn cancelled_opening_leaves_the_shard_closed() {
    // Opening the shard again is cancelled while it replays the page groups the worker took for
    // it. They go back to the shard, so the next opening replays the blocks the shard wrote.
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=10, 0);
    drop(intermediate_shard);

    storage_backend.hold_reads();
    {
        let mut opening = pin!(
            database.open_intermediate_shard(shard_index, intermediate_shard_options(shard_index))
        );
        let mut context = Context::from_waker(Waker::noop());
        // The first poll sends the request to the worker, the second one waits for a read of the
        // page groups the worker took
        for _ in 0..2 {
            assert!(opening.as_mut().poll(&mut context).is_pending());
            run_workers();
        }
    }
    storage_backend.release_reads();
    run_workers();

    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 7);
}

#[test]
#[cfg_attr(miri, ignore = "Opening shards is safe code, too slow under Miri")]
fn shards_dropped_before_a_restart_are_closed_shards() {
    // There is room for one intermediate shard. Intermediate shard 1 is dropped, and intermediate
    // shard 2 is opened right away, as if the node rotated shards, then dropped too. After a
    // restart, both are closed shards, the one written most recently first, and shard 1 still has
    // its blocks.
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    for shard_index in [shard(1), shard(2)] {
        let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
        persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=10, 0);
    }
    drop(database);

    let (database, closed_shards) =
        open_database_with_closed_shards(database_options(&storage_backend)).unwrap();
    assert_eq!(closed_shards, [shard(2), shard(1)]);
    let intermediate_shard = open_intermediate_shard(&database, shard(1)).unwrap();
    assert_eq!(best_number(&intermediate_shard), 7);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn closed_shard_falls_back_to_an_older_temporary_page_group_header_after_a_lost_write() {
    // Intermediate shard 1 archives its blocks with segment headers 0 to 47, so its base block
    // moves about once per page group. The write of block 31, the first block in page group 9, is
    // lost while later writes reach the pages. The newest temporary page group header, in page
    // group 10, records that the temporary log starts in page group 8. That log ends in front of
    // block 31 and doesn't reach page group 10. After a restart, opening the shard falls back to
    // the temporary page group header of page group 9, whose temporary log starts in page group 7.
    // So the shard continues after block 30 with its permanent log.
    let page_group_size = NonZeroU32::new(8).unwrap();
    let num_page_groups = num_min_page_groups::<OwnedBeaconChainBlock>(page_group_size)
        + num_min_page_groups::<OwnedIntermediateShardBlock>(page_group_size);
    let storage_backend =
        MemoryStorageBackend::with_size(num_page_groups * page_group_size.get(), page_group_size);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    let segment_headers = (0..=47).map(segment_header).collect();
    block_on(intermediate_shard.persist_segment_headers(segment_headers)).unwrap();
    // Persisting block 34 writes block 31
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=33, 0);
    let num_writes_before = storage_backend.writes().len();
    storage_backend.fail_write(0, Fault::Tear { num_pages: 0 });
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 34..=40, 0);
    let writes = storage_backend.writes().split_off(num_writes_before);
    // Block 31 follows the page group header of page group 9, which takes two pages together with
    // the storage item written again when the base block moved
    assert_eq!(writes[0], (9 * page_group_size.get() + 2, 1));
    assert!(writes.contains(&(10 * page_group_size.get(), 2)));
    drop(intermediate_shard);
    drop(database);

    let (database, closed_shards) =
        open_database_with_closed_shards(database_options(&storage_backend)).unwrap();
    assert_eq!(closed_shards, [shard_index]);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 30);
    assert_eq!(
        intermediate_shard.get_segment_header(LocalSegmentIndex::from(0)),
        Some(segment_header(0))
    );
    assert_eq!(
        intermediate_shard.last_segment_header(),
        Some(segment_header(47))
    );
}

#[test]
#[cfg_attr(miri, ignore = "Admission is safe code, too slow under Miri")]
fn shard_claims_the_page_groups_of_its_logs_beyond_its_minimum_size() {
    // Nothing is archived without segments, so intermediate shard 1 keeps all blocks it wrote, and
    // its logs grow past its minimum size. There is room for the beacon chain and two intermediate
    // shards of the minimum size. Once shard 1 is closed and shard 2 is open, the page groups of
    // the closed logs of shard 1 don't fit. Once shard 2 is closed, shard 1 is opened again, and
    // shard 2 doesn't fit next to the page groups shard 1 holds.
    let page_group_size = NonZeroU32::new(16).unwrap();
    let num_beacon_chain_page_groups =
        num_min_page_groups::<OwnedBeaconChainBlock>(page_group_size);
    let num_intermediate_shard_page_groups =
        num_min_page_groups::<OwnedIntermediateShardBlock>(page_group_size);
    let num_page_groups = num_beacon_chain_page_groups + 2 * num_intermediate_shard_page_groups;
    let storage_backend =
        MemoryStorageBackend::with_size(num_page_groups * page_group_size.get(), page_group_size);
    let database = open_database(&storage_backend);
    let intermediate_shard = open_intermediate_shard(&database, shard(1)).unwrap();
    persist_intermediate_shard_chain(&intermediate_shard, shard(1), 1..=105, 0);
    drop(intermediate_shard);
    let intermediate_shard_2 = open_intermediate_shard(&database, shard(2)).unwrap();

    let Some(ClientDatabaseError::InsufficientCapacity {
        num_page_groups: error_num_page_groups,
        num_claimed_page_groups,
        num_shard_page_groups: num_closed_page_groups,
    }) = open_intermediate_shard(&database, shard(1)).err()
    else {
        panic!("Shard 1 must not fit");
    };
    assert_eq!(error_num_page_groups, num_page_groups);
    assert_eq!(
        num_claimed_page_groups,
        num_beacon_chain_page_groups + num_intermediate_shard_page_groups
    );
    assert!(num_closed_page_groups > num_intermediate_shard_page_groups);

    drop(intermediate_shard_2);
    let intermediate_shard = open_intermediate_shard(&database, shard(1)).unwrap();
    assert_eq!(best_number(&intermediate_shard), 102);
    assert_matches!(
        open_intermediate_shard(&database, shard(2)).err(),
        Some(ClientDatabaseError::InsufficientCapacity {
            num_page_groups: error_num_page_groups,
            num_claimed_page_groups,
            num_shard_page_groups,
        }) if error_num_page_groups == num_page_groups
            && num_claimed_page_groups == num_beacon_chain_page_groups + num_closed_page_groups
            && num_shard_page_groups == num_intermediate_shard_page_groups
    );
}

#[test]
#[cfg_attr(miri, ignore = "Opening shards is safe code, too slow under Miri")]
fn shard_without_logs_to_replay_starts_them_in_the_page_groups_taken_for_it() {
    // Intermediate shard 1 starts its permanent log in page group 2 and its temporary log in page
    // group 3, and writes blocks 1 and 2. The page group header of page group 2 is corrupted after
    // the shard is closed, so its temporary log can't start anywhere. Opening the shard again
    // starts at genesis. Its permanent log starts in page group 3 and its temporary log in page
    // group 2, both taken for it, rather than in page group 4, the first plain free page group.
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=5, 0);
    drop(intermediate_shard);
    storage_backend.flip_byte(2 * PAGE_GROUP_SIZE.get(), 0);

    let num_writes_before = storage_backend.writes().len();
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    run_workers();
    assert_eq!(best_number(&intermediate_shard), 0);
    assert_eq!(
        storage_backend.writes()[num_writes_before..],
        [(3 * PAGE_GROUP_SIZE.get(), 1)]
    );

    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=5, 1);
    drop(intermediate_shard);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 2);
}

#[test]
#[cfg_attr(miri, ignore = "Opening shards is safe code, too slow under Miri")]
fn failed_replay_leaves_the_shard_closed() {
    // Replay of the page groups the worker took for intermediate shard 1 fails to read them. They
    // go back to the shard, so the next opening replays the blocks the shard wrote.
    let storage_backend = storage_backend_with_room_for(1, 0);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=10, 0);
    drop(intermediate_shard);

    // The worker doesn't read, so the first read is the one of replay
    storage_backend.fail_read(0, Fault::Error);
    assert_matches!(
        open_intermediate_shard(&database, shard_index).err(),
        Some(ClientDatabaseError::ReadError { error: _ })
    );

    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 7);
}

#[test]
#[cfg_attr(miri, ignore = "Opening shards is safe code, too slow under Miri")]
fn write_left_in_the_channel_of_a_dropped_shard_is_written_before_another_shard_opens() {
    // Intermediate shard 1 persists blocks 1 to 10. The last persist sends block 7 to the worker,
    // but the worker doesn't run before the shard is dropped. Opening intermediate shard 2 writes
    // block 7 before it closes shard 1. So the next opening of shard 1 replays it.
    let storage_backend = storage_backend_with_room_for(2, 0);
    let database = open_database(&storage_backend);
    let shard_index = shard(1);
    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    persist_intermediate_shard_chain(&intermediate_shard, shard_index, 1..=9, 0);
    let block = intermediate_shard_block(shard_index, 10, intermediate_shard.best_root(), 0);
    let mut context = Context::from_waker(Waker::noop());
    {
        let mut persisting = pin!(intermediate_shard.persist_block(
            block,
            BlockDetails {
                mmr_with_block: Arc::new(BlockMerkleMountainRange::new()),
                system_contract_states: [].into_iter().collect(),
            },
        ));
        assert!(persisting.as_mut().poll(&mut context).is_pending());
    }
    drop(intermediate_shard);

    // The request to open shard 2 is sent before the worker runs. After the last task of shard 1,
    // the worker polls the beacon chain first, since instances take turns. So the worker settles
    // shard 1 while opening shard 2.
    let mut opening =
        pin!(database.open_intermediate_shard(shard(2), intermediate_shard_options(shard(2))));
    assert!(opening.as_mut().poll(&mut context).is_pending());
    block_on(opening).unwrap();

    let intermediate_shard = open_intermediate_shard(&database, shard_index).unwrap();
    assert_eq!(best_number(&intermediate_shard), 7);
}
