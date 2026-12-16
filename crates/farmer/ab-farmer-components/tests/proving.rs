// Plotting and proving a sector takes too long under Miri
#![cfg(not(miri))]

use ab_aligned_buffer::OwnedAlignedBuffer;
use ab_aligned_buffer::alignment::Align4096;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::header::{
    BlockHeaderSeal, BlockHeaderWotsPlusCSeal, SealKeyCommitmentProof,
};
use ab_core_primitives::farm_commitments::{
    FarmCommitmentsHashingKeys, ShardMembershipCommitmentsSeed,
};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{Piece, PieceOffset};
use ab_core_primitives::pos::PosSeed;
use ab_core_primitives::replot_schedule::ReplotSchedule;
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::solutions::{ShardMembershipCommitment, ShardRotationIndex, SolutionRange};
use ab_core_primitives::wots_plus_c_seal::{WotsPlusCSealKeyIndex, WotsPlusCSealSecretSeed};
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::auditing::{AuditResult, audit_sector_sync};
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::plotting::{
    CpuRecordsEncoder, PlotSectorOptions, PlottedSector, plot_sector,
};
use ab_farmer_components::proving::ProvingError;
use ab_farmer_components::reading::ReadingError;
use ab_farmer_components::sector::SectorMetadataChecksummed;
use ab_proof_of_space::shim::{ShimTable, ShimTableGenerator};
use ab_proof_of_space::{Table, TableGenerator};
use async_lock::Mutex as AsyncMutex;
use futures::executor::block_on;
use std::num::NonZeroU64;
use std::slice;
use std::sync::atomic::AtomicBool;

const PIECES_IN_SECTOR: u16 = 1;
const IDENTITY_HASH: Blake3Hash = Blake3Hash::new([0; _]);
const SECTOR_INDEX: SectorIndex = SectorIndex::ZERO;
const PRE_SEAL_HASH: Blake3Hash = Blake3Hash::new([1; _]);

/// Seal of [`PRE_SEAL_HASH`] with a seal key of the farm, the siblings of its public key in the
/// seal key commitments tree are arbitrary
fn seal() -> BlockHeaderWotsPlusCSeal {
    let key_index = WotsPlusCSealKeyIndex::default();

    BlockHeaderWotsPlusCSeal {
        key_index,
        path: SealKeyCommitmentProof::default(),
        signature: WotsPlusCSealSecretSeed::new([0; _])
            .sign(
                &FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH).wots_public_seed,
                key_index,
                &PRE_SEAL_HASH,
            )
            .unwrap(),
    }
}

/// Farm commitments with the seal key commitments root that [`seal()`] recovers
fn farm_commitments() -> FarmCommitments {
    let seal_key_commitments_root = seal()
        .seal_key_commitments_root(
            &FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH),
            &PRE_SEAL_HASH,
        )
        .unwrap();

    FarmCommitments::new(
        &ShardMembershipCommitmentsSeed::new([0; _]),
        &IDENTITY_HASH,
        &seal_key_commitments_root,
    )
}

fn plot_test_sector(
    erasure_coding: &ErasureCoding,
    table_generator: &ShimTableGenerator,
    history_size: HistorySize,
) -> (OwnedAlignedBuffer<Align4096>, PlottedSector) {
    let farm_commitments_root = &farm_commitments().farm_commitments_root();
    let farmer_protocol_info = FarmerProtocolInfo {
        history_size,
        max_pieces_in_sector: PIECES_IN_SECTOR,
        recent_segments: HistorySize::new(NonZeroU64::new(5).unwrap()),
        recent_history_fraction: (
            HistorySize::new(NonZeroU64::new(1).unwrap()),
            HistorySize::new(NonZeroU64::new(5).unwrap()),
        ),
        replot_schedule: ReplotSchedule::new(
            HistorySize::new(NonZeroU64::new(64).unwrap()),
            BlockNumber::from(360),
        )
        .unwrap(),
    };

    // Contents of pieces don't matter for these tests
    let sector_id = SectorId::new(
        &IDENTITY_HASH,
        farm_commitments_root,
        SECTOR_INDEX,
        history_size,
    );
    let piece_getter = (PieceOffset::ZERO..)
        .take(PIECES_IN_SECTOR.into())
        .map(|piece_offset| {
            let piece_index = sector_id.derive_piece_index(
                piece_offset,
                history_size,
                farmer_protocol_info.max_pieces_in_sector,
                farmer_protocol_info.recent_segments,
                farmer_protocol_info.recent_history_fraction,
            );
            (piece_index, Piece::default())
        })
        .collect::<Vec<_>>();

    let mut sector = OwnedAlignedBuffer::EMPTY;
    let plotted_sector = block_on(plot_sector(PlotSectorOptions {
        identity_hash: &IDENTITY_HASH,
        farm_commitments_root,
        sector_index: SECTOR_INDEX,
        piece_getter: &piece_getter,
        farmer_protocol_info,
        erasure_coding,
        pieces_in_sector: PIECES_IN_SECTOR,
        sector_output: &mut sector,
        downloading_semaphore: None,
        encoding_semaphore: None,
        records_encoder: &mut CpuRecordsEncoder::<ShimTable>::new(
            slice::from_ref(table_generator),
            erasure_coding,
            &AsyncMutex::default(),
        ),
        abort_early: &AtomicBool::new(false),
    }))
    .unwrap();

    (sector, plotted_sector)
}

/// Find a global challenge for which the audited s-bucket is not empty according to metadata
fn find_global_challenge(sector_metadata: &SectorMetadataChecksummed) -> Blake3Hash {
    let sector_id = SectorId::new(
        &IDENTITY_HASH,
        &farm_commitments().farm_commitments_root(),
        sector_metadata.sector_index,
        sector_metadata.history_size,
    );

    (0..=u8::MAX)
        .map(|byte| Blake3Hash::new([byte; _]))
        .find(|global_challenge| {
            let s_bucket = sector_id
                .derive_sector_slot_challenge(global_challenge)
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
        &IDENTITY_HASH,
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
    let farm_commitments = &farm_commitments();
    let (sector, plotted_sector) = plot_test_sector(
        erasure_coding,
        table_generator,
        HistorySize::new(NonZeroU64::MIN),
    );
    let sector_metadata = &plotted_sector.sector_metadata;
    let global_challenge = &find_global_challenge(sector_metadata);
    let s_bucket = plotted_sector
        .sector_id
        .derive_sector_slot_challenge(global_challenge)
        .s_bucket_audit_index();
    // Rotation in a chain other than the first one, revealing neither its first nor its last value
    let shard_rotation_index =
        ShardRotationIndex::from(u64::from(ShardMembershipCommitment::CHAIN_LENGTH) * 3 + 5);

    // Consistent metadata produces a solution
    let mut solutions = audit_test_sector(
        farm_commitments,
        shard_rotation_index,
        &sector,
        sector_metadata,
        global_challenge,
    )
    .solution_candidates
    .into_solutions(erasure_coding, |seed: &PosSeed| {
        table_generator.create_proofs(seed)
    })
    .unwrap();
    let solution = solutions.next().unwrap().unwrap();
    let farm_commitments_root = Some(farm_commitments.farm_commitments_root());
    let seal = seal();
    let seal = BlockHeaderSeal::WotsPlusC(&seal);
    // The solution with the seal commits to the farm commitments root the sector was plotted with
    // in the rotation it was created for, but not in a neighboring one
    assert_eq!(
        solution.farm_commitments_root(shard_rotation_index, seal, &PRE_SEAL_HASH),
        farm_commitments_root
    );
    assert_ne!(
        solution.farm_commitments_root(
            ShardRotationIndex::from(u64::from(shard_rotation_index) + 1),
            seal,
            &PRE_SEAL_HASH
        ),
        farm_commitments_root
    );

    // Metadata with one more chunk in the audited s-bucket than the sector contents map has
    let mut wrong_sector_metadata = sector_metadata.clone();
    wrong_sector_metadata.s_bucket_sizes[usize::from(s_bucket)] += 1;
    let result = audit_test_sector(
        farm_commitments,
        shard_rotation_index,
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
    let farm_commitments = &farm_commitments();
    let (sector, plotted_sector) = plot_test_sector(
        erasure_coding,
        table_generator,
        HistorySize::new(NonZeroU64::MIN),
    );

    // Metadata with a different history size gives a different sector ID and different proofs.
    // S-bucket sizes stay the same, so they still match the sector contents map.
    let mut wrong_sector_metadata = plotted_sector.sector_metadata.clone();
    wrong_sector_metadata.history_size = HistorySize::new(NonZeroU64::new(2).unwrap());
    let global_challenge = &find_global_challenge(&wrong_sector_metadata);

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
