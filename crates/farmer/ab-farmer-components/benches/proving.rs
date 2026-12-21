use ab_aligned_buffer::{OwnedAlignedBuffer, SharedAlignedBuffer};
use ab_archiving::archiver::{DeriveProgress, SegmentDeriver};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::SegmentProof;
use ab_core_primitives::pos::PosSeed;
use ab_core_primitives::replot_schedule::ReplotSchedule;
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::{HistorySize, RecordedHistorySegment};
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionRange};
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::auditing::audit_plot_sync;
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::file_ext::{FileExt, OpenOptionsExt};
use ab_farmer_components::plotting::{
    CpuRecordsEncoder, PlotSectorOptions, PlottedSector, plot_sector,
};
use ab_farmer_components::sector::{
    SectorContentsMap, SectorMetadata, SectorMetadataChecksummed, sector_size,
};
use ab_proof_of_space::chia::ChiaTable;
use ab_proof_of_space::{Table, TableGenerator};
use async_lock::Mutex as AsyncMutex;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use futures::executor::block_on;
use std::fs::OpenOptions;
use std::hint::black_box;
use std::io::Write;
use std::num::NonZeroU64;
use std::sync::atomic::AtomicBool;
use std::{env, fs, iter, slice};

type PosTable = ChiaTable;

const MAX_PIECES_IN_SECTOR: u16 = 1000;

pub fn criterion_benchmark(c: &mut Criterion) {
    println!("Initializing...");
    let base_path = env::var("BASE_PATH").map_or_else(
        |_error| env::temp_dir(),
        |base_path| base_path.parse().unwrap(),
    );
    let pieces_in_sector = env::var("PIECES_IN_SECTOR")
        .map_or(MAX_PIECES_IN_SECTOR, |base_path| base_path.parse().unwrap());
    let persist_sector =
        env::var("PERSIST_SECTOR").is_ok_and(|persist_sector| persist_sector == "1");
    let sectors_count =
        env::var("SECTORS_COUNT").map_or(10, |sectors_count| sectors_count.parse().unwrap());

    let identity_hash = &Blake3Hash::new([1; _]);
    let genesis_root = &BlockRoot::default();
    let shard_membership_commitments_seed = &ShardMembershipCommitmentsSeed::new([0; _]);
    let shard_rotation_index = ShardRotationIndex::ZERO;
    let sector_index = SectorIndex::ZERO;
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut input = RecordedHistorySegment::new_boxed();
    rng.fill_bytes(input.as_mut().as_mut());
    let erasure_coding = &ErasureCoding::new();
    let table_generator = PosTable::generator();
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
    let solution_range = SolutionRange::MAX;
    // Proving doesn't seal, so the seal key commitments root is arbitrary
    let farm_commitments = &FarmCommitments::new(
        shard_membership_commitments_seed,
        identity_hash,
        genesis_root,
        &[0; WotsPlusCSealPublicKey::SIZE],
    );
    let farm_commitments_root = &farm_commitments.farm_commitments_root();

    let sector_size = sector_size(pieces_in_sector);

    let persisted_sector = base_path.join(format!("subspace_bench_sector_{pieces_in_sector}.plot"));

    let (plotted_sector, plotted_sector_bytes) = if persist_sector && persisted_sector.is_file() {
        println!(
            "Reading persisted sector from {}...",
            persisted_sector.display()
        );

        let plotted_sector_bytes =
            OwnedAlignedBuffer::from_bytes(&fs::read(&persisted_sector).unwrap());
        let sector_contents_map = SectorContentsMap::from_bytes(
            &plotted_sector_bytes[..SectorContentsMap::encoded_size(pieces_in_sector) as usize],
            pieces_in_sector,
        )
        .unwrap();
        let sector_metadata = SectorMetadataChecksummed::from(SectorMetadata {
            sector_index,
            s_bucket_sizes: sector_contents_map.s_bucket_sizes(),
            history_size: farmer_protocol_info.history_size,
        });

        (
            PlottedSector {
                sector_id: SectorId::new(
                    identity_hash,
                    farm_commitments_root,
                    sector_index,
                    farmer_protocol_info.history_size,
                ),
                sector_index,
                sector_metadata,
                piece_indexes: vec![],
            },
            plotted_sector_bytes,
        )
    } else {
        println!("Plotting one sector...");

        let mut plotted_sector_bytes = OwnedAlignedBuffer::EMPTY;

        let plotted_sector = block_on(plot_sector(PlotSectorOptions {
            identity_hash,
            farm_commitments_root,
            sector_index,
            piece_getter: &archived_history_segment,
            farmer_protocol_info,
            erasure_coding,
            pieces_in_sector,
            sector_output: &mut plotted_sector_bytes,
            downloading_semaphore: black_box(None),
            encoding_semaphore: black_box(None),
            records_encoder: &mut CpuRecordsEncoder::<PosTable>::new(
                slice::from_ref(&table_generator),
                erasure_coding,
                &AsyncMutex::default(),
            ),
            abort_early: &AtomicBool::new(false),
        }))
        .unwrap();

        (plotted_sector, plotted_sector_bytes)
    };

    assert_eq!(plotted_sector_bytes.len() as usize, sector_size);
    let plot = plotted_sector_bytes.as_slice();

    if persist_sector && !persisted_sector.is_file() {
        println!(
            "Writing persisted sector into {}...",
            persisted_sector.display()
        );
        fs::write(persisted_sector, plotted_sector_bytes.as_slice()).unwrap();
    }

    let sectors_metadata = [Some(plotted_sector.sector_metadata.clone())];

    println!("Searching for solutions");
    let (global_challenge, solution_candidates) = &loop {
        let mut global_challenge = Blake3Hash::default();
        rng.fill_bytes(global_challenge.as_mut());

        let audit_results = audit_plot_sync(
            identity_hash,
            farm_commitments,
            shard_rotation_index,
            &global_challenge,
            solution_range,
            pieces_in_sector,
            &plot,
            &sectors_metadata,
        )
        .unwrap();

        let solution_candidates = match audit_results.into_iter().next() {
            Some(audit_result) => audit_result.solution_candidates,
            None => {
                continue;
            }
        };

        if !solution_candidates.is_empty() {
            break (global_challenge, solution_candidates);
        }
    };

    let mut group = c.benchmark_group("proving");
    {
        group.throughput(Throughput::Elements(1));
        group.bench_function("memory", |b| {
            b.iter(|| {
                solution_candidates
                    .clone()
                    .into_solutions(
                        black_box(erasure_coding),
                        black_box(|seed: &PosSeed| table_generator.create_proofs_parallel(seed)),
                    )
                    .unwrap()
                    // Process just one solution
                    .next()
                    .unwrap()
                    .unwrap();
            });
        });
    }

    {
        println!("Writing {sectors_count} sectors to disk...");

        let plot_file_path = base_path.join("subspace_bench_plot.plot");
        let mut plot_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .advise_random_access()
            .open(&plot_file_path)
            .unwrap();

        plot_file
            .preallocate(sector_size as u64 * sectors_count)
            .unwrap();
        plot_file.advise_random_access().unwrap();

        for _i in 0..sectors_count {
            plot_file
                .write_all(plotted_sector_bytes.as_slice())
                .unwrap();
        }

        let sectors_metadata = iter::repeat_n(
            Some(plotted_sector.sector_metadata.clone()),
            sectors_count as usize,
        )
        .collect::<Vec<_>>();

        {
            let plot_file = &plot_file;

            let audit_results = audit_plot_sync(
                identity_hash,
                farm_commitments,
                shard_rotation_index,
                global_challenge,
                solution_range,
                pieces_in_sector,
                &plot_file,
                &sectors_metadata,
            )
            .unwrap();
            let solution_candidates = audit_results
                .into_iter()
                .map(|audit_result| audit_result.solution_candidates)
                .collect::<Vec<_>>();

            group.throughput(Throughput::Elements(sectors_count));
            group.bench_function("disk", |b| {
                b.iter_batched(
                    || solution_candidates.clone(),
                    |solution_candidates| {
                        for solution_candidates in solution_candidates {
                            solution_candidates
                                .into_solutions(
                                    black_box(erasure_coding),
                                    black_box(|seed: &PosSeed| {
                                        table_generator.create_proofs_parallel(seed)
                                    }),
                                )
                                .unwrap()
                                // Process just one solution
                                .next()
                                .unwrap()
                                .unwrap();
                        }
                    },
                    BatchSize::LargeInput,
                );
            });
        }

        drop(plot_file);
        fs::remove_file(plot_file_path).unwrap();
    }
    group.finish();
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
