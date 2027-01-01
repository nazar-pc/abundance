use ab_client_consensus_common::{ConsensusConstants, PotConsensusConstants};
use ab_core_primitives::block::header::{
    BlockHeaderConsensusInfo, BlockHeaderFixedConsensusParameters, BlockHeaderPrefix,
    BlockHeaderSeal, BlockHeaderWotsPlusCSeal, OwnedBlockHeaderConsensusParameters,
};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotOutput, SlotDuration, SlotNumber};
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::shard::{NumShards, ShardIndex};
use ab_core_primitives::solutions::{Solution, SolutionRange};
use std::num::{NonZeroU8, NonZeroU16, NonZeroU32, NonZeroU64};

// TODO: Review all values together before launch, many of them depend on each other
const CONSENSUS_CONSTANTS: ConsensusConstants = ConsensusConstants {
    // TODO: Reduced values just for testing to hit potential bugs sooner
    // With at least 70% of all space being honest, forks this deep are expected less than once in
    // 1000 years with up to 2.8 s of network delay at a block every 12 s
    // block_confirmation_depth: BlockNumber::from(200),
    block_confirmation_depth: BlockNumber::from(20),
    // TODO: Reduced values just for testing to hit potential bugs sooner
    // shard_confirmation_depth: BlockNumber::from(1080),
    shard_confirmation_depth: BlockNumber::from(108),
    block_authoring_delay: SlotNumber::from(4),
    pot: PotConsensusConstants {
        // TODO: Reduced values just for testing to hit potential bugs sooner
        // entropy_injection_interval: BlockNumber::from(100),
        // entropy_injection_lookback_depth: NonZeroU8::new(2).expect("Not zero; qed"),
        entropy_injection_interval: BlockNumber::from(20),
        entropy_injection_lookback_depth: NonZeroU8::new(1).expect("Not zero; qed"),
        entropy_injection_delay: SlotNumber::from(15),
    },
    // TODO: Reduced values just for testing to hit potential bugs sooner
    // retarget_interval: BlockNumber::from(200),
    retarget_interval: BlockNumber::from(90),
    // TODO: Increased value just for testing, more frequent blocks hit potential bugs sooner
    // slot_probability: (1, 12),
    slot_probability: (1, 2),
    slot_duration: SlotDuration::from_millis(1000),
    recent_segments: HistorySize::new(NonZeroU64::new(5).expect("Not zero; qed")),
    // Half of every sector, the most that odd piece offsets allow, which keeps the newest history
    // in as many plots as possible
    recent_history_fraction: (
        HistorySize::new(NonZeroU64::new(1).expect("Not zero; qed")),
        HistorySize::new(NonZeroU64::new(2).expect("Not zero; qed")),
    ),
    // TODO: Reduced value just for testing, smaller sectors are plotted faster
    // max_pieces_in_sector: NonZeroU16::new(1000).expect("Not zero; qed"),
    max_pieces_in_sector: NonZeroU16::new(100).expect("Not zero; qed"),
    max_block_timestamp_drift: BlockTimestamp::from_millis(30_000),
    // TODO: Reduced values just for testing to hit potential bugs sooner
    // shard_rotation_interval: BlockNumber::from(360),
    shard_rotation_interval: BlockNumber::from(36),
    // TODO: Reduced values just for testing to hit potential bugs sooner
    // shard_rotation_delay: BlockNumber::from(200),
    shard_rotation_delay: BlockNumber::from(20),
    min_beacon_chain_reference_depth: BlockNumber::from(2),
    max_beacon_chain_reference_depth: BlockNumber::from(8),
};

const {
    // The farmer RPC server keeps solutions for this many slots, so zero drops all of them
    assert!(u64::from(CONSENSUS_CONSTANTS.block_authoring_delay) > 0);
    // A previous PoT parameters change must take effect by the next injection block, which keeps
    // it and skips its own injection otherwise, this also rules out a zero interval
    assert!(
        u64::from(CONSENSUS_CONSTANTS.pot.entropy_injection_interval)
            > u64::from(CONSENSUS_CONSTANTS.pot.entropy_injection_delay)
    );
    // Entropy injected at or before the future slot of the block announcing it is never mixed in,
    // and one more slot avoids PoT reorgs on nodes that reach that slot before receiving the block
    assert!(
        u64::from(CONSENSUS_CONSTANTS.pot.entropy_injection_delay)
            > u64::from(CONSENSUS_CONSTANTS.block_authoring_delay) + 1
    );
    // The block that entropy is taken from must be confirmed by the injection block, such that all
    // chains that can still be extended share it and forks can't choose their entropy
    assert!(
        u64::from(CONSENSUS_CONSTANTS.pot.entropy_injection_interval)
            * u64::from(
                CONSENSUS_CONSTANTS
                    .pot
                    .entropy_injection_lookback_depth
                    .get()
            )
            >= u64::from(CONSENSUS_CONSTANTS.block_confirmation_depth)
    );
    // The interval that the solution range is derived from must be confirmed, such that all chains
    // that can still be extended have the same solution range at the same block number
    assert!(
        u64::from(CONSENSUS_CONSTANTS.retarget_interval)
            >= u64::from(CONSENSUS_CONSTANTS.block_confirmation_depth)
    );
    // Zero disables solution range adjustment
    assert!(u64::from(CONSENSUS_CONSTANTS.retarget_interval) > 0);
    assert!(u64::from(CONSENSUS_CONSTANTS.shard_rotation_interval) > 0);
    // With a delay of zero, the shard membership entropy source block of every block whose block
    // number is a multiple of the interval is that block itself, which isn't on the chain of its
    // parent
    assert!(u64::from(CONSENSUS_CONSTANTS.shard_rotation_delay) > 0);
    // The block that shard membership entropy is taken from must be confirmed when the rotation
    // starts, such that all chains that can still be extended agree on shard assignments and forks
    // can't choose them
    assert!(
        u64::from(CONSENSUS_CONSTANTS.shard_rotation_delay)
            >= u64::from(CONSENSUS_CONSTANTS.block_confirmation_depth)
    );
    // There must be beacon chain blocks that shard blocks can reference, and proof of time of shard
    // blocks extends a beacon chain block after the referenced one
    assert!(u64::from(CONSENSUS_CONSTANTS.min_beacon_chain_reference_depth) > 0);
    assert!(
        u64::from(CONSENSUS_CONSTANTS.min_beacon_chain_reference_depth)
            <= u64::from(CONSENSUS_CONSTANTS.max_beacon_chain_reference_depth)
    );
    // There must be at least two sets of farmers producing shard blocks before confirmation
    assert!(
        u64::from(CONSENSUS_CONSTANTS.shard_confirmation_depth)
            > u64::from(CONSENSUS_CONSTANTS.shard_rotation_interval)
    );
}

// TODO: Placeholder data structure, should probably be replaced with something else
pub(super) struct ChainSpec;

// TODO: Think harder about API here
impl ChainSpec {
    pub(super) fn new() -> Self {
        Self {}
    }

    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "Temporary while it is hardcoded"
    )]
    pub(super) fn name(&self) -> &str {
        // TODO: Proper name
        let _: &Self = self;
        "dev"
    }

    pub(super) fn consensus_constants(&self) -> &ConsensusConstants {
        // TODO: Use it
        let _: &Self = self;
        &CONSENSUS_CONSTANTS
    }

    // TODO: Should PoT external entropy be in consensus constants?
    pub(super) fn pot_external_entropy(&self) -> Option<&[u8]> {
        // TODO: Proper value
        let _: &Self = self;
        None
    }

    /// Genesis block with proof of time derived from `pot_external_entropy`.
    ///
    /// The genesis root commits to the external entropy, which farm commitments are bound to
    /// through it, so with entropy only known at launch nothing can be plotted before launch.
    pub(super) fn genesis_block(&self, pot_external_entropy: &[u8]) -> OwnedBeaconChainBlock {
        // TODO: Use it
        let _: &Self = self;
        // TODO: Constants need to be mixed into the genesis block somehow, such that they impact
        //  genesis hash
        let proof_of_time = PotOutput::from_external_entropy(pot_external_entropy);
        OwnedBeaconChainBlock::init([].into_iter(), [].into_iter(), &[])
            .expect("Values of the genesis block are valid; qed")
            .with_header(
                &BlockHeaderPrefix {
                    number: BlockNumber::ZERO,
                    shard_index: ShardIndex::BEACON_CHAIN,
                    padding_0: [0; _],
                    timestamp: BlockTimestamp::default(),
                    parent_root: BlockRoot::default(),
                    mmr_root: Blake3Hash::default(),
                },
                // TODO: Genesis state root must be the result of genesis block execution
                Blake3Hash::default(),
                &BlockHeaderConsensusInfo {
                    slot: SlotNumber::ZERO,
                    proof_of_time,
                    // The future slot of the genesis block is its slot
                    future_proof_of_time: proof_of_time,
                    solution: Solution::genesis_solution(),
                },
                &OwnedBlockHeaderConsensusParameters {
                    fixed_parameters: BlockHeaderFixedConsensusParameters {
                        // TODO: Genesis solution range should come from the chain spec. Nothing is
                        //  plotted before launch, so the production value is about 1 TiB worth of
                        //  pieces rather than 1000: large enough for blocks to be produced at a
                        //  sane rate while farmers start plotting, small enough for solution
                        //  range adjustment to catch up with the actual space quickly.
                        solution_range: SolutionRange::from_pieces(
                            1000,
                            CONSENSUS_CONSTANTS.slot_probability,
                        ),
                        // TODO: Genesis slot iterations should come from the chain spec
                        // About 1s on 6.2 GHz Raptor Lake CPU (14900KS)
                        // slot_iterations: NonZeroU32::new(206_557_520).expect("Not zero; qed"),
                        slot_iterations: NonZeroU32::new(256).expect("Not zero; qed"),
                        // TODO: Initial number of shards should come from the chain spec
                        num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN)
                            .expect("Values are statically known to be valid; qed"),
                    },
                    super_segment_root: None,
                    next_solution_range: None,
                    pot_parameters_change: None,
                },
            )
            .expect("Genesis header has beacon chain shard index and zero paddings; qed")
            .with_seal(BlockHeaderSeal::WotsPlusC(
                &BlockHeaderWotsPlusCSeal::default(),
            ))
    }
}
