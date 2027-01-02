use crate::intermediate_shard::IntermediateShardBlockVerification;
use crate::test_utils::{
    BeaconChainBlockParts, CONSENSUS_CONSTANTS, MockBeaconChain, TestBeaconChain,
};
use crate::{BlockVerificationError, ChildShardBlockVerification};
use ab_client_api::{BlockDetails, BlockOrigin, ChainInfo, ReadBlockError};
use ab_client_consensus_common::child_shard_blocks::{
    BeaconChainReferenceError, create_first_intermediate_shard_block,
};
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::header::owned::OwnedIntermediateShardHeader;
use ab_core_primitives::block::header::{
    BlockHeaderBeaconChainReference, BlockHeaderConsensusInfo, BlockHeaderPrefix,
};
use ab_core_primitives::block::owned::OwnedIntermediateShardBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, SlotNumber};
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentHeader, SegmentRoot};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::{SolutionRange, SolutionVerifyError};
use ab_core_primitives::trees::BlockMerkleMountainRange;
use ab_proof_of_space::shim::ShimTable;
use core::assert_matches;
use futures::executor::block_on;
use std::{iter, mem};

/// The only intermediate shard of the test network
const SHARD_INDEX: ShardIndex = ShardIndex::new(1).unwrap();

/// Mock of [`ChainInfo`] of a shard with a single chain without segments.
///
/// Methods that are not needed by tests are not implemented.
#[derive(Debug, Clone)]
struct MockShardChain {
    /// Headers with the MMR with the block, from block 0 to the best block
    blocks: Vec<(OwnedIntermediateShardHeader, BlockMerkleMountainRange)>,
}

impl ChainInfo<OwnedIntermediateShardBlock> for MockShardChain {
    fn best_root(&self) -> BlockRoot {
        unimplemented!()
    }

    fn best_header(&self) -> OwnedIntermediateShardHeader {
        self.blocks.last().unwrap().0.clone()
    }

    fn best_header_with_details(&self) -> (OwnedIntermediateShardHeader, BlockDetails) {
        unimplemented!()
    }

    fn ancestor_header(
        &self,
        _ancestor_block_number: BlockNumber,
        _descendant_block_root: &BlockRoot,
    ) -> Option<OwnedIntermediateShardHeader> {
        unimplemented!()
    }

    fn header(&self, _block_root: &BlockRoot) -> Option<OwnedIntermediateShardHeader> {
        unimplemented!()
    }

    fn fork_tip_headers(&self) -> Vec<OwnedIntermediateShardHeader> {
        unimplemented!()
    }

    fn header_with_details(
        &self,
        _block_root: &BlockRoot,
    ) -> Option<(OwnedIntermediateShardHeader, BlockDetails)> {
        unimplemented!()
    }

    async fn block(
        &self,
        _block_root: &BlockRoot,
    ) -> Result<OwnedIntermediateShardBlock, ReadBlockError> {
        unimplemented!()
    }

    fn last_segment_header(&self) -> Option<SegmentHeader> {
        unimplemented!()
    }

    fn get_segment_header(&self, _segment_index: LocalSegmentIndex) -> Option<SegmentHeader> {
        unimplemented!()
    }

    fn segment_headers_for_block(&self, _block_number: BlockNumber) -> Vec<SegmentHeader> {
        Vec::new()
    }
}

impl MockShardChain {
    fn add_block(&mut self, block: &OwnedIntermediateShardBlock) {
        let mut mmr = self.blocks.last().map_or_default(|(_header, mmr)| *mmr);
        assert!(mmr.add_leaf(&block.header.root()));

        self.blocks.push((block.header.clone(), mmr));
    }
}

/// Everything a block is made from except the seal, to be changed and sealed
#[derive(Debug, Clone)]
struct BlockParts {
    segment_roots: Vec<SegmentRoot>,
    prefix: BlockHeaderPrefix,
    consensus_info: BlockHeaderConsensusInfo,
    beacon_chain_info: BlockHeaderBeaconChainReference,
}

struct TestSetup {
    beacon_chain: TestBeaconChain,
    pot_verifier: PotVerifier,
    chain: MockShardChain,
}

impl TestSetup {
    /// Shard with block 0 only and a beacon chain with blocks up to `best_beacon_chain_number`
    fn new(best_beacon_chain_number: u64) -> Self {
        let mut beacon_chain = TestBeaconChain::new();
        let first_block = create_first_intermediate_shard_block(
            SHARD_INDEX,
            beacon_chain.chain.best_header().header(),
        )
        .unwrap();
        let mut chain = MockShardChain { blocks: Vec::new() };
        chain.add_block(&first_block);
        for _ in 0..best_beacon_chain_number {
            beacon_chain.add_block(&beacon_chain.build_block());
        }

        Self {
            pot_verifier: beacon_chain.pot_verifier(),
            beacon_chain,
            chain,
        }
    }

    /// Reference to beacon chain block `number`
    fn beacon_chain_info(&self, number: u64) -> BlockHeaderBeaconChainReference {
        let number = BlockNumber::from(number);
        let chain = &self.beacon_chain.chain;

        BlockHeaderBeaconChainReference {
            number,
            root: *chain
                .ancestor_header(number, &chain.best_root())
                .unwrap()
                .root(),
        }
    }

    /// Parts of a valid child of the best block that references beacon chain block
    /// `beacon_chain_number`, at a slot after all beacon chain blocks
    fn block_parts(&self, beacon_chain_number: u64) -> BlockParts {
        let (parent_header, parent_mmr) = self.chain.blocks.last().unwrap();
        let parent_header = parent_header.header();
        let best_beacon_chain_slot = self
            .beacon_chain
            .chain
            .best_header()
            .header()
            .consensus_info
            .slot;

        let (slot, proof_of_time, solution) = self
            .beacon_chain
            .solve(best_beacon_chain_slot.max(parent_header.consensus_info.slot) + SlotNumber::ONE);
        let future_slot = slot + CONSENSUS_CONSTANTS.block_authoring_delay;

        BlockParts {
            segment_roots: Vec::new(),
            prefix: BlockHeaderPrefix {
                number: parent_header.prefix.number + BlockNumber::ONE,
                shard_index: parent_header.prefix.shard_index,
                padding_0: [0; _],
                timestamp: BlockTimestamp::from_millis(
                    parent_header.prefix.timestamp.as_millis() + 1,
                ),
                parent_root: *parent_header.root(),
                mmr_root: Blake3Hash::new(parent_mmr.root().unwrap()),
            },
            consensus_info: BlockHeaderConsensusInfo {
                slot,
                proof_of_time,
                future_proof_of_time: self
                    .beacon_chain
                    .checkpoints(slot, future_slot)
                    .last()
                    .unwrap()
                    .output(),
                solution,
            },
            beacon_chain_info: self.beacon_chain_info(beacon_chain_number),
        }
    }

    fn seal(&self, block_parts: &BlockParts) -> OwnedIntermediateShardBlock {
        let unsealed = OwnedIntermediateShardBlock::init(
            (LocalSegmentIndex::ZERO..)
                .zip(block_parts.segment_roots.iter().copied())
                .collect::<Vec<_>>()
                .into_iter(),
            iter::empty(),
        )
        .unwrap()
        .with_header(
            &block_parts.prefix,
            Blake3Hash::default(),
            &block_parts.consensus_info,
            &block_parts.beacon_chain_info,
        )
        .unwrap();
        let seal = block_on(self.beacon_chain.farm.seal(&unsealed.pre_seal_hash()));

        unsealed.with_seal(seal.as_ref())
    }

    fn block_verification(
        &self,
    ) -> IntermediateShardBlockVerification<ShimTable, MockShardChain, MockBeaconChain> {
        IntermediateShardBlockVerification::new(
            CONSENSUS_CONSTANTS,
            self.beacon_chain.chain.genesis_root(),
            self.pot_verifier.clone(),
            self.chain.clone(),
            self.beacon_chain.chain.clone(),
        )
    }

    /// Verify a child of the best block the way block import does
    fn verify(&self, block_parts: &BlockParts) -> Result<(), BlockVerificationError> {
        self.verify_concurrent(block_parts)?;
        self.verify_sequential(block_parts)
    }

    fn verify_concurrent(&self, block_parts: &BlockParts) -> Result<(), BlockVerificationError> {
        let (parent_header, parent_mmr) = self.chain.blocks.last().unwrap();

        self.block_verification().verify_concurrent(
            parent_header.header(),
            &Blake3Hash::new(parent_mmr.root().unwrap()),
            &self.seal(block_parts),
            &BlockOrigin::Broadcast,
        )
    }

    fn verify_sequential(&self, block_parts: &BlockParts) -> Result<(), BlockVerificationError> {
        self.block_verification().verify_sequential(
            self.chain.best_header().header(),
            &self.seal(block_parts),
            &BlockOrigin::Broadcast,
        )
    }
}

fn solution_error(result: Result<(), BlockVerificationError>) -> SolutionVerifyError {
    match result.unwrap_err() {
        BlockVerificationError::SolutionError { error } => error,
        error => panic!("Unexpected error {error:?}"),
    }
}

#[test]
fn valid_blocks_are_accepted() {
    let mut setup = TestSetup::new(5);

    let block_parts = setup.block_parts(2);
    setup.verify(&block_parts).unwrap();
    setup.chain.add_block(&setup.seal(&block_parts));

    // The same beacon chain block can be referenced again
    setup.verify(&setup.block_parts(2)).unwrap();
    setup.verify(&setup.block_parts(3)).unwrap();
}

#[test]
fn first_block_can_reference_beacon_chain_genesis_block() {
    // The history size of the beacon chain block after the genesis block is an exception
    let setup = TestSetup::new(2);

    setup.verify(&setup.block_parts(0)).unwrap();
}

#[test]
fn beacon_chain_reference_must_be_valid() {
    let mut setup = TestSetup::new(5);

    assert_matches!(
        setup.verify_concurrent(&setup.block_parts(4)),
        Err(BlockVerificationError::InvalidBeaconChainReference {
            error: BeaconChainReferenceError::TooRecent {
                number: _,
                depth: BlockNumber::ONE,
            }
        })
    );

    let mut block_parts = setup.block_parts(3);
    block_parts.beacon_chain_info.root = BlockRoot::default();
    assert_matches!(
        setup.verify_concurrent(&block_parts),
        Err(BlockVerificationError::InvalidBeaconChainReference {
            error: BeaconChainReferenceError::NotOnBestChain { number: _, root: _ }
        })
    );

    setup.chain.add_block(&setup.seal(&setup.block_parts(3)));
    assert_matches!(
        setup.verify_concurrent(&setup.block_parts(2)),
        Err(BlockVerificationError::InvalidBeaconChainReference {
            error: BeaconChainReferenceError::OlderThanParentReference {
                number: _,
                parent_number: _
            }
        })
    );
}

#[test]
fn verified_block_depends_on_best_beacon_chain() {
    let verify = |setup: &TestSetup, block: &OwnedIntermediateShardBlock| {
        setup
            .block_verification()
            .verify_on_best_beacon_chain(setup.chain.best_header().header(), block.header.header())
    };
    let mut setup = TestSetup::new(4);
    let shorter_beacon_chain = setup.beacon_chain.chain.clone();
    setup
        .beacon_chain
        .add_block(&setup.beacon_chain.build_block());
    let block = setup.seal(&setup.block_parts(3));
    verify(&setup, &block).unwrap();

    // Without beacon chain block 5, the depth of block 3 is too low
    let beacon_chain = mem::replace(&mut setup.beacon_chain.chain, shorter_beacon_chain);
    assert_matches!(
        verify(&setup, &block),
        Err(BlockVerificationError::InvalidBeaconChainReference {
            error: BeaconChainReferenceError::TooRecent {
                number: _,
                depth: BlockNumber::ONE,
            }
        })
    );
    setup.beacon_chain.chain = beacon_chain;
    verify(&setup, &block).unwrap();

    // Proof of time is checked again too
    setup.pot_verifier = PotVerifier::new(1000);
    assert_matches!(
        verify(&setup, &block),
        Err(BlockVerificationError::UnknownProofOfTime)
    );
}

#[test]
fn proof_of_time_must_be_known_and_valid() {
    let mut setup = TestSetup::new(5);
    let block_parts = setup.block_parts(2);

    for change in [
        |consensus_info: &mut BlockHeaderConsensusInfo| {
            consensus_info.proof_of_time = PotOutput::default();
        },
        |consensus_info: &mut BlockHeaderConsensusInfo| {
            consensus_info.future_proof_of_time = PotOutput::default();
        },
    ] {
        let mut block_parts = block_parts.clone();
        change(&mut block_parts.consensus_info);
        assert_matches!(
            setup.verify_concurrent(&block_parts),
            Err(BlockVerificationError::InvalidProofOfTime)
        );
    }

    // The proofs are valid, but the node didn't verify them yet
    setup.pot_verifier = PotVerifier::new(1000);
    assert_matches!(
        setup.verify_concurrent(&block_parts),
        Err(BlockVerificationError::UnknownProofOfTime)
    );
}

#[test]
fn slot_must_be_above_the_slot_of_the_parent_block() {
    let mut setup = TestSetup::new(5);
    let block_parts = setup.block_parts(2);
    setup.chain.add_block(&setup.seal(&block_parts));

    let mut child_block_parts = setup.block_parts(2);
    child_block_parts.consensus_info = block_parts.consensus_info;
    assert_matches!(
        setup.verify_concurrent(&child_block_parts),
        Err(BlockVerificationError::InvalidSlot {
            slot: _,
            parent_slot: _
        })
    );
}

#[test]
fn solution_must_be_for_the_shard() {
    let mut setup = TestSetup::new(5);
    let other_shard_index = ShardIndex::new(2).unwrap();
    let first_block = create_first_intermediate_shard_block(
        other_shard_index,
        setup
            .beacon_chain
            .chain
            .ancestor_header(BlockNumber::ZERO, &setup.beacon_chain.chain.best_root())
            .unwrap()
            .header(),
    )
    .unwrap();
    setup.chain = MockShardChain { blocks: Vec::new() };
    setup.chain.add_block(&first_block);

    assert_matches!(
        solution_error(setup.verify_concurrent(&setup.block_parts(2))),
        SolutionVerifyError::InvalidSolutionShard {
            solution_shard_index: _,
            solution_parent_shard_index: Some(SHARD_INDEX),
            expected_shard_index: _,
            expected_shard_kind: _,
        }
    );
}

#[test]
fn solution_range_after_the_referenced_block_is_used() {
    // Beacon chain block 3 sets another solution range for blocks after it
    let mut setup = TestSetup::new(2);
    let mut beacon_chain_block_parts =
        BeaconChainBlockParts::new(&setup.beacon_chain.build_block());
    beacon_chain_block_parts
        .consensus_parameters
        .next_solution_range = Some(SolutionRange::MIN);
    let beacon_chain_block = beacon_chain_block_parts.seal(&setup.beacon_chain.farm);
    setup.beacon_chain.add_block(&beacon_chain_block);
    for _ in 0..2 {
        setup
            .beacon_chain
            .add_block(&setup.beacon_chain.build_block());
    }

    setup.verify(&setup.block_parts(2)).unwrap();
    assert_matches!(
        solution_error(setup.verify_concurrent(&setup.block_parts(3))),
        SolutionVerifyError::OutsideSolutionRange {
            solution_range: SolutionRange::MIN,
            solution_distance: _
        }
    );
}

#[test]
fn invalid_blocks_are_rejected_in_sequential_part() {
    let setup = TestSetup::new(5);
    // All of these blocks pass the concurrent part
    let verify = |change: fn(&mut BlockParts)| {
        let mut block_parts = setup.block_parts(2);
        change(&mut block_parts);
        setup.verify_concurrent(&block_parts).unwrap();
        setup.verify_sequential(&block_parts)
    };

    assert_eq!(
        solution_error(verify(|block_parts| {
            block_parts.consensus_info.solution.segment_root = SegmentRoot::default();
        })),
        SolutionVerifyError::RecordNotInSegment
    );
    assert_matches!(
        verify(|block_parts| {
            block_parts.segment_roots.push(SegmentRoot::default());
        }),
        Err(BlockVerificationError::InvalidOwnSegments {
            expected_first_local_segment_index: None,
            expected_segment_roots: _,
            actual_first_local_segment_index: Some(LocalSegmentIndex::ZERO),
            actual_segment_roots: _,
        })
    );
}
