use crate::child_shard_blocks::{
    BeaconChainReferenceError, create_first_intermediate_shard_block,
    find_referenced_beacon_chain_block,
};
use crate::test_utils::{MockBeaconChain, beacon_chain_header, consensus_constants};
use ab_client_api::ChainInfo;
use ab_core_primitives::block::header::BlockHeaderBeaconChainReference;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::pot::{PotOutput, SlotNumber};
use ab_core_primitives::shard::ShardIndex;
use core::assert_matches;

/// Slots of blocks of [`beacon_chain()`], the block number is the position in the list
const SLOTS: [u64; 12] = [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110];

/// Beacon chain with blocks at [`SLOTS`] and roots of all its blocks
fn beacon_chain() -> (MockBeaconChain, Vec<BlockRoot>) {
    let mut chain = MockBeaconChain::new();
    let mut block_roots = vec![chain.best_root()];
    for slot in &SLOTS[1..] {
        let parent_root = *block_roots.last().unwrap();
        block_roots.push(chain.add_block_at_slot(parent_root, SlotNumber::from(*slot), Vec::new()));
    }

    (chain, block_roots)
}

fn reference(number: u64, root: BlockRoot) -> BlockHeaderBeaconChainReference {
    BlockHeaderBeaconChainReference {
        number: BlockNumber::from(number),
        root,
    }
}

#[test]
fn only_blocks_at_allowed_depths_can_be_referenced() {
    let (chain, block_roots) = beacon_chain();
    // Number of the last block before the slot of a shard block at `slot` that references the
    // block with `number`
    let find = |number: u8, slot: u64| {
        let block_root = block_roots[usize::from(number)];
        let referenced_block = find_referenced_beacon_chain_block(
            &consensus_constants(),
            &chain,
            block_roots.last().unwrap(),
            &reference(0, block_roots[0]),
            &reference(u64::from(number), block_root),
            SlotNumber::from(slot),
        )?;
        assert_eq!(
            *referenced_block.referenced_beacon_chain_header.root(),
            block_root
        );

        Ok(u64::from(
            referenced_block
                .last_beacon_chain_header
                .header()
                .prefix
                .number,
        ))
    };
    let too_recent = |number: u64, depth: u64| {
        Err(BeaconChainReferenceError::TooRecent {
            number: BlockNumber::from(number),
            depth: BlockNumber::from(depth),
        })
    };

    // Block 10 at slot 100 is the last one before slot 105, so blocks 2 to 8 are at depths 8 to 2
    assert_eq!(
        find(1, 105),
        Err(BeaconChainReferenceError::TooOld {
            number: BlockNumber::ONE,
            max_depth: BlockNumber::from(8),
        })
    );
    assert_eq!(find(2, 105), Ok(10));
    assert_eq!(find(8, 105), Ok(10));
    assert_eq!(find(9, 105), too_recent(9, 1));
    assert_eq!(find(10, 105), too_recent(10, 0));
    assert_eq!(find(11, 105), too_recent(11, 0));

    // A block at the same slot as the shard block doesn't count
    assert_eq!(find(8, 100), too_recent(8, 1));
    assert_eq!(find(1, 100), Ok(9));
    assert_eq!(find(8, 101), Ok(10));

    // Blocks that the node doesn't have yet don't count, block 11 is the last one it has
    assert_eq!(find(9, 1000), Ok(11));
    assert_eq!(find(10, 1000), too_recent(10, 1));

    // The first shard block has to wait until the genesis block can be referenced
    assert_eq!(find(0, 20), too_recent(0, 1));
    assert_eq!(find(0, 21), Ok(2));
}

#[test]
fn referenced_block_must_be_on_the_best_chain() {
    // 0 - .. - 5 -+- 6 - .. - 11
    //             \- a6 - a7 - a8
    let (mut chain, block_roots) = beacon_chain();
    let a6 = chain.add_block_at_slot(block_roots[5], SlotNumber::from(61), Vec::new());
    let a7 = chain.add_block_at_slot(a6, SlotNumber::from(71), Vec::new());
    let a8 = chain.add_block_at_slot(a7, SlotNumber::from(81), Vec::new());
    let find = |best_root: BlockRoot, number: u64, root: BlockRoot| {
        find_referenced_beacon_chain_block(
            &consensus_constants(),
            &chain,
            &best_root,
            &reference(0, block_roots[0]),
            &reference(number, root),
            SlotNumber::from(82),
        )
        .map(|referenced_block| *referenced_block.last_beacon_chain_header.root())
    };
    let not_on_best_chain = |number: u64, root: BlockRoot| {
        Err(BeaconChainReferenceError::NotOnBestChain {
            number: BlockNumber::from(number),
            root,
        })
    };

    assert_eq!(find(block_roots[11], 6, block_roots[6]), Ok(block_roots[8]));
    assert_eq!(find(block_roots[11], 6, a6), not_on_best_chain(6, a6));
    assert_eq!(find(a8, 6, a6), Ok(a8));
    assert_eq!(
        find(a8, 6, block_roots[6]),
        not_on_best_chain(6, block_roots[6])
    );
    // A block that both forks share can be referenced on both
    assert_eq!(find(block_roots[11], 5, block_roots[5]), Ok(block_roots[8]));
    assert_eq!(find(a8, 5, block_roots[5]), Ok(a8));
    // The block number and the block root must be of the same block
    assert_eq!(
        find(a8, 4, block_roots[5]),
        not_on_best_chain(4, block_roots[5])
    );
    // Unknown block
    assert_eq!(
        find(a8, 9, block_roots[9]),
        not_on_best_chain(9, block_roots[9])
    );
}

#[test]
fn block_can_be_valid_on_a_fork_where_its_parent_is_not() {
    // beacon chain: 0 - .. - 5 -+- 6 (slot 60) - 7 (slot 70) - ..
    //                           \- a6 (slot 61) - a7 (slot 80) - a8 (slot 90)
    // shard:        parent (slot 75) - child (slot 95), both reference block 5
    let (mut chain, block_roots) = beacon_chain();
    let a6 = chain.add_block_at_slot(block_roots[5], SlotNumber::from(61), Vec::new());
    let a7 = chain.add_block_at_slot(a6, SlotNumber::from(80), Vec::new());
    let a8 = chain.add_block_at_slot(a7, SlotNumber::from(90), Vec::new());
    let depth = |best_root: BlockRoot, slot: u64| {
        find_referenced_beacon_chain_block(
            &consensus_constants(),
            &chain,
            &best_root,
            &reference(0, block_roots[0]),
            &reference(5, block_roots[5]),
            SlotNumber::from(slot),
        )
        .map(|referenced_block| {
            let last_header = referenced_block.last_beacon_chain_header;
            u64::from(last_header.header().prefix.number) - 5
        })
    };

    assert_eq!(depth(block_roots[11], 75), Ok(2));
    assert_eq!(depth(block_roots[11], 95), Ok(4));

    // Only `a6` is before the slot of the parent
    assert_eq!(
        depth(a8, 75),
        Err(BeaconChainReferenceError::TooRecent {
            number: BlockNumber::from(5),
            depth: BlockNumber::ONE,
        })
    );
    assert_eq!(depth(a8, 95), Ok(3));
}

#[test]
fn referenced_block_must_not_be_older_than_the_one_of_the_parent() {
    let (chain, block_roots) = beacon_chain();
    let find = |parent_number: u8, number: u8| {
        find_referenced_beacon_chain_block(
            &consensus_constants(),
            &chain,
            block_roots.last().unwrap(),
            &reference(
                u64::from(parent_number),
                block_roots[usize::from(parent_number)],
            ),
            &reference(u64::from(number), block_roots[usize::from(number)]),
            SlotNumber::from(105),
        )
        .map(|_referenced_block| ())
    };

    assert_eq!(find(5, 6), Ok(()));
    assert_eq!(find(5, 5), Ok(()));
    assert_eq!(
        find(5, 4),
        Err(BeaconChainReferenceError::OlderThanParentReference {
            number: BlockNumber::from(4),
            parent_number: BlockNumber::from(5),
        })
    );
}

#[test]
fn first_shard_block_follows_from_shard_index_and_beacon_chain_block() {
    let beacon_chain_header = beacon_chain_header(
        BlockNumber::from(7),
        BlockRoot::default(),
        SlotNumber::from(70),
        PotOutput::from([7; _]),
        None,
    );
    let beacon_chain_header = beacon_chain_header.header();
    let shard_index = ShardIndex::new(1).unwrap();

    let block = create_first_intermediate_shard_block(shard_index, beacon_chain_header).unwrap();
    let header = block.header.header();

    assert_eq!(header.prefix.number, BlockNumber::ZERO);
    assert_eq!(header.prefix.shard_index, shard_index);
    assert_eq!(header.consensus_info.slot, SlotNumber::from(70));
    assert_eq!(header.consensus_info.proof_of_time, PotOutput::from([7; _]));
    assert_eq!(
        *header.beacon_chain_reference(),
        reference(7, *beacon_chain_header.root())
    );

    // The same on every node, but different for every shard
    let root = |shard_index: u32| {
        *create_first_intermediate_shard_block(
            ShardIndex::new(shard_index).unwrap(),
            beacon_chain_header,
        )
        .unwrap()
        .header
        .root()
    };
    assert_eq!(root(1), *block.header.root());
    assert_ne!(root(2), *block.header.root());

    // Only for intermediate shards
    assert_matches!(
        create_first_intermediate_shard_block(ShardIndex::BEACON_CHAIN, beacon_chain_header),
        Err(_)
    );
}
