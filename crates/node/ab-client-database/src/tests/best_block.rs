//! Setting the best block to a lower one with [`ChainInfoWrite::set_best_block()`]

use crate::test_utils::{
    Database, MemoryStorageBackend, block_confirmation_depth, block_on, highest_persisted_number,
    open_database, persist_block, persist_chain, reopen,
};
use crate::tests::{assert_best_chain, assert_consistent, is_fork_tip};
use ab_client_api::{ChainInfo, ChainInfoWrite, PersistBlockError, SetBestBlockError};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use cast_as::CastFrom;
use std::assert_matches;

/// Make the block with `block_root` the best one
fn set_best_block(database: &Database, block_root: &BlockRoot) -> Result<(), SetBestBlockError> {
    block_on(database.set_best_block(block_root))
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn best_chain_continues_from_lower_block() {
    // genesis - c1 .. c6 -+- c7 .. c10
    //                     \- b7 .. b12 (best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=10, 0));

    set_best_block(&database, &chain[6]).unwrap();

    let old_blocks = chain.split_off(7);
    assert_best_chain(&database, &chain);
    // Block details of the best block are still in memory for the next block
    assert_eq!(*database.best_header_with_details().0.root(), chain[6]);
    // Blocks above the best block are still known
    for block_root in &old_blocks {
        assert!(database.header_with_details(block_root).is_some());
    }
    assert_matches!(
        persist_block(&database, 7, chain[6], 0),
        Err(PersistBlockError::AlreadyKnown)
    );

    // Each block that is higher than the best one is the new best block, also below `c10`
    for number in 7..=12 {
        chain.push(persist_block(&database, number, *chain.last().unwrap(), 1).unwrap());
        assert_best_chain(&database, &chain);
    }
    assert_consistent(&database, 12);

    let database = reopen(database, &storage_backend);
    let persisted_best_number = highest_persisted_number(&database, 12);
    assert_consistent(&database, persisted_best_number);
    chain.truncate(usize::cast_from(persisted_best_number + 1));
    assert_best_chain(&database, &chain);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn best_chain_can_switch_back() {
    // genesis - c1 .. c7 -+- c8 .. c10 - c11 (best block)
    //                     \- b8 - b9
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=10, 0));
    set_best_block(&database, &chain[7]).unwrap();
    let fork_chain = persist_chain(&database, chain[7], 8..=9, 1);
    assert_eq!(database.best_root(), fork_chain[1]);

    // Any block higher than `b9` becomes the best one, no matter how much higher
    chain.push(persist_block(&database, 11, chain[10], 0).unwrap());
    assert_best_chain(&database, &chain);
    assert_consistent(&database, 11);
    assert!(is_fork_tip(&database, &fork_chain[1]));

    // Explicitly, without a new block
    set_best_block(&database, &fork_chain[1]).unwrap();
    assert_eq!(database.best_root(), fork_chain[1]);
    set_best_block(&database, &chain[11]).unwrap();
    assert_best_chain(&database, &chain);
    assert_consistent(&database, 11);

    chain.extend(persist_chain(&database, chain[11], 12..=13, 0));
    let database = reopen(database, &storage_backend);
    let persisted_best_number = highest_persisted_number(&database, 13);
    assert_consistent(&database, persisted_best_number);
    assert_best_chain(
        &database,
        &chain[..=usize::cast_from(persisted_best_number)],
    );
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn final_blocks_stay_final_with_lower_best_block() {
    // genesis - c1 .. c6 -+- c7 .. c10
    //                     \- b7 .. b11 (best block)
    //
    // `c6` is at block offset `block_confirmation_depth - 1` from `c10`, so it is final, and it is
    // the lowest block that can become the best one
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=10, 0));
    assert_eq!(block_confirmation_depth(&database), 5);

    let assert_final = |chain: &[BlockRoot]| {
        assert_matches!(
            set_best_block(&database, &chain[5]),
            Err(SetBestBlockError::OutsideAcceptableRange)
        );
        assert_matches!(
            persist_block(&database, 6, chain[5], 2),
            Err(PersistBlockError::OutsideAcceptableRange)
        );
        assert_best_chain(&database, chain);
    };
    assert_final(&chain);
    set_best_block(&database, &chain[6]).unwrap();
    chain.truncate(7);
    assert_final(&chain);
    for number in 7..=10 {
        chain.push(persist_block(&database, number, *chain.last().unwrap(), 1).unwrap());
        assert_final(&chain);
    }

    // `b11` is higher than any block before, so now `b7` is final too
    chain.push(persist_block(&database, 11, chain[10], 1).unwrap());
    assert_consistent(&database, 11);
    assert_matches!(
        set_best_block(&database, &chain[6]),
        Err(SetBestBlockError::OutsideAcceptableRange)
    );
    set_best_block(&database, &chain[7]).unwrap();
    assert_best_chain(&database, &chain[..=7]);
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn unknown_block_can_not_be_best() {
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);

    assert_matches!(
        set_best_block(&database, &BlockRoot::default()),
        Err(SetBestBlockError::UnknownBlockRoot)
    );
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn first_block_is_not_replaced_after_it_became_best_again() {
    // genesis (best block) - c1
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let genesis_root = database.best_root();
    let c1 = persist_block(&database, 1, genesis_root, 0).unwrap();
    set_best_block(&database, &genesis_root).unwrap();

    // Only a fresh database accepts a block without its parent
    assert_matches!(
        persist_block(&database, 5, BlockRoot::default(), 0),
        Err(PersistBlockError::MissingParent)
    );
    let b1 = persist_block(&database, 1, genesis_root, 1).unwrap();
    assert_best_chain(&database, &[genesis_root, b1]);
    assert!(is_fork_tip(&database, &c1));
}

#[test]
#[cfg_attr(miri, ignore = "Fork logic is safe code, too slow under Miri")]
fn blocks_above_best_block_are_not_treated_as_best_chain() {
    // genesis - c1 -+- c2 .. c4
    //               \- b2 - b3 (best block)
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let mut chain = vec![database.best_root()];
    chain.extend(persist_chain(&database, chain[0], 1..=4, 0));
    let fork_chain = persist_chain(&database, chain[1], 2..=3, 1);
    set_best_block(&database, &fork_chain[1]).unwrap();
    assert_best_chain(
        &database,
        &[chain[0], chain[1], fork_chain[0], fork_chain[1]],
    );

    // `c4` is the only block at its height, but not on the best chain
    for (number, block_root) in (0..).zip(&chain) {
        let header = database.ancestor_header(BlockNumber::from(number), &chain[4]);
        assert_eq!(*header.unwrap().root(), *block_root);
    }

    // `c2` is only a fork tip while it is the best block
    set_best_block(&database, &chain[2]).unwrap();
    assert!(is_fork_tip(&database, &chain[2]));
    set_best_block(&database, &chain[4]).unwrap();
    assert!(!is_fork_tip(&database, &chain[2]));
    assert_best_chain(&database, &chain);
    assert_consistent(&database, 4);
}

#[test]
#[cfg_attr(miri, ignore = "Reopening is safe code, too slow under Miri")]
fn fork_tip_headers_are_blocks_without_descendants() {
    // genesis - c1 .. c5 -+- c6 -+- c7 .. c10 (`c8 .. c10` are not written)
    //                     |      \- b7
    //                     \- a6
    let storage_backend = MemoryStorageBackend::new();
    let database = open_database(&storage_backend);
    let fork_tips = |database: &Database| {
        database
            .fork_tip_headers()
            .iter()
            .map(|header| *header.root())
            .collect::<Vec<_>>()
    };
    let genesis_root = database.best_root();
    assert_eq!(fork_tips(&database), [genesis_root]);

    let mut chain = vec![genesis_root];
    chain.extend(persist_chain(&database, chain[0], 1..=8, 0));
    let a6 = persist_block(&database, 6, chain[5], 1).unwrap();
    let b7 = persist_block(&database, 7, chain[6], 2).unwrap();
    assert_eq!(fork_tips(&database), [chain[8], b7, a6]);

    // The best block is not a fork tip while it has descendants
    set_best_block(&database, &chain[6]).unwrap();
    assert_eq!(fork_tips(&database), [chain[8], b7, a6]);

    // `a6` can't become a part of the best chain anymore
    persist_chain(&database, chain[8], 9..=10, 0);
    assert_eq!(fork_tips(&database), [database.best_root(), b7]);

    // `b7` is written along with `c7`
    let database = reopen(database, &storage_backend);
    assert_eq!(fork_tips(&database), [chain[7], b7]);
}
