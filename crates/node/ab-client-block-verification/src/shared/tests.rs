use crate::BlockVerificationError;
use crate::shared::{BlockSlots, check_block_size, derive_block_slots};
use ab_core_primitives::block::body::IntermediateShardBlockInfo;
use ab_core_primitives::block::header::{
    BlockHeaderConsensusInfo, BlockHeaderEd25519Seal, BlockHeaderFixedConsensusParameters,
    BlockHeaderPrefix, BlockHeaderSeal, OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{
    BeaconChainBlock, BlockNumber, BlockRoot, BlockTimestamp, GenericBlock,
};
use ab_core_primitives::ed25519::{Ed25519PublicKey, Ed25519Signature};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, SlotNumber};
use ab_core_primitives::shard::{NumShards, ShardIndex};
use ab_core_primitives::solutions::{Solution, SolutionRange};
use core::iter;
use core::num::{NonZeroU16, NonZeroU32};

const BLOCK_AUTHORING_DELAY: u64 = 4;

fn assert_invalid_slot(parent_slot: u64, slot: u64) {
    let result = derive_block_slots(
        SlotNumber::from(BLOCK_AUTHORING_DELAY),
        SlotNumber::from(parent_slot),
        SlotNumber::from(slot),
    );
    let Err(BlockVerificationError::InvalidSlot {
        slot: error_slot,
        parent_slot: error_parent_slot,
    }) = result
    else {
        panic!("{parent_slot} {slot}: {result:?}");
    };
    assert_eq!(
        (error_slot, error_parent_slot),
        (SlotNumber::from(slot), SlotNumber::from(parent_slot)),
        "{parent_slot} {slot}"
    );
}

#[test]
fn slot_above_parent_slot() {
    // Parent block's future slot is its slot plus the delay, except for the genesis block
    let cases = [(5, 6, 9), (5, 100, 9), (0, 1, 0), (0, 100, 0)];
    for (parent_slot, slot, parent_future_slot) in cases {
        assert_eq!(
            derive_block_slots(
                SlotNumber::from(BLOCK_AUTHORING_DELAY),
                SlotNumber::from(parent_slot),
                SlotNumber::from(slot),
            )
            .unwrap(),
            BlockSlots {
                future_slot: SlotNumber::from(slot + BLOCK_AUTHORING_DELAY),
                parent_future_slot: SlotNumber::from(parent_future_slot),
                slots_between_blocks: SlotNumber::from(slot - parent_slot),
            },
            "{parent_slot} {slot}"
        );
    }
}

#[test]
fn slot_not_above_parent_slot() {
    for (parent_slot, slot) in [(0, 0), (5, 5), (5, 4), (u64::MAX, 0), (u64::MAX, u64::MAX)] {
        assert_invalid_slot(parent_slot, slot);
    }
}

#[test]
fn future_slot_overflow() {
    // The largest slot accepted
    let slot = u64::MAX - BLOCK_AUTHORING_DELAY;
    let cases = [(0, 0), (slot - 1, slot - 1 + BLOCK_AUTHORING_DELAY)];
    for (parent_slot, parent_future_slot) in cases {
        assert_eq!(
            derive_block_slots(
                SlotNumber::from(BLOCK_AUTHORING_DELAY),
                SlotNumber::from(parent_slot),
                SlotNumber::from(slot),
            )
            .unwrap(),
            BlockSlots {
                future_slot: SlotNumber::MAX,
                parent_future_slot: SlotNumber::from(parent_future_slot),
                slots_between_blocks: SlotNumber::from(slot - parent_slot),
            },
            "{parent_slot}"
        );
    }

    // The smallest slot rejected and above
    for parent_slot in [0, 10, u64::MAX - BLOCK_AUTHORING_DELAY] {
        for slot in [u64::MAX - BLOCK_AUTHORING_DELAY + 1, u64::MAX] {
            assert_invalid_slot(parent_slot, slot);
        }
    }
}

/// The smallest beacon chain block
fn beacon_chain_block() -> OwnedBeaconChainBlock {
    OwnedBeaconChainBlock::init(
        iter::empty(),
        iter::empty::<IntermediateShardBlockInfo<'_>>(),
        &[],
    )
    .unwrap()
    .with_header(
        &BlockHeaderPrefix {
            number: BlockNumber::ZERO,
            shard_index: ShardIndex::BEACON_CHAIN,
            padding_0: [0; _],
            timestamp: BlockTimestamp::default(),
            parent_root: BlockRoot::default(),
            mmr_root: Blake3Hash::default(),
        },
        Blake3Hash::default(),
        &BlockHeaderConsensusInfo {
            slot: SlotNumber::ZERO,
            proof_of_time: PotOutput::default(),
            future_proof_of_time: PotOutput::default(),
            // Its public key hash is that of the seal below
            solution: Solution::genesis_solution(),
        },
        &OwnedBlockHeaderConsensusParameters {
            fixed_parameters: BlockHeaderFixedConsensusParameters {
                solution_range: SolutionRange::MAX,
                slot_iterations: NonZeroU32::MIN,
                num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
            },
            super_segment_root: None,
            next_solution_range: None,
            pot_parameters_change: None,
        },
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::Ed25519(&BlockHeaderEd25519Seal {
        public_key: Ed25519PublicKey::default(),
        signature: Ed25519Signature::default(),
    }))
    .unwrap()
}

#[test]
fn block_size_up_to_max_block_size() {
    let block = beacon_chain_block();
    let size = block.size();
    assert_eq!(size, BeaconChainBlock::MIN_SIZE);

    check_block_size(&block, size).unwrap();
    check_block_size(&block, size + 1).unwrap();

    let result = check_block_size(&block, size - 1);
    let Err(BlockVerificationError::BlockTooLarge {
        size: error_size,
        max_block_size,
    }) = result
    else {
        panic!("{result:?}");
    };
    assert_eq!((error_size, max_block_size), (size, size - 1));
}
