use crate::child_shard::ChildShardBlockImportError;
use crate::intermediate_shard::IntermediateShardBlockImport;
use crate::{BlockImport, BlockImportError, BlockImportedNotification};
use ab_client_api::{
    BlockDetails, BlockOrigin, ChainInfo, ChainInfoWrite, PersistBlockError,
    PersistSegmentHeadersError, PersistedBlockInfo, ReadBlockError, SetBestBlockError,
};
use ab_client_block_verification::{
    BlockVerification, BlockVerificationError, ChildShardBlockVerification, VerificationChainInfo,
};
use ab_client_consensus_common::state::GlobalState;
use ab_core_primitives::block::header::owned::{
    GenericOwnedBlockHeader, OwnedIntermediateShardHeader,
};
use ab_core_primitives::block::header::{
    BlockHeaderBeaconChainReference, BlockHeaderConsensusInfo, BlockHeaderPrefix, BlockHeaderSeal,
    BlockHeaderWotsPlusCSeal,
};
use ab_core_primitives::block::owned::OwnedIntermediateShardBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, SlotNumber};
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentHeader};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::Solution;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use futures::channel::mpsc;
use futures::executor::block_on;
use futures::future::join;
use std::collections::{HashMap, HashSet};
use std::future::ready;
use std::sync::Mutex;
use std::{assert_matches, iter};
use triomphe::Arc;

const BLOCK_CONFIRMATION_DEPTH: u64 = 5;

type Header<'a> = <OwnedIntermediateShardHeader as GenericOwnedBlockHeader>::Header<'a>;

#[derive(Debug)]
struct MockChainState {
    blocks: HashMap<BlockRoot, (OwnedIntermediateShardHeader, BlockDetails)>,
    best_root: BlockRoot,
}

/// Mock of [`ChainInfoWrite`] that keeps all blocks, a block that is higher than the best one
/// becomes the best one.
///
/// Methods that are not needed by tests are not implemented.
#[derive(Debug, Clone)]
struct MockChain {
    state: Arc<Mutex<MockChainState>>,
}

impl ChainInfo<OwnedIntermediateShardBlock> for MockChain {
    fn best_root(&self) -> BlockRoot {
        self.state.lock().unwrap().best_root
    }

    fn best_header(&self) -> OwnedIntermediateShardHeader {
        self.header(&self.best_root()).unwrap()
    }

    fn best_header_with_details(&self) -> (OwnedIntermediateShardHeader, BlockDetails) {
        unimplemented!()
    }

    fn ancestor_header(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<OwnedIntermediateShardHeader> {
        iter::successors(self.header(descendant_block_root), |header| {
            self.header(&header.header().prefix.parent_root)
        })
        .find(|header| header.header().prefix.number == ancestor_block_number)
    }

    fn header(&self, block_root: &BlockRoot) -> Option<OwnedIntermediateShardHeader> {
        self.header_with_details(block_root)
            .map(|(header, _block_details)| header)
    }

    fn fork_tip_headers(&self) -> Vec<OwnedIntermediateShardHeader> {
        let state = self.state.lock().unwrap();
        let parent_roots = state
            .blocks
            .values()
            .map(|(header, _block_details)| header.header().prefix.parent_root)
            .collect::<HashSet<_>>();

        state
            .blocks
            .iter()
            .filter(|(block_root, _block)| !parent_roots.contains(block_root))
            .map(|(_block_root, (header, _block_details))| header.clone())
            .collect()
    }

    fn header_with_details(
        &self,
        block_root: &BlockRoot,
    ) -> Option<(OwnedIntermediateShardHeader, BlockDetails)> {
        self.state.lock().unwrap().blocks.get(block_root).cloned()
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
        unimplemented!()
    }
}

impl ChainInfoWrite<OwnedIntermediateShardBlock> for MockChain {
    fn persist_block(
        &self,
        block: OwnedIntermediateShardBlock,
        block_details: BlockDetails,
    ) -> impl Future<Output = Result<PersistedBlockInfo, PersistBlockError>> + Send {
        let is_new_best =
            block.header.header().prefix.number > self.best_header().header().prefix.number;
        let block_root = *block.header.root();

        let mut state = self.state.lock().unwrap();
        state
            .blocks
            .insert(block_root, (block.header, block_details));
        if is_new_best {
            state.best_root = block_root;
        }

        ready(Ok(PersistedBlockInfo { is_new_best }))
    }

    fn set_best_block(
        &self,
        block_root: &BlockRoot,
    ) -> impl Future<Output = Result<(), SetBestBlockError>> + Send {
        let highest_number = self
            .fork_tip_headers()
            .iter()
            .map(|header| header.header().prefix.number)
            .max()
            .unwrap();
        let block_number = self.header(block_root).unwrap().header().prefix.number;

        ready(
            if highest_number - block_number >= BlockNumber::from(BLOCK_CONFIRMATION_DEPTH) {
                Err(SetBestBlockError::OutsideAcceptableRange)
            } else {
                self.state.lock().unwrap().best_root = *block_root;
                Ok(())
            },
        )
    }

    async fn persist_segment_headers(
        &self,
        _segment_headers: Vec<SegmentHeader>,
    ) -> Result<(), PersistSegmentHeadersError> {
        unimplemented!()
    }
}

/// Mock of [`BlockVerification`] where blocks with `invalid_blocks` are not valid on the
/// best beacon chain.
///
/// Concurrent and sequential verification succeed for them too, like when the best beacon chain
/// changes right after it.
#[derive(Debug, Clone, Default)]
struct MockBlockVerification {
    invalid_blocks: Arc<Mutex<HashSet<BlockRoot>>>,
}

impl BlockVerification<OwnedIntermediateShardBlock, ()> for MockBlockVerification {
    fn verify_concurrent<VCI>(
        &self,
        parent_header: &Header<'_>,
        _parent_block_mmr_root: &Blake3Hash,
        block: &OwnedIntermediateShardBlock,
        _origin: &BlockOrigin,
        verification_chain_info: &VCI,
    ) -> impl Future<Output = Result<(), BlockVerificationError>> + Send
    where
        VCI: VerificationChainInfo<OwnedIntermediateShardBlock>,
    {
        // The parent may still be imported
        let prefix = block.header.header().prefix;
        let parent_number = prefix.number - BlockNumber::ONE;
        assert!(
            verification_chain_info
                .ancestor_header(parent_number, &prefix.parent_root)
                .is_some()
        );

        assert_eq!(
            block.header.header().prefix.parent_root,
            *parent_header.root()
        );
        ready(Ok(()))
    }

    fn verify_sequential(
        &self,
        _parent_header: &Header<'_>,
        _block: &OwnedIntermediateShardBlock,
        _origin: &BlockOrigin,
    ) -> impl Future<Output = Result<(), BlockVerificationError>> + Send {
        ready(Ok(()))
    }
}

impl ChildShardBlockVerification<OwnedIntermediateShardBlock> for MockBlockVerification {
    fn verify_on_best_beacon_chain(
        &self,
        parent_header: &Header<'_>,
        header: &Header<'_>,
    ) -> Result<(), BlockVerificationError> {
        assert_eq!(header.prefix.parent_root, *parent_header.root());

        if self
            .invalid_blocks
            .lock()
            .unwrap()
            .contains(&*header.root())
        {
            Err(BlockVerificationError::InvalidProofOfTime)
        } else {
            Ok(())
        }
    }
}

/// Minimal block at `number` on top of `parent_root`, `salt` makes blocks with the same number and
/// parent unique
fn block(number: u64, parent_root: BlockRoot, salt: u64) -> OwnedIntermediateShardBlock {
    OwnedIntermediateShardBlock::init(iter::empty(), iter::empty())
        .unwrap()
        .with_header(
            &BlockHeaderPrefix {
                number: BlockNumber::from(number),
                shard_index: ShardIndex::new(1).unwrap(),
                padding_0: [0; _],
                timestamp: BlockTimestamp::from_millis(salt),
                parent_root,
                mmr_root: Blake3Hash::default(),
            },
            GlobalState::new(&[]).root(),
            &BlockHeaderConsensusInfo {
                slot: SlotNumber::from(number),
                proof_of_time: PotOutput::default(),
                future_proof_of_time: PotOutput::default(),
                solution: Solution::genesis_solution(),
            },
            &BlockHeaderBeaconChainReference {
                number: BlockNumber::ZERO,
                root: BlockRoot::default(),
            },
        )
        .unwrap()
        .with_seal(BlockHeaderSeal::WotsPlusC(
            &BlockHeaderWotsPlusCSeal::default(),
        ))
}

struct TestSetup {
    chain: MockChain,
    block_verification: MockBlockVerification,
    block_import: IntermediateShardBlockImport<MockChain, MockBlockVerification>,
    block_imported_notification_receiver:
        mpsc::Receiver<BlockImportedNotification<OwnedIntermediateShardBlock>>,
}

impl TestSetup {
    /// Shard with block 0 only
    fn new() -> Self {
        let first_block = block(0, BlockRoot::default(), 0);
        let first_block_root = *first_block.header.root();
        let mut mmr = BlockMerkleMountainRange::new();
        assert!(mmr.add_leaf(&first_block_root));
        let chain = MockChain {
            state: Arc::new(Mutex::new(MockChainState {
                blocks: HashMap::from([(
                    first_block_root,
                    (
                        first_block.header,
                        BlockDetails {
                            mmr_with_block: Arc::new(mmr),
                            system_contract_states: [].into_iter().collect(),
                        },
                    ),
                )]),
                best_root: first_block_root,
            })),
        };
        let block_verification = MockBlockVerification::default();
        // Block importing notifications fail right away without a receiver, so there is nothing to
        // wait for
        let (block_importing_notification_sender, _) = mpsc::channel(0);
        let (block_imported_notification_sender, block_imported_notification_receiver) =
            mpsc::channel(100);

        Self {
            block_import: IntermediateShardBlockImport::new(
                chain.clone(),
                block_verification.clone(),
                BlockNumber::from(BLOCK_CONFIRMATION_DEPTH),
                block_importing_notification_sender,
                block_imported_notification_sender,
            ),
            chain,
            block_verification,
            block_imported_notification_receiver,
        }
    }

    fn import(&self, block: OwnedIntermediateShardBlock) -> Result<BlockRoot, BlockImportError> {
        let block_root = *block.header.root();
        block_on(self.block_import.import(block, BlockOrigin::Sync)?)?;

        Ok(block_root)
    }

    /// Import a chain of blocks with `numbers` on top of `parent_root`, returns their roots
    fn import_chain(
        &self,
        mut parent_root: BlockRoot,
        numbers: impl Iterator<Item = u64>,
        salt: u64,
    ) -> Vec<BlockRoot> {
        numbers
            .map(|number| {
                parent_root = self.import(block(number, parent_root, salt)).unwrap();
                parent_root
            })
            .collect()
    }

    /// Change the best beacon chain such that only `invalid_blocks` are invalid
    fn set_invalid_blocks(&self, invalid_blocks: &[BlockRoot]) {
        *self.block_verification.invalid_blocks.lock().unwrap() =
            invalid_blocks.iter().copied().collect();
    }

    fn update_best_block(&self) -> BlockRoot {
        block_on(self.block_import.update_best_block()).unwrap();
        self.chain.best_root()
    }
}

#[test]
fn blocks_are_imported_while_their_parents_are_being_imported() {
    let mut setup = TestSetup::new();
    let b1 = block(1, setup.chain.best_root(), 0);
    let b2 = block(2, *b1.header.root(), 0);

    let import_b1 = setup
        .block_import
        .import(b1.clone(), BlockOrigin::Sync)
        .unwrap();
    let import_b2 = setup
        .block_import
        .import(b2.clone(), BlockOrigin::Sync)
        .unwrap();
    let (b2_result, b1_result) = block_on(join(import_b2, import_b1));
    b1_result.unwrap();
    b2_result.unwrap();

    assert_eq!(setup.chain.best_root(), *b2.header.root());
    for block in [b1, b2] {
        let notification = setup
            .block_imported_notification_receiver
            .try_recv()
            .unwrap();
        assert_eq!(*notification.block.header.root(), *block.header.root());
        assert!(notification.is_new_best);
    }
}

#[test]
fn block_that_became_invalid_during_import_is_not_persisted() {
    let setup = TestSetup::new();
    let b1 = block(1, setup.chain.best_root(), 0);
    let b1_root = *b1.header.root();
    setup.set_invalid_blocks(&[b1_root]);

    let error = setup.import(b1).unwrap_err();
    assert_matches!(
        child_shard_error(&error),
        ChildShardBlockImportError::VerificationError {
            error: BlockVerificationError::InvalidProofOfTime
        }
    );
    assert!(setup.chain.header(&b1_root).is_none());
}

#[test]
fn best_block_is_the_last_valid_one() {
    // genesis - c1 - c2 - c3 - c4
    let setup = TestSetup::new();
    let genesis_root = setup.chain.best_root();
    let chain = setup.import_chain(genesis_root, 1..=4, 0);
    assert_eq!(setup.update_best_block(), chain[3]);

    // A block after the invalid one is valid on its own
    setup.set_invalid_blocks(&[chain[1], chain[3]]);
    assert_eq!(setup.update_best_block(), chain[0]);

    setup.set_invalid_blocks(&[chain[0]]);
    assert_eq!(setup.update_best_block(), genesis_root);

    // Blocks become valid again
    setup.set_invalid_blocks(&[chain[3]]);
    assert_eq!(setup.update_best_block(), chain[2]);
    setup.set_invalid_blocks(&[]);
    assert_eq!(setup.update_best_block(), chain[3]);
}

#[test]
fn best_block_can_be_on_a_fork() {
    // genesis - c1 - c2 -+- c3 - c4 - c5
    //                    \- b3 - b4
    let setup = TestSetup::new();
    let chain = setup.import_chain(setup.chain.best_root(), 1..=5, 0);
    let fork_chain = setup.import_chain(chain[1], 3..=4, 1);
    assert_eq!(setup.update_best_block(), chain[4]);

    // `c4` is as high as `b4`
    setup.set_invalid_blocks(&[chain[4]]);
    assert_eq!(setup.update_best_block(), chain[3]);

    // `b4` is higher than `c3`
    setup.set_invalid_blocks(&[chain[3]]);
    assert_eq!(setup.update_best_block(), fork_chain[1]);

    // `b3` is as high as `c3`, and `c3` isn't on the best chain anymore
    setup.set_invalid_blocks(&[chain[3], fork_chain[1]]);
    assert_eq!(setup.update_best_block(), fork_chain[0]);
}

#[test]
fn invalid_final_block_is_an_error() {
    // genesis - c1 .. c8, the block at block offset `BLOCK_CONFIRMATION_DEPTH - 1` is final
    let setup = TestSetup::new();
    let chain = setup.import_chain(setup.chain.best_root(), 1..=8, 0);

    // `c5`
    setup.set_invalid_blocks(&[chain[4]]);
    assert_eq!(setup.update_best_block(), chain[3]);

    // `c4`
    setup.set_invalid_blocks(&[chain[3]]);
    assert_matches!(
        block_on(setup.block_import.update_best_block()),
        Err(SetBestBlockError::OutsideAcceptableRange)
    );
}

#[test]
fn block_on_top_of_invalid_block_is_rejected_until_it_is_valid_again() {
    // genesis - c1 -+- c2 - c3 - c4
    //               \- b2 - b3
    let setup = TestSetup::new();
    let chain = setup.import_chain(setup.chain.best_root(), 1..=3, 0);
    setup.set_invalid_blocks(&[chain[1]]);
    assert_eq!(setup.update_best_block(), chain[0]);
    let fork_chain = setup.import_chain(chain[0], 2..=3, 1);
    assert_eq!(setup.chain.best_root(), fork_chain[1]);

    // `c4` and `c3` are valid on their own, but `c2` is not
    let c4 = block(4, chain[2], 0);
    let error = setup.import(c4.clone()).unwrap_err();
    let ChildShardBlockImportError::InvalidAncestor {
        block_number: _,
        block_root,
        error: BlockVerificationError::InvalidProofOfTime,
    } = child_shard_error(&error)
    else {
        panic!("Unexpected error {error:?}");
    };
    assert_eq!(*block_root, chain[1]);

    setup.set_invalid_blocks(&[]);
    assert_eq!(setup.update_best_block(), fork_chain[1]);
    let c4 = setup.import(c4).unwrap();
    assert_eq!(setup.chain.best_root(), c4);
}

fn child_shard_error(error: &BlockImportError) -> &ChildShardBlockImportError {
    let BlockImportError::Custom { error } = error else {
        panic!("Unexpected error {error:?}");
    };
    error.downcast_ref().unwrap()
}
