use ab_aligned_buffer::OwnedAlignedBuffer;
use ab_aligned_buffer::alignment::Align4096;
use ab_client_api::{
    BeaconChainInfo, BlockDetails, ChainInfo, ChainSyncStatus, ReadBlockError, ShardSegmentRoot,
    ShardSegmentRootsError,
};
use ab_client_block_builder::BlockBuilder;
use ab_client_block_builder::beacon_chain::BeaconChainBlockBuilder;
use ab_client_consensus_common::super_segments::derive_super_segment_for_block;
use ab_client_consensus_common::{ConsensusConstants, PotConsensusConstants};
use ab_client_proof_of_time::PotNextSlotInput;
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::header::owned::OwnedBeaconChainHeader;
use ab_core_primitives::block::header::{
    BlockHeaderConsensusInfo, BlockHeaderFixedConsensusParameters, BlockHeaderPrefix,
    BlockHeaderSeal, BlockHeaderWotsPlusCSeal, OwnedBlockHeaderConsensusParameters,
    OwnedBlockHeaderSeal,
};
use ab_core_primitives::block::owned::{OwnedBeaconChainBlock, OwnedBeaconChainBlockUnsealed};
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{
    Piece, PieceOffset, PiecePosition, Record, RecordChunksRoot, RecordProof,
};
use ab_core_primitives::pos::PosSeed;
use ab_core_primitives::pot::{PotCheckpoints, PotOutput, SlotDuration, SlotNumber};
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, HistorySize, LastArchivedBlock, LocalSegmentIndex,
    RecordedHistorySegment, SegmentHeader, SegmentIndex, SegmentRoot, SuperSegment,
    SuperSegmentHeader, SuperSegmentIndex,
};
use ab_core_primitives::shard::{NumShards, ShardIndex};
use ab_core_primitives::solutions::{ShardRotationIndex, Solution, SolutionRange};
use ab_core_primitives::trees::BlockMerkleMountainRange;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealSecretSeed;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::auditing::audit_sector_sync;
use ab_farmer_components::farm_commitments::{FarmCommitments, ShardMembershipCommitments};
use ab_farmer_components::plotting::{
    CpuRecordsEncoder, PlotSectorOptions, PlottedSector, plot_sector,
};
use ab_farmer_components::seal_keys::{
    MemorySealKeysStorage, RealSealKeySubtrees, SealKeys, SealKeysWorker,
};
use ab_merkle_tree::blake3::BalancedMerkleTree;
use ab_proof_of_space::shim::ShimTable;
use ab_proof_of_space::{Table, TableGenerator};
use async_lock::{Mutex as AsyncMutex, Semaphore};
use cast_as::CastFrom;
use futures::executor::block_on;
use futures::join;
use std::num::{NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64};
use std::sync::Arc as StdArc;
use std::sync::atomic::AtomicBool;
use std::{iter, slice};
use triomphe::Arc;

pub(crate) const CONSENSUS_CONSTANTS: ConsensusConstants = ConsensusConstants {
    block_confirmation_depth: BlockNumber::from(5),
    shard_confirmation_depth: BlockNumber::from(2),
    block_authoring_delay: SlotNumber::from(4),
    pot: PotConsensusConstants {
        entropy_injection_interval: BlockNumber::from(20),
        entropy_injection_lookback_depth: NonZeroU8::MIN,
        entropy_injection_delay: SlotNumber::from(15),
    },
    retarget_interval: BlockNumber::from(10),
    slot_probability: (1, 2),
    slot_duration: SlotDuration::from_millis(1000),
    recent_segments: HistorySize::new(NonZeroU64::new(5).unwrap()),
    recent_history_fraction: (
        HistorySize::new(NonZeroU64::new(1).unwrap()),
        HistorySize::new(NonZeroU64::new(2).unwrap()),
    ),
    max_pieces_in_sector: NonZeroU16::MIN,
    max_block_timestamp_drift: BlockTimestamp::from_millis(30_000),
    shard_rotation_interval: BlockNumber::from(10),
    shard_rotation_delay: BlockNumber::from(5),
    min_beacon_chain_reference_depth: BlockNumber::from(2),
    max_beacon_chain_reference_depth: BlockNumber::from(8),
};

const SLOT_ITERATIONS: NonZeroU32 = NonZeroU32::new(16).unwrap();
/// Enough slots to find a solution for every block
const NUM_SLOTS: u64 = 64;

/// Segment of history whose pieces are the same except for their position.
///
/// It doesn't contain any blocks, which only archiving would notice.
#[derive(Debug)]
pub(crate) struct TestSegment {
    pub(crate) segment_root: SegmentRoot,
    /// Piece without record proof
    piece: Piece,
    record_proofs: Vec<RecordProof>,
}

impl TestSegment {
    pub(crate) fn new(erasure_coding: &ErasureCoding) -> Self {
        let mut piece = Piece::default();
        let mut parity_chunks = Record::new_boxed();
        erasure_coding
            .extend(&piece.record, &mut parity_chunks)
            .unwrap();
        piece.header.parity_chunks_root =
            RecordChunksRoot::from(BalancedMerkleTree::compute_root_only((), &parity_chunks));

        let record_roots = [*piece.record_root(); RecordedHistorySegment::NUM_PIECES];
        let segment_merkle_tree = BalancedMerkleTree::new_boxed((), &record_roots);
        let segment_root = SegmentRoot::from(segment_merkle_tree.root());
        piece.header.segment_root = segment_root;

        Self {
            segment_root,
            piece,
            record_proofs: segment_merkle_tree
                .all_proofs()
                .map(RecordProof::from)
                .collect(),
        }
    }

    /// Piece at `position` of the only segment of its super segment, which is what the empty
    /// segment proof corresponds to
    fn piece(&self, position: PiecePosition) -> Piece {
        let mut piece = self.piece.clone();
        piece.header.record_proof = self.record_proofs[usize::from(position)];
        piece
    }
}

/// Farm with a single sector plotted at history size one, solves and seals blocks of any shard
#[derive(Debug)]
pub(crate) struct TestFarm {
    seed: u8,
    genesis_root: BlockRoot,
    farm_commitments: FarmCommitments,
    erasure_coding: ErasureCoding,
    sector: OwnedAlignedBuffer<Align4096>,
    plotted_sector: PlottedSector,
}

impl TestFarm {
    /// Create a farm of the network with `genesis_root` of the beacon chain, whose history is
    /// `segment`. Different `seed`s result in different farms.
    pub(crate) fn new(
        seed: u8,
        genesis_root: BlockRoot,
        segment: &TestSegment,
        erasure_coding: &ErasureCoding,
    ) -> Self {
        let (shard_membership_commitments, seal_keys, _seal_keys_worker) =
            Self::seal_keys(seed, &genesis_root);
        let farm_commitments = FarmCommitments::new(
            shard_membership_commitments,
            &seal_keys.seal_key_commitments_root(),
        );

        let farm_commitments_root = &farm_commitments.farm_commitments_root();
        let farmer_protocol_info = FarmerProtocolInfo {
            history_size: HistorySize::ONE,
            max_pieces_in_sector: CONSENSUS_CONSTANTS.max_pieces_in_sector.get(),
            recent_segments: CONSENSUS_CONSTANTS.recent_segments,
            recent_history_fraction: CONSENSUS_CONSTANTS.recent_history_fraction,
        };
        let piece_index = SectorId::new(
            farm_commitments_root,
            SectorIndex::ZERO,
            farmer_protocol_info.history_size,
        )
        .derive_piece_index(
            PieceOffset::ZERO,
            farmer_protocol_info.history_size,
            farmer_protocol_info.max_pieces_in_sector,
            farmer_protocol_info.recent_segments,
            farmer_protocol_info.recent_history_fraction,
        );

        let mut sector = OwnedAlignedBuffer::EMPTY;
        let plotted_sector = block_on(plot_sector(PlotSectorOptions {
            farm_commitments_root,
            sector_index: SectorIndex::ZERO,
            piece_getter: &(piece_index, segment.piece(piece_index.position())),
            farmer_protocol_info,
            erasure_coding,
            pieces_in_sector: farmer_protocol_info.max_pieces_in_sector,
            sector_output: &mut sector,
            downloading_semaphore: None,
            recovery_semaphore: &StdArc::new(Semaphore::new(1)),
            encoding_semaphore: None,
            records_encoder: &mut CpuRecordsEncoder::<ShimTable>::new(
                slice::from_ref(&ShimTable::generator()),
                erasure_coding,
                &AsyncMutex::default(),
            ),
            abort_early: &AtomicBool::new(false),
        }))
        .unwrap();

        Self {
            seed,
            genesis_root,
            farm_commitments,
            erasure_coding: erasure_coding.clone(),
            sector,
            plotted_sector,
        }
    }

    /// Find a solution for `slot`, there is none if the audited s-bucket is empty
    pub(crate) fn solve(
        &self,
        slot: SlotNumber,
        proof_of_time: PotOutput,
        shard_rotation_index: ShardRotationIndex,
    ) -> Option<Solution> {
        let table_generator = ShimTable::generator();

        audit_sector_sync(
            &self.farm_commitments,
            shard_rotation_index,
            &proof_of_time.derive_global_challenge(slot),
            SolutionRange::MAX,
            CONSENSUS_CONSTANTS.max_pieces_in_sector.get(),
            &*self.sector,
            &self.plotted_sector.sector_metadata,
        )
        .unwrap()?
        .solution_candidates
        .into_solutions(&self.erasure_coding, |seed: &PosSeed| {
            table_generator.create_proofs(seed)
        })
        .unwrap()
        .next()
        .map(Result::unwrap)
    }

    /// Seal `pre_seal_hash`, always with the first seal key
    pub(crate) async fn seal(&self, pre_seal_hash: &Blake3Hash) -> OwnedBlockHeaderSeal {
        let (_shard_membership_commitments, mut seal_keys, seal_keys_worker) =
            Self::seal_keys(self.seed, &self.genesis_root);

        // Seal keys are dropped after sealing, which stops the worker
        let (seal, worker_result) = join!(
            async move { seal_keys.seal(pre_seal_hash).await },
            seal_keys_worker.run()
        );
        worker_result.unwrap();

        OwnedBlockHeaderSeal::WotsPlusC(seal.unwrap())
    }

    /// Shard membership commitments and new seal keys of the farm with `seed`
    fn seal_keys(
        seed: u8,
        genesis_root: &BlockRoot,
    ) -> (
        ShardMembershipCommitments,
        SealKeys,
        SealKeysWorker<MemorySealKeysStorage>,
    ) {
        let shard_membership_commitments = ShardMembershipCommitments::new(
            &ShardMembershipCommitmentsSeed::new([seed; _]),
            genesis_root,
        );
        let storage = MemorySealKeysStorage::default();
        SealKeys::create(&storage).unwrap();
        let (seal_keys, seal_keys_worker) = SealKeys::new(
            storage,
            &WotsPlusCSealSecretSeed::new([seed; _]),
            &shard_membership_commitments.seal_key_hashing_keys(),
            RealSealKeySubtrees::new(1).unwrap(),
        )
        .unwrap();

        (shard_membership_commitments, seal_keys, seal_keys_worker)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct NotSyncing;

impl ChainSyncStatus for NotSyncing {
    fn target_block_number(&self) -> BlockNumber {
        BlockNumber::ZERO
    }

    fn is_syncing(&self) -> bool {
        false
    }

    fn is_offline(&self) -> bool {
        false
    }
}

/// Mock of [`BeaconChainInfo`] with a single chain, whose history is a single segment that block 1
/// includes.
///
/// Methods that are not needed by tests are not implemented.
#[derive(Debug, Clone)]
pub(crate) struct MockBeaconChain {
    /// Headers with the MMR with the block, from the genesis block to the best block
    blocks: Vec<(OwnedBeaconChainHeader, Arc<BlockMerkleMountainRange>)>,
    segment_header: SegmentHeader,
    super_segment_header: Option<SuperSegmentHeader>,
}

impl ChainInfo<OwnedBeaconChainBlock> for MockBeaconChain {
    fn best_root(&self) -> BlockRoot {
        *self.best_header().root()
    }

    fn best_header(&self) -> OwnedBeaconChainHeader {
        self.blocks.last().unwrap().0.clone()
    }

    fn best_header_with_details(&self) -> (OwnedBeaconChainHeader, BlockDetails) {
        let (header, mmr_with_block) = self.blocks.last().unwrap();

        (
            header.clone(),
            BlockDetails {
                mmr_with_block: Arc::clone(mmr_with_block),
                system_contract_states: Arc::from(Vec::new()),
            },
        )
    }

    fn ancestor_header(
        &self,
        ancestor_block_number: BlockNumber,
        descendant_block_root: &BlockRoot,
    ) -> Option<OwnedBeaconChainHeader> {
        self.blocks
            .iter()
            .map(|(header, _mmr)| header)
            .rev()
            .skip_while(|header| *header.root() != *descendant_block_root)
            .find(|header| header.header().prefix.number == ancestor_block_number)
            .cloned()
    }

    fn header(&self, _block_root: &BlockRoot) -> Option<OwnedBeaconChainHeader> {
        unimplemented!()
    }

    fn fork_tip_headers(&self) -> Vec<OwnedBeaconChainHeader> {
        unimplemented!()
    }

    fn header_with_details(
        &self,
        _block_root: &BlockRoot,
    ) -> Option<(OwnedBeaconChainHeader, BlockDetails)> {
        unimplemented!()
    }

    async fn block(
        &self,
        _block_root: &BlockRoot,
    ) -> Result<OwnedBeaconChainBlock, ReadBlockError> {
        unimplemented!()
    }

    fn last_segment_header(&self) -> Option<SegmentHeader> {
        unimplemented!()
    }

    fn get_segment_header(&self, segment_index: LocalSegmentIndex) -> Option<SegmentHeader> {
        (segment_index == LocalSegmentIndex::ZERO).then_some(self.segment_header)
    }

    fn segment_headers_for_block(&self, block_number: BlockNumber) -> Vec<SegmentHeader> {
        if block_number == BlockNumber::ONE {
            vec![self.segment_header]
        } else {
            Vec::new()
        }
    }
}

impl BeaconChainInfo for MockBeaconChain {
    fn shard_segment_roots(
        &self,
        _ancestor_block_number: BlockNumber,
        _descendant_block_root: &BlockRoot,
    ) -> Result<Arc<[ShardSegmentRoot]>, ShardSegmentRootsError> {
        unimplemented!()
    }

    fn last_super_segment_header(&self) -> Option<SuperSegmentHeader> {
        unimplemented!()
    }

    fn previous_super_segment_header(
        &self,
        block_number: BlockNumber,
    ) -> Option<SuperSegmentHeader> {
        self.super_segment_header
            .filter(|_super_segment_header| block_number > BlockNumber::ONE)
    }

    fn get_super_segment_header(
        &self,
        _super_segment_index: SuperSegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        unimplemented!()
    }

    fn get_super_segment_header_for_segment_index(
        &self,
        segment_index: SegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        self.super_segment_header
            .filter(|_super_segment_header| segment_index == SegmentIndex::ZERO)
    }

    fn shard_max_local_segment_index(&self, _shard_index: ShardIndex) -> Option<LocalSegmentIndex> {
        unimplemented!()
    }
}

impl MockBeaconChain {
    /// Create a chain with the genesis block only, whose proof of time is the default one
    pub(crate) fn new(segment: &TestSegment, slot_iterations: NonZeroU32) -> Self {
        let genesis_block = OwnedBeaconChainBlock::init(iter::empty(), iter::empty(), &[])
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
                        slot_iterations,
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
            ));
        let mut chain = Self {
            blocks: Vec::new(),
            segment_header: SegmentHeader {
                index: LocalSegmentIndex::ZERO.into(),
                root: segment.segment_root,
                prev_segment_header_hash: Blake3Hash::default(),
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::ZERO.into(),
                    archived_progress: ArchivedBlockProgress::new_complete(),
                },
            },
            super_segment_header: None,
        };
        chain.add_block(&genesis_block, None);

        chain
    }

    pub(crate) fn genesis_root(&self) -> BlockRoot {
        *self.blocks[0].0.root()
    }

    /// Add `block`, which becomes the best one, with the super segment it creates
    pub(crate) fn add_block(
        &mut self,
        block: &OwnedBeaconChainBlock,
        maybe_super_segment: Option<&SuperSegment>,
    ) {
        let mut mmr = self.blocks.last().map_or_default(|(_header, mmr)| **mmr);
        assert!(mmr.add_leaf(&block.header.root()));

        self.blocks.push((block.header.clone(), Arc::new(mmr)));
        if let Some(super_segment) = maybe_super_segment {
            self.super_segment_header.replace(super_segment.header);
        }
    }
}

/// Checkpoints of slots `1..=num_slots` after the genesis block with default proof of time
pub(crate) fn checkpoints_chain(
    slot_iterations: NonZeroU32,
    num_slots: usize,
) -> Vec<PotCheckpoints> {
    let pot_verifier = PotVerifier::new(100);
    let mut pot_input = PotNextSlotInput::derive(
        slot_iterations,
        SlotNumber::ZERO,
        PotOutput::default(),
        &None,
    );

    iter::repeat_with(|| {
        let checkpoints = pot_verifier
            .get_checkpoints(pot_input.slot_iterations, pot_input.seed)
            .unwrap();
        pot_input = PotNextSlotInput::derive(
            pot_input.slot_iterations,
            pot_input.slot,
            checkpoints.output(),
            &None,
        );
        checkpoints
    })
    .take(num_slots)
    .collect()
}

/// Beacon chain with a farm that produces its blocks
pub(crate) struct TestBeaconChain {
    pub(crate) erasure_coding: ErasureCoding,
    pub(crate) segment: TestSegment,
    /// Checkpoints of slots from 1 on
    checkpoints: Vec<PotCheckpoints>,
    pub(crate) chain: MockBeaconChain,
    pub(crate) farm: TestFarm,
}

impl TestBeaconChain {
    pub(crate) fn new() -> Self {
        let erasure_coding = ErasureCoding::new();
        let segment = TestSegment::new(&erasure_coding);
        let chain = MockBeaconChain::new(&segment, SLOT_ITERATIONS);
        let farm = TestFarm::new(1, chain.genesis_root(), &segment, &erasure_coding);

        Self {
            erasure_coding,
            segment,
            checkpoints: checkpoints_chain(SLOT_ITERATIONS, usize::cast_from(NUM_SLOTS)),
            chain,
            farm,
        }
    }

    /// Checkpoints of slots after `parent_future_slot` up to `future_slot`
    pub(crate) fn checkpoints(
        &self,
        parent_future_slot: SlotNumber,
        future_slot: SlotNumber,
    ) -> &[PotCheckpoints] {
        &self.checkpoints[usize::cast_from(u64::from(parent_future_slot))
            ..usize::cast_from(u64::from(future_slot))]
    }

    /// Find the first solution for a slot from `first_slot` on, returns it with the slot and its
    /// proof of time
    pub(crate) fn solve(&self, first_slot: SlotNumber) -> (SlotNumber, PotOutput, Solution) {
        (first_slot..)
            .find_map(|slot| {
                let proof_of_time = self.checkpoints(slot - SlotNumber::ONE, slot)[0].output();
                let solution = self
                    .farm
                    .solve(slot, proof_of_time, ShardRotationIndex::ZERO)?;

                Some((slot, proof_of_time, solution))
            })
            .unwrap()
    }

    /// Build a valid child of the best block
    pub(crate) fn build_block(&self) -> OwnedBeaconChainBlock {
        let (parent_header, parent_block_details) = self.chain.best_header_with_details();
        let parent_header = parent_header.header();
        let parent_slot = parent_header.consensus_info.slot;
        let block_authoring_delay = CONSENSUS_CONSTANTS.block_authoring_delay;

        let (slot, proof_of_time, solution) = self.solve(parent_slot + SlotNumber::ONE);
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

    /// Add `block` that extends the best block without verifying it
    pub(crate) fn add_block(&mut self, block: &OwnedBeaconChainBlock) {
        let maybe_super_segment = derive_super_segment_for_block(
            &self.chain,
            self.chain.best_header().header().prefix.number,
            &self.chain.best_root(),
            CONSENSUS_CONSTANTS.block_confirmation_depth,
            CONSENSUS_CONSTANTS.shard_confirmation_depth,
        )
        .unwrap();
        self.chain.add_block(block, maybe_super_segment.as_ref());
    }

    /// Verifier that knows proof of time of all slots already
    pub(crate) fn pot_verifier(&self) -> PotVerifier {
        let pot_verifier = PotVerifier::new(1000);
        let mut output = PotOutput::default();
        for (slot, checkpoints) in (SlotNumber::ZERO..).zip(&self.checkpoints) {
            let pot_input = PotNextSlotInput::derive(SLOT_ITERATIONS, slot, output, &None);
            pot_verifier.inject_verified_checkpoints(
                pot_input.seed,
                pot_input.slot_iterations,
                *checkpoints,
            );
            output = checkpoints.output();
        }

        pot_verifier
    }
}

/// Everything a beacon chain block is made from except the seal, to be changed and sealed again
pub(crate) struct BeaconChainBlockParts {
    pub(crate) first_local_segment_index: LocalSegmentIndex,
    pub(crate) segment_roots: Vec<SegmentRoot>,
    pub(crate) checkpoints: Vec<PotCheckpoints>,
    pub(crate) prefix: BlockHeaderPrefix,
    pub(crate) state_root: Blake3Hash,
    pub(crate) consensus_info: BlockHeaderConsensusInfo,
    pub(crate) consensus_parameters: OwnedBlockHeaderConsensusParameters,
}

impl BeaconChainBlockParts {
    pub(crate) fn new(block: &OwnedBeaconChainBlock) -> Self {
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

    pub(crate) fn unsealed(&self) -> OwnedBeaconChainBlockUnsealed {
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

    pub(crate) fn seal(&self, farm: &TestFarm) -> OwnedBeaconChainBlock {
        let unsealed = self.unsealed();
        let seal = block_on(farm.seal(&unsealed.pre_seal_hash()));
        unsealed.with_seal(seal.as_ref())
    }
}
