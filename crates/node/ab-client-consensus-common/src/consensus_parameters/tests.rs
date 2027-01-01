use crate::consensus_parameters::{
    DeriveConsensusParametersChainInfo, DeriveConsensusParametersConsensusInfo,
    ShardMembershipEntropySourceChainInfo, SolutionParameters, derive_pot_info,
    derive_solution_parameters, derive_solution_ranges, shard_membership_entropy_source,
};
use crate::test_utils::{MockBeaconChain, beacon_chain_header};
use crate::{ConsensusConstants, PotConsensusConstants};
use ab_client_api::ChainInfo;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::RecordChunk;
use ab_core_primitives::pot::{PotOutput, PotParametersChange, SlotDuration, SlotNumber};
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionRange};
use cast_as::CastFrom;
use std::iter;
use std::num::{NonZeroU8, NonZeroU16, NonZeroU32};

/// Add `num_blocks` blocks on top of `parent_root` and return their roots
fn add_chain(
    chain: &mut MockBeaconChain,
    mut parent_root: BlockRoot,
    num_blocks: usize,
) -> Vec<BlockRoot> {
    iter::repeat_with(|| {
        parent_root = chain.add_block(parent_root, Vec::new());
        parent_root
    })
    .take(num_blocks)
    .collect()
}

#[test]
fn shard_membership_entropy_is_taken_from_own_ancestry() {
    // genesis - c1 .. c3 -+- c4 .. c10 (best block)
    //                     \- a4 .. a9
    //
    // With these shard rotation parameters the entropy source of block numbers 10 and 11 is block
    // number 8, so `a10` on top of `a9` must use `a8` rather than `c8` on the best chain
    let shard_rotation_interval = BlockNumber::from(4);
    let shard_rotation_delay = BlockNumber::from(2);
    let mut chain = MockBeaconChain::new();
    let genesis_root = chain.best_root();
    let canonical_chain = add_chain(&mut chain, genesis_root, 10);
    let fork_chain = add_chain(&mut chain, canonical_chain[2], 6);
    chain.set_best(*canonical_chain.last().unwrap());
    let c8 = canonical_chain[7];
    let c10 = canonical_chain[9];
    let a8 = fork_chain[4];
    let a9 = fork_chain[5];

    let entropy = |block_number, parent_block_root| {
        let shard_rotation_index = ShardRotationIndex::from_block_number(
            BlockNumber::from(block_number),
            shard_rotation_interval,
            shard_rotation_delay,
        );
        assert_eq!(shard_rotation_index, ShardRotationIndex::from(2));

        shard_membership_entropy_source(
            shard_rotation_index,
            parent_block_root,
            shard_rotation_interval,
            &chain,
        )
        .unwrap()
    };

    assert_eq!(
        entropy(10, &a9),
        chain.proof_of_time(&a8).shard_membership_entropy()
    );
    assert_eq!(
        entropy(11, &c10),
        chain.proof_of_time(&c8).shard_membership_entropy()
    );
    assert_ne!(
        chain.proof_of_time(&a8).shard_membership_entropy(),
        chain.proof_of_time(&c8).shard_membership_entropy()
    );
}

#[test]
fn solution_parameters_are_for_child_block() {
    /// Proof of time of each block is its block number
    struct ChainInfo;

    impl ShardMembershipEntropySourceChainInfo for ChainInfo {
        fn ancestor_header_proof_of_time(
            &self,
            ancestor_block_number: BlockNumber,
            _descendant_block_root: &BlockRoot,
        ) -> Option<PotOutput> {
            Some(proof_of_time(ancestor_block_number))
        }
    }

    fn proof_of_time(block_number: BlockNumber) -> PotOutput {
        let mut proof_of_time = PotOutput::default();
        proof_of_time[..8].copy_from_slice(&u64::from(block_number).to_le_bytes());
        proof_of_time
    }

    // Rotation 1 starts at block 14 with entropy from block 10
    let consensus_constants = ConsensusConstants {
        block_confirmation_depth: BlockNumber::from(5),
        shard_confirmation_depth: BlockNumber::from(2),
        block_authoring_delay: SlotNumber::from(4),
        pot: PotConsensusConstants {
            entropy_injection_interval: BlockNumber::from(100),
            entropy_injection_lookback_depth: NonZeroU8::MIN,
            entropy_injection_delay: SlotNumber::from(15),
        },
        retarget_interval: BlockNumber::from(100),
        slot_probability: (1, 2),
        slot_duration: SlotDuration::from_millis(1000),
        recent_segments: HistorySize::ONE,
        recent_history_fraction: (HistorySize::ONE, HistorySize::ONE),
        max_pieces_in_sector: NonZeroU16::MIN,
        max_block_timestamp_drift: BlockTimestamp::default(),
        shard_rotation_interval: BlockNumber::from(10),
        shard_rotation_delay: BlockNumber::from(4),
    };
    let next_solution_range = SolutionRange::new(1000).unwrap();

    let cases = [
        (12, None, SolutionRange::MAX, 0, 0),
        (13, None, SolutionRange::MAX, 1, 10),
        (13, Some(next_solution_range), next_solution_range, 1, 10),
    ];
    for (parent_number, next_solution_range, solution_range, rotation, entropy_block) in cases {
        let parent_header = beacon_chain_header(
            BlockNumber::from(parent_number),
            BlockRoot::default(),
            PotOutput::default(),
            next_solution_range,
        );
        let parent_header = parent_header.header();

        assert_eq!(
            derive_solution_parameters(&consensus_constants, &ChainInfo, parent_header).unwrap(),
            SolutionParameters {
                solution_range,
                num_shards: parent_header
                    .consensus_parameters()
                    .fixed_parameters
                    .num_shards,
                shard_rotation_index: ShardRotationIndex::from(rotation),
                shard_membership_entropy: proof_of_time(BlockNumber::from(entropy_block))
                    .shard_membership_entropy(),
            },
            "{parent_number}"
        );
    }
}

/// Chain where the block with number `n` is at slot `n * SLOTS_PER_BLOCK`
struct EvenlySpacedChain;

impl EvenlySpacedChain {
    const SLOTS_PER_BLOCK: u64 = 10;
}

impl DeriveConsensusParametersChainInfo for EvenlySpacedChain {
    fn ancestor_header_consensus_info(
        &self,
        ancestor_block_number: BlockNumber,
        _descendant_block_root: &BlockRoot,
    ) -> Option<DeriveConsensusParametersConsensusInfo> {
        Some(DeriveConsensusParametersConsensusInfo {
            slot: SlotNumber::from(u64::from(ancestor_block_number) * Self::SLOTS_PER_BLOCK),
            proof_of_time: PotOutput::default(),
            solution_record_chunk: RecordChunk::default(),
            solution_range: SolutionRange::MAX,
        })
    }
}

/// Chain with the slot and the solution range of each block, the block number is the position in
/// the list
struct ChainWithSolutionRanges(Vec<(SlotNumber, SolutionRange)>);

impl DeriveConsensusParametersChainInfo for ChainWithSolutionRanges {
    fn ancestor_header_consensus_info(
        &self,
        ancestor_block_number: BlockNumber,
        _descendant_block_root: &BlockRoot,
    ) -> Option<DeriveConsensusParametersConsensusInfo> {
        let &(slot, solution_range) = self
            .0
            .get(usize::cast_from(u64::from(ancestor_block_number)))?;

        Some(DeriveConsensusParametersConsensusInfo {
            slot,
            proof_of_time: PotOutput::default(),
            solution_record_chunk: RecordChunk::default(),
            solution_range,
        })
    }
}

#[test]
fn retarget_measures_the_interval_before_the_last_one() {
    // Retarget interval of 3 blocks and an expected 10 slots per block:
    //
    // block number    0   1   2   3 |  4   5   6 |  7   8 |  9
    // slot            0  10  20  30 | 45  60  75 | 76  77 | 78
    // solution range  r   r   r   r |  s   s   s |  t   t |  t
    let retarget_interval = BlockNumber::from(3);
    let slot_probability = (1, 10);
    let r = SolutionRange::new(1000).unwrap();
    let s = SolutionRange::new(2000).unwrap();
    let t = SolutionRange::new(4000).unwrap();
    let chain = ChainWithSolutionRanges(
        [
            (0, r),
            (10, r),
            (20, r),
            (30, r),
            (45, s),
            (60, s),
            (75, s),
            (76, t),
            (77, t),
        ]
        .map(|(slot, solution_range)| (SlotNumber::from(slot), solution_range))
        .to_vec(),
    );
    let derive = |block_number: u64, solution_range: SolutionRange, parent_next: Option<_>| {
        let solution_ranges = derive_solution_ranges(
            retarget_interval,
            slot_probability,
            &chain,
            &BlockRoot::default(),
            solution_range,
            parent_next,
            BlockNumber::from(block_number),
        )
        .unwrap();

        (solution_ranges.current, solution_ranges.next)
    };

    // There is no interval before the last one yet
    assert_eq!(derive(3, r, None), (r, None));
    assert_eq!(derive(5, s, None), (s, None));
    // Blocks 1 to 3 took the expected 30 slots with range `r`, it doesn't matter that the current
    // range is `s` and that blocks 4 to 6 were slower
    assert_eq!(derive(6, s, None), (s, Some(r)));
    // The next block applies it
    assert_eq!(derive(7, s, Some(t)), (t, None));
    assert_eq!(derive(8, t, None), (t, None));
    // Blocks 4 to 6 took 45 slots instead of 30 with range `s`, it doesn't matter that blocks after
    // them were much faster
    assert_eq!(
        derive(9, t, None),
        (t, Some(SolutionRange::new(3000).unwrap()))
    );
}

#[test]
fn solution_range_settles_after_a_change_of_space() {
    // Blocks take exactly as many slots as expected for the solution range and the space. The space
    // doubles in the middle.
    const RETARGET_INTERVAL: u64 = 100;
    let slot_probability = (1, 10);
    let solution_range = SolutionRange::new(1 << 40).unwrap();
    let half_solution_range = SolutionRange::new(1 << 39).unwrap();
    let mut chain = ChainWithSolutionRanges(vec![(SlotNumber::ZERO, solution_range)]);
    let mut slot = 0;
    let mut current = solution_range;
    let mut next = None;

    let mut interval_solution_ranges = Vec::new();
    for block_number in 1..=12 * RETARGET_INTERVAL {
        let solution_ranges = derive_solution_ranges(
            BlockNumber::from(RETARGET_INTERVAL),
            slot_probability,
            &chain,
            &BlockRoot::default(),
            current,
            next,
            BlockNumber::from(block_number),
        )
        .unwrap();
        current = solution_ranges.current;
        next = solution_ranges.next;
        let space = if block_number <= 4 * RETARGET_INTERVAL {
            1
        } else {
            2
        };
        slot += 10 * u64::from(solution_range) / u64::from(current) / space;
        chain.0.push((SlotNumber::from(slot), current));
        if block_number % RETARGET_INTERVAL == 0 {
            interval_solution_ranges.push(current);
        }
    }

    // It takes two intervals to react, then the solution range stays the same
    assert_eq!(interval_solution_ranges[..6], [solution_range; 6]);
    assert_eq!(interval_solution_ranges[6..], [half_solution_range; 6]);
}

#[test]
fn pot_parameters_change_is_kept_until_included_in_slot_iterations() {
    let pot_consensus_constants = PotConsensusConstants {
        entropy_injection_interval: BlockNumber::from(50),
        entropy_injection_lookback_depth: NonZeroU8::new(2).unwrap(),
        entropy_injection_delay: SlotNumber::from(15),
    };
    let old_slot_iterations = NonZeroU32::new(256).unwrap();
    let change = PotParametersChange {
        slot: SlotNumber::from(13),
        slot_iterations: NonZeroU32::new(512).unwrap(),
        entropy: Blake3Hash::from([1; _]),
    };
    let derive = |parent_slot: u64,
                  parent_slot_iterations: NonZeroU32,
                  parent_parameters_change: Option<PotParametersChange>,
                  slot: u64| {
        let pot_info = derive_pot_info(
            &pot_consensus_constants,
            &EvenlySpacedChain,
            &BlockRoot::default(),
            SlotNumber::from(parent_slot),
            parent_slot_iterations,
            parent_parameters_change,
            BlockNumber::from(2),
            SlotNumber::from(slot),
        )
        .unwrap();

        (pot_info.slot_iterations, pot_info.parameters_change)
    };

    // The change applies after the slot of the block
    assert_eq!(
        derive(10, old_slot_iterations, Some(change), 12),
        (old_slot_iterations, Some(change))
    );
    // The change applies at or before the slot of the block, but after the slot right after the
    // parent block's slot, so the slot iterations of the block don't include it yet
    assert_eq!(
        derive(10, old_slot_iterations, Some(change), 13),
        (old_slot_iterations, Some(change))
    );
    assert_eq!(
        derive(10, old_slot_iterations, Some(change), 15),
        (old_slot_iterations, Some(change))
    );
    // The child of such a block includes the change in its slot iterations
    assert_eq!(
        derive(15, old_slot_iterations, Some(change), 16),
        (change.slot_iterations, None)
    );
    // The change applies at the slot right after the parent block's slot
    assert_eq!(
        derive(12, old_slot_iterations, Some(change), 13),
        (change.slot_iterations, None)
    );
}
