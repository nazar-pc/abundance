//! Tests of complete sealed blocks with valid solutions

use crate::BlockVerificationError;
use crate::beacon_chain::tests::{SLOT_ITERATIONS, checkpoints_chain};
use crate::beacon_chain::{BeaconChainBlockVerification, BeaconChainBlockVerificationError};
use crate::test_utils::{CONSENSUS_CONSTANTS, MockBeaconChain, NotSyncing, TestFarm, TestSegment};
use ab_client_api::{BlockOrigin, ChainInfo};
use ab_client_block_builder::BlockBuilder;
use ab_client_block_builder::beacon_chain::BeaconChainBlockBuilder;
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::BlockTimestamp;
use ab_core_primitives::block::header::{
    BlockHeaderConsensusInfo, BlockHeaderPrefix, OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::{OwnedBeaconChainBlock, OwnedBeaconChainBlockUnsealed};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotCheckpoints, SlotNumber};
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentRoot, SuperSegment};
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionRange, SolutionVerifyError};
use ab_erasure_coding::ErasureCoding;
use ab_proof_of_space::shim::ShimTable;
use cast_as::CastFrom;
use core::assert_matches;
use futures::executor::block_on;
use std::iter;

/// Enough slots to find a solution for every block
const NUM_SLOTS: u64 = 64;

struct TestSetup {
    erasure_coding: ErasureCoding,
    segment: TestSegment,
    /// Checkpoints of slots from 1 on
    checkpoints: Vec<PotCheckpoints>,
    chain: MockBeaconChain,
    farm: TestFarm,
}

impl TestSetup {
    fn new() -> Self {
        let erasure_coding = ErasureCoding::new();
        let segment = TestSegment::new(&erasure_coding);
        let chain = MockBeaconChain::new(&segment, SLOT_ITERATIONS);
        let farm = TestFarm::new(1, chain.genesis_root(), &segment, &erasure_coding);

        Self {
            erasure_coding,
            segment,
            checkpoints: checkpoints_chain(usize::cast_from(NUM_SLOTS)),
            chain,
            farm,
        }
    }

    /// Checkpoints of slots after `parent_future_slot` up to `future_slot`
    fn checkpoints(
        &self,
        parent_future_slot: SlotNumber,
        future_slot: SlotNumber,
    ) -> &[PotCheckpoints] {
        &self.checkpoints[usize::cast_from(u64::from(parent_future_slot))
            ..usize::cast_from(u64::from(future_slot))]
    }

    /// Build a valid child of the best block
    fn build_block(&self) -> OwnedBeaconChainBlock {
        let (parent_header, parent_block_details) = self.chain.best_header_with_details();
        let parent_header = parent_header.header();
        let parent_slot = parent_header.consensus_info.slot;
        let block_authoring_delay = CONSENSUS_CONSTANTS.block_authoring_delay;

        let (slot, proof_of_time, solution) = (parent_slot + SlotNumber::ONE..)
            .find_map(|slot| {
                let proof_of_time = self.checkpoints(slot - SlotNumber::ONE, slot)[0].output();
                let solution = self
                    .farm
                    .solve(slot, proof_of_time, ShardRotationIndex::ZERO)?;

                Some((slot, proof_of_time, solution))
            })
            .unwrap();
        let future_slot = slot + block_authoring_delay;
        let parent_future_slot = if parent_slot == SlotNumber::ZERO {
            parent_slot
        } else {
            parent_slot + block_authoring_delay
        };
        let checkpoints = self.checkpoints(parent_future_slot, future_slot);
        let consensus_info = BlockHeaderConsensusInfo {
            slot,
            proof_of_time,
            future_proof_of_time: checkpoints.last().unwrap().output(),
            solution,
        };

        let mut block_builder =
            BeaconChainBlockBuilder::new(CONSENSUS_CONSTANTS, self.chain.clone());
        let parent_root = parent_header.root();
        let build_fut = block_builder.build(
            &parent_root,
            parent_header,
            &parent_block_details,
            &consensus_info,
            checkpoints,
            async |pre_seal_hash: Blake3Hash| Some(self.farm.seal(&pre_seal_hash).await),
        );

        block_on(build_fut).unwrap().block
    }

    fn block_verification(
        &self,
    ) -> BeaconChainBlockVerification<ShimTable, MockBeaconChain, NotSyncing> {
        BeaconChainBlockVerification::new(
            CONSENSUS_CONSTANTS,
            self.chain.genesis_root(),
            PotVerifier::new(1000),
            self.chain.clone(),
            NotSyncing,
        )
    }

    /// Verify a child of the best block the way block import does
    fn verify(
        &self,
        block: &OwnedBeaconChainBlock,
    ) -> Result<Option<SuperSegment>, BlockVerificationError> {
        self.verify_concurrent(block)?;
        self.verify_sequential(block)
    }

    fn verify_concurrent(
        &self,
        block: &OwnedBeaconChainBlock,
    ) -> Result<(), BlockVerificationError> {
        let (parent_header, parent_block_details) = self.chain.best_header_with_details();

        self.block_verification().verify_concurrent(
            parent_header.header(),
            &Blake3Hash::new(parent_block_details.mmr_with_block.root().unwrap()),
            block,
            &BlockOrigin::Broadcast,
            &self.chain,
        )
    }

    fn verify_sequential(
        &self,
        block: &OwnedBeaconChainBlock,
    ) -> Result<Option<SuperSegment>, BlockVerificationError> {
        self.block_verification().verify_sequential(
            self.chain.best_header().header(),
            block,
            &BlockOrigin::Broadcast,
        )
    }
}

/// Everything a block is made from except the seal, to be changed and sealed again
struct BlockParts {
    first_local_segment_index: LocalSegmentIndex,
    segment_roots: Vec<SegmentRoot>,
    checkpoints: Vec<PotCheckpoints>,
    prefix: BlockHeaderPrefix,
    state_root: Blake3Hash,
    consensus_info: BlockHeaderConsensusInfo,
    consensus_parameters: OwnedBlockHeaderConsensusParameters,
}

impl BlockParts {
    fn new(block: &OwnedBeaconChainBlock) -> Self {
        let header = block.header.header();
        let body = block.body.body();
        let own_segments = body.own_segments();

        Self {
            first_local_segment_index: own_segments
                .as_ref()
                .map_or_default(|own_segments| own_segments.first_local_segment_index),
            segment_roots: own_segments
                .map_or_default(|own_segments| own_segments.segment_roots.to_vec()),
            checkpoints: body.pot_checkpoints().to_vec(),
            prefix: *header.prefix,
            state_root: header.result.state_root,
            consensus_info: *header.consensus_info,
            consensus_parameters: OwnedBlockHeaderConsensusParameters::from(
                header.consensus_parameters(),
            ),
        }
    }

    fn unsealed(&self) -> OwnedBeaconChainBlockUnsealed {
        OwnedBeaconChainBlock::init(
            (self.first_local_segment_index..)
                .zip(self.segment_roots.iter().copied())
                .collect::<Vec<_>>()
                .into_iter(),
            iter::empty(),
            &self.checkpoints,
        )
        .unwrap()
        .with_header(
            &self.prefix,
            self.state_root,
            &self.consensus_info,
            &self.consensus_parameters,
        )
        .unwrap()
    }

    fn seal(&self, farm: &TestFarm) -> OwnedBeaconChainBlock {
        let unsealed = self.unsealed();
        let seal = block_on(farm.seal(&unsealed.pre_seal_hash()));
        unsealed.with_seal(seal.as_ref())
    }
}

/// Unwrap an error that is specific to the beacon chain
fn beacon_chain_error<T>(
    result: Result<T, BlockVerificationError>,
) -> BeaconChainBlockVerificationError {
    match result.err().unwrap() {
        BlockVerificationError::Custom { error } => error.downcast().unwrap(),
        error => panic!("Unexpected error {error:?}"),
    }
}

fn solution_error<T>(result: Result<T, BlockVerificationError>) -> SolutionVerifyError {
    match beacon_chain_error(result) {
        BeaconChainBlockVerificationError::SolutionError { error } => error,
        error => panic!("Unexpected error {error:?}"),
    }
}

#[test]
fn valid_blocks_are_accepted() {
    let mut setup = TestSetup::new();

    // The first block includes the genesis segment and creates the super segment that its solution
    // is checked against
    let block = setup.build_block();
    let maybe_super_segment = setup.verify(&block).unwrap();
    assert_eq!(
        maybe_super_segment
            .as_ref()
            .map(|super_segment| super_segment.header.root),
        block
            .header
            .header()
            .consensus_parameters()
            .super_segment_root
            .copied()
    );
    assert_matches!(maybe_super_segment, Some(_));
    // Blocks that tests change are the same as the original without changes
    assert_eq!(
        *BlockParts::new(&block).seal(&setup.farm).header.root(),
        *block.header.root()
    );
    setup.chain.add_block(&block, maybe_super_segment.as_ref());

    // The solution of the second block is checked against the super segment of the first one
    let block = setup.build_block();
    assert_matches!(setup.verify(&block), Ok(None));
}

#[test]
fn seal_must_match_solution_and_block() {
    let setup = TestSetup::new();
    let mut block_parts = BlockParts::new(&setup.build_block());
    // A seal that doesn't match still recovers some seal key commitments root with a small
    // probability, a fixed timestamp makes the result the same in every run
    block_parts.prefix.timestamp = BlockTimestamp::from_millis(1);
    let block = block_parts.seal(&setup.farm);
    setup.verify_concurrent(&block).unwrap();

    // Another farm can't use the solution
    let other_farm = TestFarm::new(
        2,
        setup.chain.genesis_root(),
        &setup.segment,
        &setup.erasure_coding,
    );
    assert_eq!(
        solution_error(setup.verify_concurrent(&block_parts.seal(&other_farm))),
        SolutionVerifyError::InvalidSeal
    );

    // The seal is of another pre-seal hash
    block_parts.state_root = Blake3Hash::new([1; _]);
    let block_with_old_seal = block_parts.unsealed().with_seal(block.header.header().seal);
    assert_eq!(
        solution_error(setup.verify_concurrent(&block_with_old_seal)),
        SolutionVerifyError::InvalidSeal
    );
}

#[test]
fn solution_must_be_within_solution_range_after_parent() {
    let mut setup = TestSetup::new();
    let mut block_parts = BlockParts::new(&setup.build_block());
    block_parts.consensus_parameters.next_solution_range = Some(SolutionRange::MIN);
    setup.chain.add_block(&block_parts.seal(&setup.farm), None);

    // The block has correct consensus parameters
    let block = setup.build_block();
    assert_eq!(
        block
            .header
            .header()
            .consensus_parameters()
            .fixed_parameters
            .solution_range,
        SolutionRange::MIN
    );
    assert_matches!(
        solution_error(setup.verify_concurrent(&block)),
        SolutionVerifyError::OutsideSolutionRange {
            solution_range: SolutionRange::MIN,
            solution_distance: _
        }
    );
}

#[test]
fn invalid_blocks_are_rejected_in_concurrent_part() {
    let setup = TestSetup::new();
    let block = setup.build_block();
    let verify = |change: fn(&mut BlockParts)| {
        let mut block_parts = BlockParts::new(&block);
        change(&mut block_parts);
        setup.verify_concurrent(&block_parts.seal(&setup.farm))
    };

    assert_matches!(
        verify(|block_parts| {
            block_parts.prefix.mmr_root = Blake3Hash::default();
        }),
        Err(BlockVerificationError::InvalidHeaderPrefix)
    );
    assert_matches!(
        beacon_chain_error(verify(|block_parts| {
            block_parts
                .consensus_parameters
                .fixed_parameters
                .solution_range = SolutionRange::MIN;
        })),
        BeaconChainBlockVerificationError::InvalidConsensusParameters {
            expected: _,
            actual: _
        }
    );
    // The challenge that the solution is for follows from the proof of time
    assert_eq!(
        solution_error(verify(|block_parts| {
            block_parts.consensus_info.proof_of_time =
                block_parts.consensus_info.future_proof_of_time;
        })),
        SolutionVerifyError::InvalidProofOfSpace
    );
    assert_matches!(
        beacon_chain_error(verify(|block_parts| {
            block_parts.checkpoints[0] = PotCheckpoints::default();
        })),
        BeaconChainBlockVerificationError::InvalidPotCheckpoints
    );
}

#[test]
fn invalid_blocks_are_rejected_in_sequential_part() {
    let setup = TestSetup::new();
    let block = setup.build_block();
    // All of these blocks pass the concurrent part
    let verify = |change: fn(&mut BlockParts)| {
        let mut block_parts = BlockParts::new(&block);
        change(&mut block_parts);
        let block = block_parts.seal(&setup.farm);
        setup.verify_concurrent(&block).unwrap();
        setup.verify_sequential(&block)
    };

    assert_matches!(
        beacon_chain_error(verify(|block_parts| {
            block_parts.consensus_parameters.super_segment_root = None;
        })),
        BeaconChainBlockVerificationError::InvalidSuperSegmentRoot {
            expected: _,
            actual: _
        }
    );
    assert_eq!(
        solution_error(verify(|block_parts| {
            block_parts.consensus_info.solution.segment_root = SegmentRoot::default();
        })),
        SolutionVerifyError::RecordNotInSegment
    );
    assert_matches!(
        verify(|block_parts| {
            block_parts.segment_roots.clear();
        }),
        Err(BlockVerificationError::InvalidOwnSegments {
            expected_first_local_segment_index: Some(LocalSegmentIndex::ZERO),
            expected_segment_roots: _,
            actual_first_local_segment_index: None,
            actual_segment_roots: _,
        })
    );
}
