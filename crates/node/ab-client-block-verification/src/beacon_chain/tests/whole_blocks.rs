//! Tests of complete sealed blocks with valid solutions

use crate::BlockVerificationError;
use crate::beacon_chain::{BeaconChainBlockVerification, BeaconChainBlockVerificationError};
use crate::test_utils::{
    BeaconChainBlockParts, CONSENSUS_CONSTANTS, MockBeaconChain, NotSyncing, TestBeaconChain,
    TestFarm,
};
use ab_client_api::{BlockOrigin, ChainInfo};
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::BlockTimestamp;
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::PotCheckpoints;
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentRoot, SuperSegment};
use ab_core_primitives::solutions::{SolutionRange, SolutionVerifyError};
use ab_proof_of_space::shim::ShimTable;
use core::assert_matches;

struct TestSetup {
    beacon_chain: TestBeaconChain,
}

impl TestSetup {
    fn new() -> Self {
        Self {
            beacon_chain: TestBeaconChain::new(),
        }
    }

    fn block_verification(
        &self,
    ) -> BeaconChainBlockVerification<ShimTable, MockBeaconChain, NotSyncing> {
        BeaconChainBlockVerification::new(
            CONSENSUS_CONSTANTS,
            self.beacon_chain.chain.genesis_root(),
            PotVerifier::new(1000),
            self.beacon_chain.chain.clone(),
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
        let (parent_header, parent_block_details) =
            self.beacon_chain.chain.best_header_with_details();

        self.block_verification().verify_concurrent(
            parent_header.header(),
            &Blake3Hash::new(parent_block_details.mmr_with_block.root().unwrap()),
            block,
            &BlockOrigin::Broadcast,
            &self.beacon_chain.chain,
        )
    }

    fn verify_sequential(
        &self,
        block: &OwnedBeaconChainBlock,
    ) -> Result<Option<SuperSegment>, BlockVerificationError> {
        self.block_verification().verify_sequential(
            self.beacon_chain.chain.best_header().header(),
            block,
            &BlockOrigin::Broadcast,
        )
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
    match result.err().unwrap() {
        BlockVerificationError::SolutionError { error } => error,
        error => panic!("Unexpected error {error:?}"),
    }
}

#[test]
fn valid_blocks_are_accepted() {
    let mut setup = TestSetup::new();

    // The first block includes the genesis segment and creates the super segment that its solution
    // is checked against
    let block = setup.beacon_chain.build_block();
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
        *BeaconChainBlockParts::new(&block)
            .seal(&setup.beacon_chain.farm)
            .header
            .root(),
        *block.header.root()
    );
    setup
        .beacon_chain
        .chain
        .add_block(&block, maybe_super_segment.as_ref());

    // The solution of the second block is checked against the super segment of the first one
    let block = setup.beacon_chain.build_block();
    assert_matches!(setup.verify(&block), Ok(None));
}

#[test]
fn seal_must_match_solution_and_block() {
    let setup = TestSetup::new();
    let mut block_parts = BeaconChainBlockParts::new(&setup.beacon_chain.build_block());
    // A seal that doesn't match still recovers some seal key commitments root with a small
    // probability, a fixed timestamp makes the result the same in every run
    block_parts.prefix.timestamp = BlockTimestamp::from_millis(1);
    let block = block_parts.seal(&setup.beacon_chain.farm);
    setup.verify_concurrent(&block).unwrap();

    // Another farm can't use the solution
    let other_farm = TestFarm::new(
        2,
        setup.beacon_chain.chain.genesis_root(),
        &setup.beacon_chain.segment,
        &setup.beacon_chain.erasure_coding,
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
    let mut block_parts = BeaconChainBlockParts::new(&setup.beacon_chain.build_block());
    block_parts.consensus_parameters.next_solution_range = Some(SolutionRange::MIN);
    setup
        .beacon_chain
        .chain
        .add_block(&block_parts.seal(&setup.beacon_chain.farm), None);

    // The block has correct consensus parameters
    let block = setup.beacon_chain.build_block();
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
    let block = setup.beacon_chain.build_block();
    let verify = |change: fn(&mut BeaconChainBlockParts)| {
        let mut block_parts = BeaconChainBlockParts::new(&block);
        change(&mut block_parts);
        setup.verify_concurrent(&block_parts.seal(&setup.beacon_chain.farm))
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
    let block = setup.beacon_chain.build_block();
    // All of these blocks pass the concurrent part
    let verify = |change: fn(&mut BeaconChainBlockParts)| {
        let mut block_parts = BeaconChainBlockParts::new(&block);
        change(&mut block_parts);
        let block = block_parts.seal(&setup.beacon_chain.farm);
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
