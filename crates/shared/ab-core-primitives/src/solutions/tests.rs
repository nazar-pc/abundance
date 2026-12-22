use crate::block::header::{
    BlockHeaderSeal, BlockHeaderSealType, BlockHeaderWotsPlusCSeal, SealKeyCommitmentProof,
};
use crate::block::{BlockNumber, BlockRoot};
use crate::farm_commitments::{
    FarmCommitmentsHashingKeys, SealKeyHashingKeys, ShardMembershipCommitmentChain,
    ShardMembershipCommitmentsSeed,
};
use crate::hashes::Blake3Hash;
use crate::pieces::{PieceIndex, PieceOffset, PiecePosition, RecordProof, RecordRoot};
use crate::replot_schedule::{
    ReplotPeriodEntropy, ReplotPeriodIndex, ReplotPositionKey, ReplotSchedule, SectorValidityError,
};
use crate::sectors::SectorIndex;
use crate::segments::{
    HistorySize, LocalSegmentIndex, RecordedHistorySegment, SegmentIndex, SegmentPosition,
    SegmentRoot, ShardSegmentRootWithPosition, SuperSegment, SuperSegmentHeader, SuperSegmentIndex,
    SuperSegmentRoot,
};
use crate::shard::ShardIndex;
use crate::solutions::{
    FarmCommitmentsRoot, ShardMembershipCommitment, ShardMembershipCommitmentProof,
    ShardRotationIndex, Solution, SolutionVerifyError, SolutionVerifyPieceParams,
};
use crate::trees::{SealKeyCommitmentsMerkleTree, ShardMembershipCommitmentsMerkleTree};
use crate::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSecretSeed,
};
use ab_merkle_tree::blake3::BalancedMerkleTree;
use blake3::OUT_LEN;
use core::array;
use core::num::NonZeroU64;

const GENESIS_ROOT: BlockRoot = BlockRoot::new(Blake3Hash::new([6; _]));
const MAX_PIECES_IN_SECTOR: u16 = 1000;
const RECENT_SEGMENTS: HistorySize = HistorySize::new(NonZeroU64::new(5).unwrap());
const RECENT_HISTORY_FRACTION: (HistorySize, HistorySize) = (
    HistorySize::new(NonZeroU64::new(1).unwrap()),
    HistorySize::new(NonZeroU64::new(5).unwrap()),
);
/// Large enough for some pieces to be picked from recent history only
const HISTORY_SIZE: HistorySize = HistorySize::new(NonZeroU64::new(60).unwrap());
/// Max segment index of the super segment before the one with the last segments of history
const PREVIOUS_MAX_SEGMENT_INDEX: SegmentIndex = SegmentIndex::from(56);
/// Farm commitments root of solutions in piece verification tests, which only needs it to be the
/// same everywhere
const FARM_COMMITMENTS_ROOT: FarmCommitmentsRoot = FarmCommitmentsRoot::new([7; _]);
/// Entropy of every replot period
const PERIOD_ENTROPY: ReplotPeriodEntropy = ReplotPeriodEntropy::new([8; _]);
const GRACE_BLOCKS: BlockNumber = BlockNumber::from(10);
const BLOCK_NUMBER: BlockNumber = BlockNumber::from(100);

/// A segment with arbitrary record roots instead of the ones of actual records, which is enough
/// for piece verification
struct TestSegment {
    shard_index: ShardIndex,
    local_segment_index: LocalSegmentIndex,
    record_roots: [[u8; OUT_LEN]; RecordedHistorySegment::NUM_PIECES],
    root: SegmentRoot,
    record_proofs: Vec<RecordProof>,
}

impl TestSegment {
    fn new(shard_index: ShardIndex, local_segment_index: u64, seed: u8) -> Self {
        let record_roots = array::from_fn(|position| {
            let mut record_root = [seed; _];
            record_root[0] = position as u8;
            record_root
        });
        let merkle_tree =
            BalancedMerkleTree::<{ RecordedHistorySegment::NUM_PIECES }>::new((), &record_roots);

        Self {
            shard_index,
            local_segment_index: LocalSegmentIndex::from(local_segment_index),
            record_roots,
            root: SegmentRoot::from(merkle_tree.root()),
            record_proofs: merkle_tree.all_proofs().map(RecordProof::from).collect(),
        }
    }
}

/// Super segment with `segments` after the one with `previous_max_segment_index`
fn new_super_segment(
    previous_max_segment_index: SegmentIndex,
    segments: &[TestSegment],
) -> SuperSegment {
    SuperSegment::new(
        &SuperSegmentHeader {
            index: SuperSegmentIndex::ONE.into(),
            root: SuperSegmentRoot::default(),
            prev_super_segment_header_hash: Blake3Hash::default(),
            max_segment_index: previous_max_segment_index.into(),
            target_beacon_chain_block_number: BlockNumber::ONE.into(),
            num_segments: 1,
        },
        BlockNumber::from(10),
        segments
            .iter()
            .zip(0..)
            .map(|(segment, segment_position)| ShardSegmentRootWithPosition {
                shard_index: segment.shard_index,
                segment_position: SegmentPosition::from(segment_position),
                local_segment_index: segment.local_segment_index,
                segment_root: segment.root,
            })
            .collect(),
    )
    .unwrap()
}

fn replot_schedule() -> ReplotSchedule {
    ReplotSchedule::new(GRACE_BLOCKS).unwrap()
}

/// Seal with a seal key of the farm with `shard_membership_commitments_root`, whose seal key
/// commitments root is returned too, the siblings of the public key of the seal key are arbitrary
fn seal(
    shard_membership_commitments_root: &[u8; ShardMembershipCommitment::SIZE],
    pre_seal_hash: &Blake3Hash,
) -> (BlockHeaderWotsPlusCSeal, [u8; WotsPlusCSealPublicKey::SIZE]) {
    let hashing_keys = SealKeyHashingKeys::derive(&GENESIS_ROOT, shard_membership_commitments_root);
    let secret_seed = WotsPlusCSealSecretSeed::new([3; _]);
    let key_index = WotsPlusCSealKeyIndex::new(5).unwrap();
    let seal = BlockHeaderWotsPlusCSeal {
        key_index,
        path: SealKeyCommitmentProof::default(),
        signature: secret_seed
            .sign(&hashing_keys.wots_public_seed, key_index, pre_seal_hash)
            .unwrap(),
    };
    let seal_key_commitments_root = SealKeyCommitmentsMerkleTree::root_from_proof(
        &hashing_keys.seal_key_commitments_tree_key,
        &seal.path,
        usize::from(key_index),
        *secret_seed
            .public_key(&hashing_keys.wots_public_seed, key_index)
            .as_bytes(),
    )
    .unwrap();

    (seal, seal_key_commitments_root)
}

/// Sector index whose replot point in the period of [`HISTORY_SIZE`] is [`HISTORY_SIZE`] with
/// `farm_commitments_root`
fn sector_index(farm_commitments_root: &FarmCommitmentsRoot) -> SectorIndex {
    let replot_position_key = ReplotPositionKey::derive(farm_commitments_root);

    (0..=u16::MAX)
        .map(SectorIndex::from)
        .find(|&sector_index| {
            replot_position_key.replot_point(
                sector_index,
                ReplotPeriodIndex::from_history_size(HISTORY_SIZE),
                &PERIOD_ENTROPY,
            ) == HISTORY_SIZE
        })
        .unwrap()
}

fn verify_piece_params(super_segment_header: &SuperSegmentHeader) -> SolutionVerifyPieceParams {
    SolutionVerifyPieceParams {
        max_pieces_in_sector: MAX_PIECES_IN_SECTOR,
        super_segment_root: super_segment_header.root,
        num_segments: super_segment_header.num_segments,
        max_segment_index: super_segment_header.max_segment_index.as_inner(),
        recent_segments: RECENT_SEGMENTS,
        recent_history_fraction: RECENT_HISTORY_FRACTION,
        replot_schedule: replot_schedule(),
        current_history_size: HISTORY_SIZE,
        block_number: BLOCK_NUMBER,
        period_entropy: Some(PERIOD_ENTROPY),
        // The next period hasn't started
        next_period_entropy: None,
        replot_point_block_number: None,
    }
}

/// Solution that uses the piece at `piece_position` of the segment at `segment_position` in the
/// super segment
fn solution_for_piece(
    solution: &Solution,
    super_segment: &SuperSegment,
    segments: &[TestSegment],
    segment_position: SegmentPosition,
    piece_position: PiecePosition,
) -> Solution {
    let segment = &segments[u32::from(segment_position) as usize];

    Solution {
        piece_shard_index: segment.shard_index,
        piece_local_segment_index: segment.local_segment_index,
        segment_root: segment.root,
        segment_proof: super_segment.proof_for_segment(segment_position).unwrap(),
        record_root: RecordRoot::from(segment.record_roots[usize::from(piece_position)]),
        record_proof: segment.record_proofs[usize::from(piece_position)],
        ..*solution
    }
}

/// Piece offsets of a sector with `farm_commitments_root` at which pieces of `segment_index` are
/// required, with the piece indices.
///
/// The first is in the part of the sector with pieces from recent history only, the second is not.
fn piece_offsets(
    solution: &Solution,
    farm_commitments_root: &FarmCommitmentsRoot,
    segment_index: SegmentIndex,
) -> [(PieceOffset, PieceIndex); 2] {
    let sector_id = solution.sector_id(farm_commitments_root);
    let find_piece_offset = |recent_history_only: bool| {
        (PieceOffset::ZERO..)
            .take(usize::from(MAX_PIECES_IN_SECTOR))
            // Odd piece offsets in the first `2 * MAX_PIECES_IN_SECTOR / 5` (the recent history
            // fraction) of the sector, see `SectorId::derive_piece_index()`
            .filter(|&piece_offset| {
                let piece_offset = u16::from(piece_offset);
                (piece_offset < 2 * MAX_PIECES_IN_SECTOR / 5 && piece_offset % 2 == 1)
                    == recent_history_only
            })
            .find_map(|piece_offset| {
                let piece_index = sector_id.derive_piece_index(
                    piece_offset,
                    solution.history_size,
                    MAX_PIECES_IN_SECTOR,
                    RECENT_SEGMENTS,
                    RECENT_HISTORY_FRACTION,
                );

                (piece_index.segment_index() == segment_index)
                    .then_some((piece_offset, piece_index))
            })
            .unwrap()
    };

    [find_piece_offset(true), find_piece_offset(false)]
}

#[test]
fn verify_piece() {
    // Segments of different shards in one super segment, which contains the last segments of
    // history
    let segments = [
        TestSegment::new(ShardIndex::BEACON_CHAIN, 40, 1),
        TestSegment::new(ShardIndex::new(1).unwrap(), 7, 2),
        TestSegment::new(ShardIndex::BEACON_CHAIN, 41, 3),
    ];
    let super_segment = new_super_segment(PREVIOUS_MAX_SEGMENT_INDEX, &segments);
    let params = verify_piece_params(&super_segment.header);
    assert_eq!(
        super_segment.header.max_segment_index.as_inner(),
        HISTORY_SIZE.segment_index()
    );

    // A super segment that doesn't contain any segments of the above
    let other_segments = [TestSegment::new(ShardIndex::BEACON_CHAIN, 42, 4)];
    let other_super_segment = new_super_segment(
        super_segment.header.max_segment_index.as_inner(),
        &other_segments,
    );
    let other_params = verify_piece_params(&other_super_segment.header);

    let solution = Solution {
        history_size: HISTORY_SIZE,
        sector_index: sector_index(&FARM_COMMITMENTS_ROOT),
        ..Solution::genesis_solution()
    };
    // Piece offsets don't change the sector ID
    let sector_id = solution.sector_id(&FARM_COMMITMENTS_ROOT);

    // The farm commitments root is recomputed with the seal first, which this one doesn't recover
    assert_eq!(
        solution.verify_piece(
            &GENESIS_ROOT,
            ShardRotationIndex::ZERO,
            BlockHeaderSeal::WotsPlusC(&BlockHeaderWotsPlusCSeal::default()),
            &Blake3Hash::default(),
            &params
        ),
        Err(SolutionVerifyError::InvalidSeal)
    );

    for segment_position in (0..segments.len() as u32).map(SegmentPosition::from) {
        let segment_index = PREVIOUS_MAX_SEGMENT_INDEX
            + SegmentIndex::ONE
            + SegmentIndex::from(u64::from(segment_position));

        for (piece_offset, piece_index) in
            piece_offsets(&solution, &FARM_COMMITMENTS_ROOT, segment_index)
        {
            let solution = Solution {
                piece_offset,
                ..solution
            };
            let piece_position = piece_index.position();

            let correct_solution = solution_for_piece(
                &solution,
                &super_segment,
                &segments,
                segment_position,
                piece_position,
            );
            assert_eq!(
                correct_solution.verify_piece_inner(&sector_id, &FARM_COMMITMENTS_ROOT, &params),
                Ok(())
            );

            // A piece at the same position, but in a different segment of the same super segment
            for other_segment_position in (0..segments.len() as u32)
                .map(SegmentPosition::from)
                .filter(|&other_segment_position| other_segment_position != segment_position)
            {
                let other_solution = solution_for_piece(
                    &solution,
                    &super_segment,
                    &segments,
                    other_segment_position,
                    piece_position,
                );
                assert_eq!(
                    other_solution.verify_piece_inner(&sector_id, &FARM_COMMITMENTS_ROOT, &params),
                    Err(SolutionVerifyError::SegmentNotInSuperSegment)
                );
            }

            // A super segment that doesn't contain the segment of the piece
            assert_eq!(
                correct_solution.verify_piece_inner(
                    &sector_id,
                    &FARM_COMMITMENTS_ROOT,
                    &other_params
                ),
                Err(SolutionVerifyError::PieceSegmentNotInSuperSegment {
                    segment_index,
                    max_segment_index: other_super_segment.header.max_segment_index.as_inner(),
                    num_segments: 1,
                })
            );
            // Even with a piece from it at the same position
            let other_solution = solution_for_piece(
                &solution,
                &other_super_segment,
                &other_segments,
                SegmentPosition::ZERO,
                piece_position,
            );
            assert_eq!(
                other_solution.verify_piece_inner(
                    &sector_id,
                    &FARM_COMMITMENTS_ROOT,
                    &other_params
                ),
                Err(SolutionVerifyError::PieceSegmentNotInSuperSegment {
                    segment_index,
                    max_segment_index: other_super_segment.header.max_segment_index.as_inner(),
                    num_segments: 1,
                })
            );
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Signs with a seal key and recovers its public key, too slow under Miri"
)]
fn verify_piece_replot_schedule() {
    let segments = [TestSegment::new(ShardIndex::BEACON_CHAIN, 40, 1)];
    let super_segment = new_super_segment(PREVIOUS_MAX_SEGMENT_INDEX, &segments);
    let params = verify_piece_params(&super_segment.header);
    let shard_rotation_index = ShardRotationIndex::from(7);
    let pre_seal_hash = Blake3Hash::new([4; _]);
    let shard_membership_commitments_root = Solution::genesis_solution()
        .shard_membership_commitments_root(
            &FarmCommitmentsHashingKeys::derive(&GENESIS_ROOT),
            shard_rotation_index,
        );
    let (seal, _seal_key_commitments_root) =
        seal(&shard_membership_commitments_root, &pre_seal_hash);
    let seal = BlockHeaderSeal::WotsPlusC(&seal);
    let farm_commitments_root = Solution::genesis_solution()
        .farm_commitments_root(&GENESIS_ROOT, shard_rotation_index, seal, &pre_seal_hash)
        .unwrap();
    let solution = Solution {
        history_size: HISTORY_SIZE,
        sector_index: sector_index(&farm_commitments_root),
        ..Solution::genesis_solution()
    };
    let segment_index = PREVIOUS_MAX_SEGMENT_INDEX + SegmentIndex::ONE;
    let [(piece_offset, piece_index), _] =
        piece_offsets(&solution, &farm_commitments_root, segment_index);
    let solution = solution_for_piece(
        &Solution {
            piece_offset,
            ..solution
        },
        &super_segment,
        &segments,
        SegmentPosition::ZERO,
        piece_index.position(),
    );

    assert_eq!(
        solution.verify_piece(
            &GENESIS_ROOT,
            shard_rotation_index,
            seal,
            &pre_seal_hash,
            &params
        ),
        Ok(())
    );

    let future_history_size = HistorySize::new(NonZeroU64::new(61).unwrap());
    assert_eq!(
        Solution {
            history_size: future_history_size,
            ..solution
        }
        .verify_piece(
            &GENESIS_ROOT,
            shard_rotation_index,
            seal,
            &pre_seal_hash,
            &params
        ),
        Err(SolutionVerifyError::FutureHistorySize {
            current: HISTORY_SIZE,
            solution: future_history_size,
        })
    );

    // Replot points are derived from the same farm commitments root as the sector, with the root
    // that a seal with another path recovers the sector index has another replot point
    let BlockHeaderSeal::WotsPlusC(seal) = seal;
    let mut other_seal = *seal;
    other_seal.path[0][0] ^= 1;
    let other_seal = BlockHeaderSeal::WotsPlusC(&other_seal);
    let other_farm_commitments_root = solution.farm_commitments_root(
        &GENESIS_ROOT,
        shard_rotation_index,
        other_seal,
        &pre_seal_hash,
    );
    assert!(other_farm_commitments_root.is_some());
    assert_ne!(other_farm_commitments_root, Some(farm_commitments_root));
    assert_eq!(
        solution.verify_piece(
            &GENESIS_ROOT,
            shard_rotation_index,
            other_seal,
            &pre_seal_hash,
            &params
        ),
        Err(SolutionVerifyError::InvalidSector {
            error: SectorValidityError::NotAtReplotPoint {
                history_size: HISTORY_SIZE,
            },
        })
    );
}

#[test]
fn shard_rotation_index_from_block_number() {
    let shard_rotation_interval = BlockNumber::from(4);
    let shard_rotation_delay = BlockNumber::from(2);

    for (block_number, expected_shard_rotation_index) in [
        (0, 0),
        (1, 0),
        (5, 0),
        (6, 1),
        (9, 1),
        (10, 2),
        (11, 2),
        (14, 3),
    ] {
        let shard_rotation_index = ShardRotationIndex::from_block_number(
            BlockNumber::from(block_number),
            shard_rotation_interval,
            shard_rotation_delay,
        );
        assert_eq!(
            shard_rotation_index,
            ShardRotationIndex::from(expected_shard_rotation_index),
            "Block number {block_number}"
        );
        assert_eq!(
            shard_rotation_index.entropy_source_block_number(shard_rotation_interval),
            BlockNumber::from(expected_shard_rotation_index * 4),
            "Block number {block_number}"
        );
    }
}

#[test]
fn shard_rotation_index_shard_membership_commitment() {
    let chain_length = u64::from(ShardMembershipCommitment::CHAIN_LENGTH);
    let num_chains = u64::try_from(ShardMembershipCommitment::NUM_CHAINS).unwrap();

    for (shard_rotation_index, expected_chain_index, expected_index) in [
        (0, 0, ShardMembershipCommitment::CHAIN_LENGTH - 1),
        (1, 0, ShardMembershipCommitment::CHAIN_LENGTH - 2),
        (chain_length - 1, 0, 0),
        (chain_length, 1, ShardMembershipCommitment::CHAIN_LENGTH - 1),
        (
            chain_length + 1,
            1,
            ShardMembershipCommitment::CHAIN_LENGTH - 2,
        ),
        (chain_length * num_chains - 1, u8::MAX, 0),
        // Wraps around after all chains are used
        (
            chain_length * num_chains,
            0,
            ShardMembershipCommitment::CHAIN_LENGTH - 1,
        ),
        (
            chain_length * num_chains + chain_length + 2,
            1,
            ShardMembershipCommitment::CHAIN_LENGTH - 3,
        ),
    ] {
        let shard_rotation_index = ShardRotationIndex::from(shard_rotation_index);
        assert_eq!(
            shard_rotation_index.shard_membership_commitment_chain_index(),
            expected_chain_index,
            "Shard rotation index {shard_rotation_index}"
        );
        assert_eq!(
            shard_rotation_index.shard_membership_commitment_index(),
            expected_index,
            "Shard rotation index {shard_rotation_index}"
        );
    }
}

#[test]
fn solution_size() {
    assert_eq!(size_of::<Solution>(), 1832);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Signs with a seal key and recovers its public key repeatedly, too slow under Miri"
)]
fn farm_commitments_root() {
    let shard_membership_commitments_seed = ShardMembershipCommitmentsSeed::new([1; _]);
    let solution = Solution {
        history_size: HISTORY_SIZE,
        ..Solution::genesis_solution()
    };
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&GENESIS_ROOT);
    let chain_index = 3;
    let rotation_in_chain = 5;
    let shard_rotation_index = ShardRotationIndex::from(
        u64::from(chain_index) * u64::from(ShardMembershipCommitment::CHAIN_LENGTH)
            + u64::from(rotation_in_chain),
    );

    // Only the chain of the rotation is hashed, other chain ends are arbitrary
    let chain = ShardMembershipCommitmentChain::new(
        &hashing_keys,
        &shard_membership_commitments_seed,
        chain_index,
    );
    // Later rotations of a chain reveal earlier values of it
    let shard_membership_commitment = chain
        .clone()
        .nth(usize::from(
            ShardMembershipCommitment::CHAIN_LENGTH - 1 - rotation_in_chain,
        ))
        .unwrap();
    let mut chain_ends =
        [[9; ShardMembershipCommitment::SIZE]; ShardMembershipCommitment::NUM_CHAINS];
    chain_ends[usize::from(chain_index)] = chain.chain_end();
    let tree = ShardMembershipCommitmentsMerkleTree::new(
        &hashing_keys.shard_membership_commitments_tree_key,
        &chain_ends,
    );
    let proof = ShardMembershipCommitmentProof::from(
        tree.all_proofs().nth(usize::from(chain_index)).unwrap(),
    );
    let pre_seal_hash = Blake3Hash::new([4; _]);
    let (wots_plus_c_seal, seal_key_commitments_root) = seal(&tree.root(), &pre_seal_hash);
    let seal = BlockHeaderSeal::WotsPlusC(&wots_plus_c_seal);
    let expected_farm_commitments_root = Some(hashing_keys.farm_commitments_root(
        &tree.root(),
        &seal_key_commitments_root,
        BlockHeaderSealType::WotsPlusC,
    ));

    let solution = Solution {
        shard_membership_commitment,
        shard_membership_commitment_proof: proof,
        ..solution
    };
    assert_eq!(
        solution.shard_membership_commitments_root(&hashing_keys, shard_rotation_index),
        tree.root()
    );
    assert_eq!(
        solution.farm_commitments_root(&GENESIS_ROOT, shard_rotation_index, seal, &pre_seal_hash),
        expected_farm_commitments_root
    );

    // The root is bound to the chain, another genesis root results in a different root
    assert_ne!(
        solution.farm_commitments_root(
            &BlockRoot::new(Blake3Hash::new([7; _])),
            shard_rotation_index,
            seal,
            &pre_seal_hash
        ),
        expected_farm_commitments_root
    );

    // Any other rotation, shard membership commitment or proof results in a different root
    for other_shard_rotation_index in [
        u64::from(shard_rotation_index) - 1,
        u64::from(shard_rotation_index) + 1,
        u64::from(shard_rotation_index) + u64::from(ShardMembershipCommitment::CHAIN_LENGTH),
    ] {
        assert_ne!(
            solution.farm_commitments_root(
                &GENESIS_ROOT,
                ShardRotationIndex::from(other_shard_rotation_index),
                seal,
                &pre_seal_hash
            ),
            expected_farm_commitments_root,
            "Shard rotation index {other_shard_rotation_index}"
        );
    }
    let mut other_solution = solution;
    other_solution.shard_membership_commitment[0] ^= 1;
    assert_ne!(
        other_solution.farm_commitments_root(
            &GENESIS_ROOT,
            shard_rotation_index,
            seal,
            &pre_seal_hash
        ),
        expected_farm_commitments_root
    );
    let mut other_solution = solution;
    other_solution.shard_membership_commitment_proof[7][0] ^= 1;
    assert_ne!(
        other_solution.farm_commitments_root(
            &GENESIS_ROOT,
            shard_rotation_index,
            seal,
            &pre_seal_hash
        ),
        expected_farm_commitments_root
    );

    // A seal of another pre-seal hash doesn't recover the root
    assert_ne!(
        solution.farm_commitments_root(
            &GENESIS_ROOT,
            shard_rotation_index,
            seal,
            &Blake3Hash::new([5; _])
        ),
        expected_farm_commitments_root
    );
    // A seal with another path recovers another root
    let mut other_seal = wots_plus_c_seal;
    other_seal.path[0][0] ^= 1;
    let other_farm_commitments_root = solution.farm_commitments_root(
        &GENESIS_ROOT,
        shard_rotation_index,
        BlockHeaderSeal::WotsPlusC(&other_seal),
        &pre_seal_hash,
    );
    assert!(other_farm_commitments_root.is_some());
    assert_ne!(other_farm_commitments_root, expected_farm_commitments_root);
    // A seal with an invalid message digest doesn't recover any root
    assert_eq!(
        solution.farm_commitments_root(
            &GENESIS_ROOT,
            shard_rotation_index,
            BlockHeaderSeal::WotsPlusC(&BlockHeaderWotsPlusCSeal::default()),
            &pre_seal_hash
        ),
        None
    );
}
