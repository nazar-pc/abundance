use crate::BlockVerificationError;
use crate::shared::{
    BlockSlots, check_block_size, check_child_shard_proof_of_time, check_header_prefix,
    check_own_segments, derive_block_slots, is_below_archiving_point,
};
use ab_client_proof_of_time::PotNextSlotInput;
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::body::{IntermediateShardBlockInfo, OwnSegments};
use ab_core_primitives::block::header::owned::OwnedBeaconChainHeader;
use ab_core_primitives::block::header::{
    BlockHeaderConsensusInfo, BlockHeaderFixedConsensusParameters, BlockHeaderPotParametersChange,
    BlockHeaderPrefix, BlockHeaderResult, BlockHeaderSeal, BlockHeaderWotsPlusCSeal,
    OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{
    BeaconChainBlock, BlockNumber, BlockRoot, BlockTimestamp, GenericBlock,
};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, PotParametersChange, SlotNumber};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, LastArchivedBlock, LocalSegmentIndex, SegmentHeader, SegmentRoot,
};
use ab_core_primitives::shard::{NumShards, ShardIndex};
use ab_core_primitives::solutions::{Solution, SolutionRange};
use core::num::{NonZeroU16, NonZeroU32};
use core::{assert_matches, iter};

const BLOCK_AUTHORING_DELAY: u64 = 4;
const PARENT_BLOCK_MMR_ROOT: Blake3Hash = Blake3Hash::new([1; _]);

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

#[test]
fn below_archiving_point_matches_fork_pruning_block_offset() {
    for block_confirmation_depth in [2, 5, 100] {
        let best_number = 1_000;
        let is_below = |block_offset| {
            is_below_archiving_point(
                BlockNumber::from(best_number - block_offset),
                BlockNumber::from(best_number),
                BlockNumber::from(block_confirmation_depth),
            )
        };

        // The next best block and forks down to block offset `block_confirmation_depth - 2`
        assert!(
            !is_below_archiving_point(
                BlockNumber::from(best_number + 1),
                BlockNumber::from(best_number),
                BlockNumber::from(block_confirmation_depth),
            ),
            "{block_confirmation_depth}"
        );
        assert!(!is_below(0), "{block_confirmation_depth}");
        assert!(
            !is_below(block_confirmation_depth - 2),
            "{block_confirmation_depth}"
        );
        // Block offset `block_confirmation_depth - 1` and deeper
        assert!(
            is_below(block_confirmation_depth - 1),
            "{block_confirmation_depth}"
        );
        assert!(
            is_below(block_confirmation_depth),
            "{block_confirmation_depth}"
        );
    }
}

#[test]
fn below_archiving_point_does_not_overflow() {
    for block_confirmation_depth in [2, 5, 100] {
        for block_number in [BlockNumber::MAX - BlockNumber::ONE, BlockNumber::MAX] {
            assert!(
                !is_below_archiving_point(
                    block_number,
                    BlockNumber::from(1_000),
                    BlockNumber::from(block_confirmation_depth),
                ),
                "{block_confirmation_depth} {block_number}"
            );
        }
    }
}

/// Header prefixes of a block of an intermediate shard and its child block
fn header_prefixes() -> (BlockHeaderPrefix, BlockHeaderPrefix) {
    let parent_header_prefix = BlockHeaderPrefix {
        number: BlockNumber::from(10),
        shard_index: ShardIndex::new(1).unwrap(),
        padding_0: [0; _],
        timestamp: BlockTimestamp::from_millis(1_000),
        parent_root: BlockRoot::default(),
        mmr_root: Blake3Hash::default(),
    };
    let header_prefix = BlockHeaderPrefix {
        number: BlockNumber::from(11),
        timestamp: BlockTimestamp::from_millis(1_001),
        mmr_root: PARENT_BLOCK_MMR_ROOT,
        ..parent_header_prefix
    };

    (parent_header_prefix, header_prefix)
}

#[test]
fn header_prefix_continues_parent() {
    let (parent_header_prefix, valid) = header_prefixes();
    let check = |header_prefix: &BlockHeaderPrefix| {
        check_header_prefix(
            &parent_header_prefix,
            &PARENT_BLOCK_MMR_ROOT,
            header_prefix,
            BlockTimestamp::default(),
        )
    };

    check(&valid).unwrap();

    let invalid_header_prefixes = [
        BlockHeaderPrefix {
            number: BlockNumber::from(10),
            ..valid
        },
        BlockHeaderPrefix {
            number: BlockNumber::from(12),
            ..valid
        },
        BlockHeaderPrefix {
            shard_index: ShardIndex::new(2).unwrap(),
            ..valid
        },
        BlockHeaderPrefix {
            timestamp: parent_header_prefix.timestamp,
            ..valid
        },
        BlockHeaderPrefix {
            mmr_root: Blake3Hash::default(),
            ..valid
        },
    ];
    for header_prefix in invalid_header_prefixes {
        assert_matches!(
            check(&header_prefix),
            Err(BlockVerificationError::InvalidHeaderPrefix),
            "{header_prefix:?}"
        );
    }
}

#[test]
fn timestamp_too_far_in_the_future() {
    let (parent_header_prefix, header_prefix) = header_prefixes();
    let header_prefix = BlockHeaderPrefix {
        timestamp: BlockTimestamp::from_millis(u64::MAX),
        ..header_prefix
    };
    let check = |max_block_timestamp_drift| {
        check_header_prefix(
            &parent_header_prefix,
            &PARENT_BLOCK_MMR_ROOT,
            &header_prefix,
            BlockTimestamp::from_millis(max_block_timestamp_drift),
        )
    };

    check(u64::MAX).unwrap();
    assert_matches!(
        check(30_000),
        Err(BlockVerificationError::TimestampTooFarInTheFuture)
    );
}

#[test]
fn own_segments_match_segment_headers() {
    let segment_roots = [SegmentRoot::from([1; _]), SegmentRoot::from([2; _])];
    let segment_headers =
        [(5, segment_roots[0]), (6, segment_roots[1])].map(|(index, root)| SegmentHeader {
            index: LocalSegmentIndex::from(index).into(),
            root,
            prev_segment_header_hash: Blake3Hash::default(),
            last_archived_block: LastArchivedBlock {
                number: BlockNumber::ZERO.into(),
                archived_progress: ArchivedBlockProgress::new_complete(),
            },
        });
    let own_segments = |first_local_segment_index, segment_roots| {
        OwnSegments::new(
            LocalSegmentIndex::from(first_local_segment_index),
            segment_roots,
        )
    };

    check_own_segments(&[], None).unwrap();
    check_own_segments(&segment_headers, own_segments(5, &segment_roots)).unwrap();

    let invalid_own_segments = [
        // Missing and unexpected segments
        (segment_headers.as_slice(), None),
        (&[], own_segments(5, &segment_roots)),
        (&segment_headers, own_segments(5, &segment_roots[..1])),
        (&segment_headers[..1], own_segments(5, &segment_roots)),
        // Different local segment index or root
        (&segment_headers, own_segments(6, &segment_roots)),
        (&segment_headers[..1], own_segments(5, &segment_roots[1..])),
    ];
    for (expected_segment_headers, own_segments) in invalid_own_segments {
        assert!(
            check_own_segments(expected_segment_headers, own_segments).is_err(),
            "{expected_segment_headers:?} {own_segments:?}"
        );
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
    .with_seal(BlockHeaderSeal::WotsPlusC(
        &BlockHeaderWotsPlusCSeal::default(),
    ))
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

#[test]
#[cfg_attr(miri, ignore = "Proving is too slow under Miri")]
fn child_shard_proof_of_time_includes_entropy_injection_before_future_slot() {
    // Slot          10   11   12   13   14   15   16
    // Beacon chain  last
    // Shard block             slot                future slot
    // Entropy                      injected
    const LAST_BEACON_CHAIN_SLOT: u64 = 10;
    const SHARD_BLOCK_SLOT: u64 = 12;
    let slot_iterations = NonZeroU32::new(16).unwrap();
    let pot_parameters_change = PotParametersChange {
        slot: SlotNumber::from(13),
        slot_iterations: NonZeroU32::new(32).unwrap(),
        entropy: Blake3Hash::new([1; _]),
    };
    let last_proof_of_time = PotOutput::from([10; _]);

    // Proof of time at the slot and at the future slot of the shard block, which `pot_verifier`
    // knows afterward
    let prove = |pot_verifier: &PotVerifier, pot_parameters_change: Option<PotParametersChange>| {
        let mut pot_input = PotNextSlotInput::derive(
            slot_iterations,
            SlotNumber::from(LAST_BEACON_CHAIN_SLOT),
            last_proof_of_time,
            &pot_parameters_change,
        );
        let outputs = iter::repeat_with(|| {
            let output = pot_verifier
                .get_checkpoints(pot_input.slot_iterations, pot_input.seed)
                .unwrap()
                .output();
            pot_input = PotNextSlotInput::derive(
                pot_input.slot_iterations,
                pot_input.slot,
                output,
                &pot_parameters_change,
            );
            output
        })
        .take(6)
        .collect::<Vec<_>>();

        (outputs[1], outputs[5])
    };
    let pot_verifier = PotVerifier::new(100);
    let (proof_of_time, future_proof_of_time) = prove(&pot_verifier, Some(pot_parameters_change));
    let (same_proof_of_time, other_future_proof_of_time) = prove(&pot_verifier, None);
    assert_eq!(proof_of_time, same_proof_of_time);
    assert_ne!(future_proof_of_time, other_future_proof_of_time);

    let last_beacon_chain_header = OwnedBeaconChainHeader::from_parts(
        &BlockHeaderPrefix {
            number: BlockNumber::ONE,
            shard_index: ShardIndex::BEACON_CHAIN,
            padding_0: [0; _],
            timestamp: BlockTimestamp::default(),
            parent_root: BlockRoot::default(),
            mmr_root: Blake3Hash::default(),
        },
        &BlockHeaderResult {
            body_root: Blake3Hash::default(),
            state_root: Blake3Hash::default(),
        },
        &BlockHeaderConsensusInfo {
            slot: SlotNumber::from(LAST_BEACON_CHAIN_SLOT),
            proof_of_time: last_proof_of_time,
            future_proof_of_time: PotOutput::default(),
            solution: Solution::genesis_solution(),
        },
        &Blake3Hash::default(),
        &OwnedBlockHeaderConsensusParameters {
            fixed_parameters: BlockHeaderFixedConsensusParameters {
                solution_range: SolutionRange::MAX,
                slot_iterations,
                num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
            },
            super_segment_root: None,
            next_solution_range: None,
            pot_parameters_change: Some(BlockHeaderPotParametersChange::from(
                pot_parameters_change,
            )),
        },
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::WotsPlusC(
        &BlockHeaderWotsPlusCSeal::default(),
    ));
    let check = |pot_verifier: &PotVerifier, future_proof_of_time: PotOutput| {
        check_child_shard_proof_of_time(
            pot_verifier,
            SlotNumber::from(BLOCK_AUTHORING_DELAY),
            last_beacon_chain_header.header(),
            SlotNumber::from(SHARD_BLOCK_SLOT),
            proof_of_time,
            future_proof_of_time,
        )
    };

    assert_matches!(check(&pot_verifier, future_proof_of_time), Ok(()));
    // Valid proofs without the entropy are not a part of the proof of time chain
    assert_matches!(
        check(&pot_verifier, other_future_proof_of_time),
        Err(BlockVerificationError::InvalidProofOfTime)
    );
    // Nothing is computed if proofs are not known yet
    assert_matches!(
        check(&PotVerifier::new(100), future_proof_of_time),
        Err(BlockVerificationError::UnknownProofOfTime)
    );
}
