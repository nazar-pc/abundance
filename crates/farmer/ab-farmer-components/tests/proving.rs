// Plotting and proving a sector takes too long under Miri
#![cfg(not(miri))]

use ab_aligned_buffer::OwnedAlignedBuffer;
use ab_aligned_buffer::alignment::Align4096;
use ab_core_primitives::block::header::{BlockHeaderSeal, BlockHeaderWotsPlusCSeal};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{
    Piece, PieceIndex, PieceOffset, Record, RecordChunksRoot, RecordProof,
};
use ab_core_primitives::pos::PosSeed;
use ab_core_primitives::pot::{PotOutput, SlotNumber};
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::{
    HistorySize, RecordedHistorySegment, SegmentIndex, SegmentPosition, SegmentRoot,
    ShardSegmentRootWithPosition, SuperSegment, SuperSegmentHeader, SuperSegmentIndex,
    SuperSegmentRoot,
};
use ab_core_primitives::shard::{NumShards, ShardIndex};
use ab_core_primitives::solutions::{
    FarmCommitmentsRoot, ShardMembershipCommitment, ShardMembershipEntropy, ShardRotationIndex,
    SolutionRange, SolutionVerifyError, SolutionVerifyFullParams, SolutionVerifyPieceParams,
    SolutionVerifyStatelessParams,
};
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealSecretSeed;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::auditing::{AuditResult, audit_sector_sync};
use ab_farmer_components::farm_commitments::{FarmCommitments, ShardMembershipCommitments};
use ab_farmer_components::plotting::{
    CpuRecordsEncoder, PlotSectorOptions, PlottedSector, plot_sector,
};
use ab_farmer_components::proving::ProvingError;
use ab_farmer_components::reading::ReadingError;
use ab_farmer_components::seal_keys::{MemorySealKeysStorage, RealSealKeySubtrees, SealKeys};
use ab_farmer_components::sector::SectorMetadataChecksummed;
use ab_merkle_tree::blake3::BalancedMerkleTree;
use ab_proof_of_space::shim::{ShimTable, ShimTableGenerator};
use ab_proof_of_space::{Table, TableGenerator};
use async_lock::{Mutex as AsyncMutex, Semaphore};
use futures::executor::block_on;
use futures::join;
use std::num::{NonZeroU16, NonZeroU64};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::{assert_matches, slice};

const PIECES_IN_SECTOR: u16 = 1;
const GENESIS_ROOT: BlockRoot = BlockRoot::new(Blake3Hash::new([6; _]));
const SECTOR_INDEX: SectorIndex = SectorIndex::ZERO;
const PRE_SEAL_HASH: Blake3Hash = Blake3Hash::new([1; _]);
const SECRET_SEED: WotsPlusCSealSecretSeed = WotsPlusCSealSecretSeed::new([0; _]);

/// Seal [`PRE_SEAL_HASH`] with the first seal key of the farm with `secret_seed`, returns the seal
/// with farm commitments that include the seal key commitments root of the farm
fn seal_and_farm_commitments(
    secret_seed: &WotsPlusCSealSecretSeed,
) -> (BlockHeaderWotsPlusCSeal, FarmCommitments) {
    let shard_membership_commitments = ShardMembershipCommitments::new(
        &ShardMembershipCommitmentsSeed::new([0; _]),
        &GENESIS_ROOT,
    );
    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();
    let (mut seal_keys, seal_keys_worker) = SealKeys::new(
        storage,
        secret_seed,
        &shard_membership_commitments.seal_key_hashing_keys(),
        RealSealKeySubtrees::new(1).unwrap(),
    )
    .unwrap();
    let farm_commitments = FarmCommitments::new(
        shard_membership_commitments,
        &seal_keys.seal_key_commitments_root(),
    );

    // Seal keys are dropped after sealing, which stops the worker
    let (seal, worker_result) = block_on(async {
        join!(
            async move { seal_keys.seal(&PRE_SEAL_HASH).await },
            seal_keys_worker.run()
        )
    });
    worker_result.unwrap();

    (seal.unwrap(), farm_commitments)
}

/// Piece at `piece_index` of the first segment of history, whose other record roots are zero, with
/// the root of the genesis super segment that contains this segment
fn genesis_piece(
    erasure_coding: &ErasureCoding,
    piece_index: PieceIndex,
) -> (Piece, SuperSegmentRoot) {
    let mut piece = Piece::default();
    let mut parity_chunks = Record::new_boxed();
    erasure_coding
        .extend(&piece.record, &mut parity_chunks)
        .unwrap();
    piece.header.parity_chunks_root =
        RecordChunksRoot::from(BalancedMerkleTree::compute_root_only((), &parity_chunks));

    let position = usize::from(piece_index.position());
    let mut record_roots = [[0; _]; RecordedHistorySegment::NUM_PIECES];
    record_roots[position] = *piece.record_root();
    let segment_merkle_tree = BalancedMerkleTree::new_boxed((), &record_roots);
    piece.header.segment_root = SegmentRoot::from(segment_merkle_tree.root());
    piece.header.record_proof =
        RecordProof::from(segment_merkle_tree.all_proofs().nth(position).unwrap());

    let super_segment = SuperSegment::new(
        &SuperSegmentHeader {
            index: SuperSegmentIndex::ZERO.into(),
            root: SuperSegmentRoot::default(),
            prev_super_segment_header_hash: Blake3Hash::default(),
            max_segment_index: SegmentIndex::ZERO.into(),
            target_beacon_chain_block_number: BlockNumber::ZERO.into(),
            num_segments: 0,
        },
        BlockNumber::ONE,
        Arc::new([ShardSegmentRootWithPosition {
            shard_index: piece.header.shard_index.as_inner(),
            segment_position: SegmentPosition::ZERO,
            local_segment_index: piece.header.local_segment_index.as_inner(),
            segment_root: piece.header.segment_root,
        }]),
    )
    .unwrap();
    piece.header.segment_proof = super_segment
        .proof_for_segment(SegmentPosition::ZERO)
        .unwrap();

    (piece, super_segment.header.root)
}

fn farmer_protocol_info() -> FarmerProtocolInfo {
    FarmerProtocolInfo {
        history_size: HistorySize::ONE,
        max_pieces_in_sector: PIECES_IN_SECTOR,
        recent_segments: HistorySize::new(NonZeroU64::new(5).unwrap()),
        recent_history_fraction: (
            HistorySize::new(NonZeroU64::new(1).unwrap()),
            HistorySize::new(NonZeroU64::new(5).unwrap()),
        ),
    }
}

/// Plot a sector at history size 1, returns it with the root of the super segment of its only piece
fn plot_test_sector(
    erasure_coding: &ErasureCoding,
    table_generator: &ShimTableGenerator,
    farm_commitments_root: &FarmCommitmentsRoot,
) -> (
    OwnedAlignedBuffer<Align4096>,
    PlottedSector,
    SuperSegmentRoot,
) {
    let farmer_protocol_info = farmer_protocol_info();
    let piece_index = SectorId::new(
        farm_commitments_root,
        SECTOR_INDEX,
        farmer_protocol_info.history_size,
    )
    .derive_piece_index(
        PieceOffset::ZERO,
        farmer_protocol_info.history_size,
        farmer_protocol_info.max_pieces_in_sector,
        farmer_protocol_info.recent_segments,
        farmer_protocol_info.recent_history_fraction,
    );
    let (piece, super_segment_root) = genesis_piece(erasure_coding, piece_index);

    let mut sector = OwnedAlignedBuffer::EMPTY;
    let plotted_sector = block_on(plot_sector(PlotSectorOptions {
        farm_commitments_root,
        sector_index: SECTOR_INDEX,
        piece_getter: &(piece_index, piece),
        farmer_protocol_info,
        erasure_coding,
        pieces_in_sector: PIECES_IN_SECTOR,
        sector_output: &mut sector,
        downloading_semaphore: None,
        recovery_semaphore: &Arc::new(Semaphore::new(1)),
        encoding_semaphore: None,
        records_encoder: &mut CpuRecordsEncoder::<ShimTable>::new(
            slice::from_ref(table_generator),
            erasure_coding,
            &AsyncMutex::default(),
        ),
        abort_early: &AtomicBool::new(false),
    }))
    .unwrap();

    (sector, plotted_sector, super_segment_root)
}

/// Find a slot for which the audited s-bucket is not empty according to metadata with the default
/// proof of time
fn find_slot(
    farm_commitments_root: &FarmCommitmentsRoot,
    sector_metadata: &SectorMetadataChecksummed,
) -> SlotNumber {
    let sector_id = SectorId::new(
        farm_commitments_root,
        sector_metadata.sector_index,
        sector_metadata.history_size,
    );

    (0..256u64)
        .map(SlotNumber::from)
        .find(|&slot| {
            let s_bucket = sector_id
                .derive_sector_slot_challenge(&PotOutput::default().derive_global_challenge(slot))
                .s_bucket_audit_index();
            sector_metadata.s_bucket_sizes[usize::from(s_bucket)] > 0
        })
        .unwrap()
}

fn audit_test_sector<'a>(
    farm_commitments: &'a FarmCommitments,
    shard_rotation_index: ShardRotationIndex,
    sector: &'a [u8],
    sector_metadata: &'a SectorMetadataChecksummed,
    global_challenge: &Blake3Hash,
) -> AuditResult<'a, &'a [u8]> {
    audit_sector_sync(
        farm_commitments,
        shard_rotation_index,
        global_challenge,
        SolutionRange::MAX,
        PIECES_IN_SECTOR,
        sector,
        sector_metadata,
    )
    .unwrap()
    .unwrap()
}

#[test]
fn proving_rejects_s_bucket_size_mismatch() {
    let erasure_coding = &ErasureCoding::new();
    let table_generator = &ShimTable::generator();
    let (_seal, farm_commitments) = &seal_and_farm_commitments(&SECRET_SEED);
    let farm_commitments_root = &farm_commitments.farm_commitments_root();
    let (sector, plotted_sector, _super_segment_root) =
        plot_test_sector(erasure_coding, table_generator, farm_commitments_root);
    let sector_metadata = &plotted_sector.sector_metadata;
    let global_challenge = &PotOutput::default()
        .derive_global_challenge(find_slot(farm_commitments_root, sector_metadata));
    let s_bucket = plotted_sector
        .sector_id
        .derive_sector_slot_challenge(global_challenge)
        .s_bucket_audit_index();

    // Consistent metadata produces a solution
    let mut solutions = audit_test_sector(
        farm_commitments,
        ShardRotationIndex::ZERO,
        &sector,
        sector_metadata,
        global_challenge,
    )
    .solution_candidates
    .into_solutions(erasure_coding, |seed: &PosSeed| {
        table_generator.create_proofs(seed)
    })
    .unwrap();
    solutions.next().unwrap().unwrap();

    // Metadata with one more chunk in the audited s-bucket than the sector contents map has
    let mut wrong_sector_metadata = sector_metadata.clone();
    wrong_sector_metadata.s_bucket_sizes[usize::from(s_bucket)] += 1;
    let result = audit_test_sector(
        farm_commitments,
        ShardRotationIndex::ZERO,
        &sector,
        &wrong_sector_metadata,
        global_challenge,
    )
    .solution_candidates
    .into_solutions(erasure_coding, |seed: &PosSeed| {
        table_generator.create_proofs(seed)
    })
    .err();
    let expected_size = sector_metadata.s_bucket_sizes[usize::from(s_bucket)];
    let Some(ProvingError::SBucketSizeMismatch {
        s_bucket: actual_s_bucket,
        expected,
        actual,
    }) = result
    else {
        panic!("Unexpected result {result:?}");
    };
    assert_eq!(
        (actual_s_bucket, expected, actual),
        (s_bucket, expected_size + 1, usize::from(expected_size))
    );
}

#[test]
fn proving_rejects_proofs_that_do_not_match_sector_contents_map() {
    let erasure_coding = &ErasureCoding::new();
    let table_generator = &ShimTable::generator();
    let (_seal, farm_commitments) = &seal_and_farm_commitments(&SECRET_SEED);
    let farm_commitments_root = &farm_commitments.farm_commitments_root();
    let (sector, plotted_sector, _super_segment_root) =
        plot_test_sector(erasure_coding, table_generator, farm_commitments_root);

    // Metadata with a different history size gives a different sector ID and different proofs.
    // S-bucket sizes stay the same, so they still match the sector contents map.
    let mut wrong_sector_metadata = plotted_sector.sector_metadata.clone();
    wrong_sector_metadata.history_size = HistorySize::new(NonZeroU64::new(2).unwrap());
    let global_challenge = &PotOutput::default()
        .derive_global_challenge(find_slot(farm_commitments_root, &wrong_sector_metadata));

    let result = audit_test_sector(
        farm_commitments,
        ShardRotationIndex::ZERO,
        &sector,
        &wrong_sector_metadata,
        global_challenge,
    )
    .solution_candidates
    .into_solutions(erasure_coding, |seed: &PosSeed| {
        table_generator.create_proofs(seed)
    })
    .unwrap()
    .next()
    .unwrap();
    let Err(ProvingError::RecordReadingError(ReadingError::PosProofsMismatch { piece_offset })) =
        result
    else {
        panic!("Unexpected result {result:?}");
    };
    assert_eq!(piece_offset, PieceOffset::ZERO);
}

#[test]
fn proven_solution_passes_full_verification() {
    let erasure_coding = &ErasureCoding::new();
    let table_generator = &ShimTable::generator();
    let (seal, farm_commitments) = &seal_and_farm_commitments(&SECRET_SEED);
    let farm_commitments_root = &farm_commitments.farm_commitments_root();
    let (sector, plotted_sector, super_segment_root) =
        plot_test_sector(erasure_coding, table_generator, farm_commitments_root);
    let sector_metadata = &plotted_sector.sector_metadata;
    let slot = find_slot(farm_commitments_root, sector_metadata);
    // Rotation in a chain other than the first one, revealing neither its first nor its last value
    let shard_rotation_index =
        ShardRotationIndex::from(u64::from(ShardMembershipCommitment::CHAIN_LENGTH) * 3 + 5);

    let solution = audit_test_sector(
        farm_commitments,
        shard_rotation_index,
        &sector,
        sector_metadata,
        &PotOutput::default().derive_global_challenge(slot),
    )
    .solution_candidates
    .into_solutions(erasure_coding, |seed: &PosSeed| {
        table_generator.create_proofs(seed)
    })
    .unwrap()
    .next()
    .unwrap()
    .unwrap();
    let farmer_protocol_info = farmer_protocol_info();
    let params = SolutionVerifyFullParams {
        stateless: SolutionVerifyStatelessParams {
            shard_index: ShardIndex::BEACON_CHAIN,
            proof_of_time: PotOutput::default(),
            solution_range: SolutionRange::MAX,
            shard_membership_entropy: ShardMembershipEntropy::default(),
            num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
        },
        piece: SolutionVerifyPieceParams {
            max_pieces_in_sector: farmer_protocol_info.max_pieces_in_sector,
            super_segment_root,
            num_segments: 1,
            max_segment_index: SegmentIndex::ZERO,
            recent_segments: farmer_protocol_info.recent_segments,
            recent_history_fraction: farmer_protocol_info.recent_history_fraction,
            current_history_size: farmer_protocol_info.history_size,
        },
    };

    let verify = |shard_rotation_index: ShardRotationIndex,
                  seal: &BlockHeaderWotsPlusCSeal,
                  pre_seal_hash: &Blake3Hash,
                  params: &SolutionVerifyFullParams| {
        solution.verify_full::<ShimTable>(
            slot,
            &GENESIS_ROOT,
            shard_rotation_index,
            BlockHeaderSeal::WotsPlusC(seal),
            pre_seal_hash,
            params,
        )
    };

    assert_eq!(
        verify(shard_rotation_index, seal, &PRE_SEAL_HASH, &params),
        Ok(())
    );

    // The seal of another pre-seal hash doesn't recover any seal key commitments root
    assert_eq!(
        verify(
            shard_rotation_index,
            seal,
            &Blake3Hash::new([2; _]),
            &params
        ),
        Err(SolutionVerifyError::InvalidSeal)
    );

    // The WOTS+C public seed is bound to the chain, the seal doesn't recover a root on another
    // chain
    assert_eq!(
        solution.verify_full::<ShimTable>(
            slot,
            &BlockRoot::new(Blake3Hash::new([7; _])),
            shard_rotation_index,
            BlockHeaderSeal::WotsPlusC(seal),
            &PRE_SEAL_HASH,
            &params,
        ),
        Err(SolutionVerifyError::InvalidSeal)
    );

    // A seal with seal keys of another secret seed recovers another seal key commitments root,
    // which results in another farm commitments root and sector ID, for which the proof of space is
    // not valid
    let (other_seal, _) = seal_and_farm_commitments(&WotsPlusCSealSecretSeed::new([1; _]));
    assert_eq!(
        verify(shard_rotation_index, &other_seal, &PRE_SEAL_HASH, &params),
        Err(SolutionVerifyError::InvalidProofOfSpace)
    );
    // A neighboring shard rotation results in another shard membership commitments root, from which
    // the keys of seal keys are derived, so the seal recovers another seal key commitments root if
    // any, here none
    assert_eq!(
        verify(
            ShardRotationIndex::from(u64::from(shard_rotation_index) + 1),
            seal,
            &PRE_SEAL_HASH,
            &params
        ),
        Err(SolutionVerifyError::InvalidSeal)
    );

    // The piece is checked against the super segment
    let params = SolutionVerifyFullParams {
        piece: SolutionVerifyPieceParams {
            super_segment_root: SuperSegmentRoot::default(),
            ..params.piece
        },
        ..params
    };
    assert_eq!(
        verify(shard_rotation_index, seal, &PRE_SEAL_HASH, &params),
        Err(SolutionVerifyError::SegmentNotInSuperSegment)
    );
}

#[test]
fn solution_is_only_used_on_shards_it_qualifies_for() {
    let erasure_coding = &ErasureCoding::new();
    let table_generator = &ShimTable::generator();
    let (_seal, farm_commitments) = &seal_and_farm_commitments(&SECRET_SEED);
    let farm_commitments_root = &farm_commitments.farm_commitments_root();
    let (sector, plotted_sector, _super_segment_root) =
        plot_test_sector(erasure_coding, table_generator, farm_commitments_root);
    let slot = find_slot(farm_commitments_root, &plotted_sector.sector_metadata);
    let solution = audit_test_sector(
        farm_commitments,
        ShardRotationIndex::ZERO,
        &sector,
        &plotted_sector.sector_metadata,
        &PotOutput::default().derive_global_challenge(slot),
    )
    .solution_candidates
    .into_solutions(erasure_coding, |seed: &PosSeed| {
        table_generator.create_proofs(seed)
    })
    .unwrap()
    .next()
    .unwrap()
    .unwrap();

    let num_shards =
        NumShards::new(NonZeroU16::new(4).unwrap(), NonZeroU16::new(8).unwrap()).unwrap();
    let shard_membership_entropy = ShardMembershipEntropy::default();
    let check = |shard_index, solution_range| {
        solution.check_shard_and_solution_range(
            farm_commitments_root,
            slot,
            &SolutionVerifyStatelessParams {
                shard_index,
                proof_of_time: PotOutput::default(),
                solution_range,
                shard_membership_entropy,
                num_shards,
            },
        )
    };
    let leaf_shard = num_shards.derive_shard_index(
        farm_commitments_root,
        &solution.shard_membership_commitment,
        &shard_membership_entropy,
    );
    let intermediate_shard = leaf_shard.parent_shard().unwrap();

    // The narrowest solution range of the beacon chain that the solution is within
    let Err(SolutionVerifyError::OutsideSolutionRange {
        solution_range: _,
        solution_distance,
    }) = check(ShardIndex::BEACON_CHAIN, SolutionRange::MIN)
    else {
        panic!("Solution distance is not zero");
    };
    let solution_range = u64::from(solution_distance) * 2;
    let is_accepted = |shard_index, divisor| match check(
        shard_index,
        SolutionRange::new(solution_range / divisor).unwrap(),
    ) {
        Ok(()) => true,
        Err(SolutionVerifyError::OutsideSolutionRange {
            solution_range: _,
            solution_distance: _,
        }) => false,
        Err(error) => panic!("Unexpected error {error}"),
    };

    // Solution ranges of shards are wider by the number of shards of that kind, 4 and 32 here
    assert!(is_accepted(ShardIndex::BEACON_CHAIN, 1));
    assert!(!is_accepted(ShardIndex::BEACON_CHAIN, 2));
    assert!(is_accepted(intermediate_shard, 3));
    assert!(!is_accepted(intermediate_shard, 5));
    assert!(is_accepted(leaf_shard, 31));
    assert!(!is_accepted(leaf_shard, 33));

    // Other shards don't accept the solution regardless of the solution range
    for shard_index in num_shards
        .iter_intermediate_shards()
        .chain(num_shards.iter_leaf_shards())
        .filter(|&shard_index| shard_index != intermediate_shard && shard_index != leaf_shard)
    {
        assert_matches!(
            check(shard_index, SolutionRange::MAX),
            Err(SolutionVerifyError::InvalidSolutionShard {
                solution_shard_index: _,
                solution_parent_shard_index: _,
                expected_shard_index: _,
                expected_shard_kind: _,
            })
        );
    }
}
