use ab_aligned_buffer::{OwnedAlignedBuffer, SharedAlignedBuffer};
use ab_archiving::archiver::{DeriveProgress, SegmentDeriver};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::SegmentProof;
use ab_core_primitives::replot_schedule::ReplotSchedule;
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::{HistorySize, RecordedHistorySegment};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::plotting::{CpuRecordsEncoder, PlotSectorOptions, plot_sector};
use ab_farmer_components::sector::sector_size;
use ab_proof_of_space::Table;
use ab_proof_of_space::chia::ChiaTable;
use async_lock::Mutex as AsyncMutex;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use futures::executor::block_on;
use std::hint::black_box;
use std::num::NonZeroU64;
use std::sync::atomic::AtomicBool;
use std::{array, env};

type PosTable = ChiaTable;

const MAX_PIECES_IN_SECTOR: u16 = 1000;

fn criterion_benchmark(c: &mut Criterion) {
    println!("Initializing...");
    let pieces_in_sector = env::var("PIECES_IN_SECTOR")
        .map_or(MAX_PIECES_IN_SECTOR, |base_path| base_path.parse().unwrap());

    let identity_hash = &Blake3Hash::new([1; _]);
    let genesis_root = &BlockRoot::default();
    let shard_membership_commitments_seed = &ShardMembershipCommitmentsSeed::new([0; _]);
    let sector_index = SectorIndex::ZERO;
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut input = RecordedHistorySegment::new_boxed();
    rng.fill_bytes(input.as_mut().as_mut());
    let erasure_coding = ErasureCoding::new();
    let table_generators = array::repeat::<_, 8>(PosTable::generator());
    let DeriveProgress::Complete(archived_history_segment) = SegmentDeriver::new(
        ShardIndex::BEACON_CHAIN,
        erasure_coding.clone(),
        SegmentProof::default(),
    )
    .add_block(
        SharedAlignedBuffer::default(),
        SharedAlignedBuffer::from_bytes(AsRef::<[u8]>::as_ref(input.as_ref())),
    )
    .unwrap() else {
        unreachable!("Beacon chain genesis block completes the first segment");
    };

    let farmer_protocol_info = FarmerProtocolInfo {
        history_size: HistorySize::new(NonZeroU64::new(1).unwrap()),
        max_pieces_in_sector: pieces_in_sector,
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
    // Plotting doesn't seal, so the seal key commitments root is arbitrary
    let farm_commitments_root = &FarmCommitments::new(
        shard_membership_commitments_seed,
        identity_hash,
        genesis_root,
        &[0; WotsPlusCSealPublicKey::SIZE],
    )
    .farm_commitments_root();

    let sector_size = sector_size(pieces_in_sector);
    let mut sector_bytes = OwnedAlignedBuffer::EMPTY;

    let mut group = c.benchmark_group("plotting");
    group.throughput(Throughput::Bytes(sector_size as u64));
    group.bench_function("in-memory", |b| {
        b.iter(|| {
            block_on(plot_sector(PlotSectorOptions {
                identity_hash: black_box(identity_hash),
                farm_commitments_root: black_box(farm_commitments_root),
                sector_index: black_box(sector_index),
                piece_getter: black_box(&archived_history_segment),
                farmer_protocol_info: black_box(farmer_protocol_info),
                erasure_coding: black_box(&erasure_coding),
                pieces_in_sector: black_box(pieces_in_sector),
                sector_output: black_box(&mut sector_bytes),
                downloading_semaphore: black_box(None),
                encoding_semaphore: black_box(None),
                records_encoder: black_box(&mut CpuRecordsEncoder::<PosTable>::new(
                    &table_generators,
                    &erasure_coding,
                    &AsyncMutex::default(),
                )),
                abort_early: &AtomicBool::new(false),
            }))
            .unwrap();
        });
    });

    group.finish();
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
