use crate::PosTable;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::SlotNumber;
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionRange};
use ab_direct_io_file::DirectIoFile;
use ab_erasure_coding::ErasureCoding;
use ab_farmer::single_disk_farm::farming::rayon_files::RayonFiles;
use ab_farmer::single_disk_farm::farming::{PlotAudit, PlotAuditOptions};
use ab_farmer::single_disk_farm::identity::Identity;
use ab_farmer::single_disk_farm::{SingleDiskFarm, SingleDiskFarmInfo, SingleDiskFarmSummary};
use ab_farmer::utils::{recommended_number_of_farming_threads, tokio_rayon_spawn_handler};
use ab_farmer_components::farm_commitments::{FarmCommitments, ShardMembershipCommitments};
use ab_farmer_components::seal_keys::{RealSealKeySubtrees, SealKeys};
use ab_farmer_components::sector::sector_size;
use ab_farmer_rpc_primitives::SlotInfo;
use ab_proof_of_space::Table;
use anyhow::anyhow;
use cast_as::CastFrom;
use clap::{Parser, Subcommand};
use criterion::{BatchSize, Criterion, Throughput};
use rayon::{ThreadPool, ThreadPoolBuildError, ThreadPoolBuilder};
use std::fs::OpenOptions;
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

#[derive(Debug, Parser)]
pub(crate) struct AuditOptions {
    /// Number of samples to collect for benchmarking purposes
    #[arg(long, default_value_t = 10)]
    sample_size: usize,
    /// Also run `single` benchmark (only useful for developers, not used by default)
    #[arg(long)]
    with_single: bool,
    /// Size of PER FARM thread pool used for farming (mostly for blocking I/O, but also for some
    /// compute-intensive operations during proving). Defaults to the number of logical CPUs
    /// on UMA systems, or the number of logical CPUs in the first NUMA node on NUMA systems, but
    /// limited to 32 threads.
    #[arg(long)]
    farming_thread_pool_size: Option<NonZeroUsize>,
    /// Disk farm to audit
    ///
    /// Example:
    ///   /path/to/directory
    disk_farm: PathBuf,
    /// Optional filter for benchmarks, must correspond to a part of benchmark name in order for
    /// benchmark to run
    filter: Option<String>,
}

#[derive(Debug, Parser)]
pub(crate) struct ProveOptions {
    /// Number of samples to collect for benchmarking purposes
    #[arg(long, default_value_t = 10)]
    sample_size: usize,
    /// Also run `single` benchmark (only useful for developers, not used by default)
    #[arg(long)]
    with_single: bool,
    /// Size of PER FARM thread pool used for farming (mostly for blocking I/O, but also for some
    /// compute-intensive operations during proving). Defaults to the number of logical CPUs
    /// on UMA systems, or the number of logical CPUs in the first NUMA node on NUMA systems, but
    /// limited to 32 threads.
    #[arg(long)]
    farming_thread_pool_size: Option<NonZeroUsize>,
    /// Disk farm to prove
    ///
    /// Example:
    ///   /path/to/directory
    disk_farm: PathBuf,
    /// Optional filter for benchmarks, must correspond to a part of benchmark name in order for
    /// benchmark to run
    filter: Option<String>,
    /// Limit number of sectors audited to specified number, this limits amount of memory used by
    /// benchmark (normal farming process doesn't use this much RAM)
    #[arg(long)]
    limit_sector_count: Option<usize>,
}

/// Arguments for benchmark
#[derive(Debug, Subcommand)]
pub(crate) enum BenchmarkArgs {
    /// Auditing benchmark
    Audit(AuditOptions),
    /// Proving benchmark
    Prove(ProveOptions),
}

fn create_thread_pool(
    farming_thread_pool_size: Option<NonZeroUsize>,
) -> Result<ThreadPool, ThreadPoolBuildError> {
    let farming_thread_pool_size = farming_thread_pool_size
        .map_or_else(recommended_number_of_farming_threads, NonZeroUsize::get);

    ThreadPoolBuilder::new()
        .thread_name(|thread_index| format!("benchmark.{thread_index}"))
        .num_threads(farming_thread_pool_size)
        .spawn_handler(tokio_rayon_spawn_handler())
        .build()
}

pub(crate) fn benchmark(benchmark_args: BenchmarkArgs) -> anyhow::Result<()> {
    match benchmark_args {
        BenchmarkArgs::Audit(audit_options) => {
            let thread_pool = create_thread_pool(audit_options.farming_thread_pool_size)?;
            thread_pool.install(|| audit(audit_options))
        }
        BenchmarkArgs::Prove(prove_options) => {
            let thread_pool = create_thread_pool(prove_options.farming_thread_pool_size)?;
            thread_pool.install(|| prove(prove_options))
        }
    }
}

fn audit(audit_options: AuditOptions) -> anyhow::Result<()> {
    let single_disk_farm_info = match SingleDiskFarm::collect_summary(
        audit_options.disk_farm.clone(),
    ) {
        SingleDiskFarmSummary::Found { info, directory: _ } => info,
        SingleDiskFarmSummary::NotFound { directory } => {
            return Err(anyhow!(
                "No single disk farm info found, make sure {} is a valid path to the farm and \
                process have permissions to access it",
                directory.display()
            ));
        }
        SingleDiskFarmSummary::Error { directory, error } => {
            return Err(anyhow!(
                "Failed to open single disk farm info, make sure {} is a valid path to the farm \
                and process have permissions to access it: {error}",
                directory.display()
            ));
        }
    };

    #[expect(clippy::rest_pattern_accessible_field, reason = "Intentional")]
    match single_disk_farm_info {
        SingleDiskFarmInfo::V0 { .. } => {
            audit_inner::<PosTable>(audit_options, single_disk_farm_info)
        }
    }
}

/// Farm commitments of the farm in `disk_farm`, which include the root of its seal key commitments
fn farm_commitments(
    disk_farm: &Path,
    single_disk_farm_info: &SingleDiskFarmInfo,
) -> anyhow::Result<FarmCommitments> {
    let identity = Identity::open(disk_farm)
        .map_err(|error| anyhow!("Failed to open identity of the farm: {error}"))?
        .ok_or_else(|| anyhow!("Identity of the farm doesn't exist"))?;
    let seal_keys_file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(disk_farm.join(SingleDiskFarm::SEAL_KEYS_FILE))
        .map_err(|error| anyhow!("Failed to open seal keys file of the farm: {error}"))?;
    let shard_membership_commitments = ShardMembershipCommitments::new(
        single_disk_farm_info.shard_membership_commitments_seed(),
        single_disk_farm_info.genesis_root(),
    );
    // Nothing is sealed, so the worker doesn't run
    let (seal_keys, _seal_keys_worker) = SealKeys::new(
        seal_keys_file,
        &identity.identity_secret().wots_secret_seed(),
        &shard_membership_commitments.seal_key_hashing_keys(),
        RealSealKeySubtrees::ALL,
    )
    .map_err(|error| anyhow!("Failed to open seal keys of the farm: {error}"))?;

    Ok(FarmCommitments::new(
        shard_membership_commitments,
        &seal_keys.seal_key_commitments_root(),
    ))
}

fn audit_inner<PosTable>(
    audit_options: AuditOptions,
    single_disk_farm_info: SingleDiskFarmInfo,
) -> anyhow::Result<()>
where
    PosTable: Table,
{
    let AuditOptions {
        sample_size,
        with_single,
        farming_thread_pool_size: _,
        disk_farm,
        filter,
    } = audit_options;
    let farm_commitments = &farm_commitments(&disk_farm, &single_disk_farm_info)?;
    let pieces_in_sector = single_disk_farm_info.pieces_in_sector();
    let sector_size = sector_size(pieces_in_sector);
    let erasure_coding = ErasureCoding::new();
    let table_generator = PosTable::generator();

    let sectors_metadata = SingleDiskFarm::read_all_sectors_metadata(&disk_farm)
        .map_err(|error| anyhow::anyhow!("Failed to read sectors metadata: {error}"))?;

    let mut criterion = Criterion::default().sample_size(sample_size);
    if let Some(filter) = filter {
        criterion = criterion.with_filter(filter);
    }
    {
        let mut group = criterion.benchmark_group("audit");
        group.throughput(Throughput::Bytes(
            u64::cast_from(sector_size) * u64::cast_from(sectors_metadata.iter().flatten().count()),
        ));
        if with_single {
            let plot = OpenOptions::new()
                .read(true)
                .open(disk_farm.join(SingleDiskFarm::PLOT_FILE))
                .map_err(|error| anyhow::anyhow!("Failed to open plot: {error}"))?;
            let plot_audit = PlotAudit::new(&plot);

            group.bench_function("plot/single", |b| {
                b.iter_batched(
                    rand::random::<[u8; 32]>,
                    |global_challenge| {
                        let options = PlotAuditOptions::<PosTable> {
                            farm_commitments,
                            slot_info: SlotInfo {
                                slot: SlotNumber::ZERO,
                                global_challenge: Blake3Hash::from(global_challenge),
                                // No solution will be found, pure audit
                                solution_range: SolutionRange::MIN,
                                shard_rotation_index: ShardRotationIndex::ZERO,
                                // Only used by farming to skip sectors due for replotting
                                history_size: HistorySize::ONE,
                            },
                            pieces_in_sector,
                            sectors_metadata: &sectors_metadata,
                            erasure_coding: &erasure_coding,
                            table_generator: &table_generator,
                        };

                        black_box(plot_audit.audit(black_box(options)))
                    },
                    BatchSize::SmallInput,
                );
            });
        }
        {
            let plot = RayonFiles::open_with(disk_farm.join(SingleDiskFarm::PLOT_FILE), |path| {
                let mut open_options = OpenOptions::new();
                open_options
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false);
                DirectIoFile::open(open_options, path)
            })
            .map_err(|error| anyhow::anyhow!("Failed to open plot: {error}"))?;
            let plot_audit = PlotAudit::new(&plot);

            group.bench_function("plot/rayon/unbuffered", |b| {
                b.iter_batched(
                    rand::random::<[u8; 32]>,
                    |global_challenge| {
                        let options = PlotAuditOptions::<PosTable> {
                            farm_commitments,
                            slot_info: SlotInfo {
                                slot: SlotNumber::ZERO,
                                global_challenge: Blake3Hash::from(global_challenge),
                                // No solution will be found, pure audit
                                solution_range: SolutionRange::MIN,
                                shard_rotation_index: ShardRotationIndex::ZERO,
                                // Only used by farming to skip sectors due for replotting
                                history_size: HistorySize::ONE,
                            },
                            pieces_in_sector,
                            sectors_metadata: &sectors_metadata,
                            erasure_coding: &erasure_coding,
                            table_generator: &table_generator,
                        };

                        black_box(plot_audit.audit(black_box(options)))
                    },
                    BatchSize::SmallInput,
                );
            });
        }
        {
            let plot = RayonFiles::open(disk_farm.join(SingleDiskFarm::PLOT_FILE))
                .map_err(|error| anyhow::anyhow!("Failed to open plot: {error}"))?;
            let plot_audit = PlotAudit::new(&plot);

            group.bench_function("plot/rayon/regular", |b| {
                b.iter_batched(
                    rand::random::<[u8; 32]>,
                    |global_challenge| {
                        let options = PlotAuditOptions::<PosTable> {
                            farm_commitments,
                            slot_info: SlotInfo {
                                slot: SlotNumber::ZERO,
                                global_challenge: Blake3Hash::from(global_challenge),
                                // No solution will be found, pure audit
                                solution_range: SolutionRange::MIN,
                                shard_rotation_index: ShardRotationIndex::ZERO,
                                // Only used by farming to skip sectors due for replotting
                                history_size: HistorySize::ONE,
                            },
                            pieces_in_sector,
                            sectors_metadata: &sectors_metadata,
                            erasure_coding: &erasure_coding,
                            table_generator: &table_generator,
                        };

                        black_box(plot_audit.audit(black_box(options)))
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }

    criterion.final_summary();

    Ok(())
}

fn prove(prove_options: ProveOptions) -> anyhow::Result<()> {
    let single_disk_farm_info = match SingleDiskFarm::collect_summary(
        prove_options.disk_farm.clone(),
    ) {
        SingleDiskFarmSummary::Found { info, directory: _ } => info,
        SingleDiskFarmSummary::NotFound { directory } => {
            return Err(anyhow!(
                "No single disk farm info found, make sure {} is a valid path to the farm and \
                process have permissions to access it",
                directory.display()
            ));
        }
        SingleDiskFarmSummary::Error { directory, error } => {
            return Err(anyhow!(
                "Failed to open single disk farm info, make sure {} is a valid path to the farm \
                and process have permissions to access it: {error}",
                directory.display()
            ));
        }
    };

    #[expect(clippy::rest_pattern_accessible_field, reason = "Intentional")]
    match single_disk_farm_info {
        SingleDiskFarmInfo::V0 { .. } => {
            prove_inner::<PosTable>(prove_options, single_disk_farm_info)
        }
    }
}

fn prove_inner<PosTable>(
    prove_options: ProveOptions,
    single_disk_farm_info: SingleDiskFarmInfo,
) -> anyhow::Result<()>
where
    PosTable: Table,
{
    let ProveOptions {
        sample_size,
        with_single,
        farming_thread_pool_size: _,
        disk_farm,
        filter,
        limit_sector_count,
    } = prove_options;
    let farm_commitments = &farm_commitments(&disk_farm, &single_disk_farm_info)?;
    let pieces_in_sector = single_disk_farm_info.pieces_in_sector();
    let erasure_coding = ErasureCoding::new();
    let table_generator = PosTable::generator();

    let mut sectors_metadata = SingleDiskFarm::read_all_sectors_metadata(&disk_farm)
        .map_err(|error| anyhow::anyhow!("Failed to read sectors metadata: {error}"))?;
    if let Some(limit_sector_count) = limit_sector_count {
        sectors_metadata.truncate(limit_sector_count);
    }

    let mut criterion = Criterion::default().sample_size(sample_size);
    if let Some(filter) = filter {
        criterion = criterion.with_filter(filter);
    }
    {
        let mut group = criterion.benchmark_group("prove");
        if with_single {
            let plot = OpenOptions::new()
                .read(true)
                .open(disk_farm.join(SingleDiskFarm::PLOT_FILE))
                .map_err(|error| anyhow::anyhow!("Failed to open plot: {error}"))?;
            let plot_audit = PlotAudit::new(&plot);
            let mut options = PlotAuditOptions::<PosTable> {
                farm_commitments,
                slot_info: SlotInfo {
                    slot: SlotNumber::ZERO,
                    global_challenge: Blake3Hash::from(rand::random::<[u8; 32]>()),
                    // Solution is guaranteed to be found
                    solution_range: SolutionRange::MAX,
                    shard_rotation_index: ShardRotationIndex::ZERO,
                    // Only used by farming to skip sectors due for replotting
                    history_size: HistorySize::ONE,
                },
                pieces_in_sector,
                sectors_metadata: &sectors_metadata,
                erasure_coding: &erasure_coding,
                table_generator: &table_generator,
            };

            let mut audit_results = plot_audit.audit(options).unwrap();

            group.bench_function("plot/single", |b| {
                b.iter_batched(
                    || {
                        if let Some(result) = audit_results.pop() {
                            return result;
                        }

                        options.slot_info.global_challenge =
                            Blake3Hash::from(rand::random::<[u8; 32]>());
                        audit_results = plot_audit.audit(options).unwrap();

                        audit_results.pop().unwrap()
                    },
                    |(_sector_index, provable_solutions)| {
                        let mut provable_solutions = provable_solutions.unwrap();
                        while black_box(provable_solutions.next()).is_none() {
                            // Try to create one solution and exit
                        }
                    },
                    BatchSize::SmallInput,
                );
            });
        }
        {
            let plot = RayonFiles::open_with(disk_farm.join(SingleDiskFarm::PLOT_FILE), |path| {
                let mut open_options = OpenOptions::new();
                open_options
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false);
                DirectIoFile::open(open_options, path)
            })
            .map_err(|error| anyhow::anyhow!("Failed to open plot: {error}"))?;
            let plot_audit = PlotAudit::new(&plot);
            let mut options = PlotAuditOptions::<PosTable> {
                farm_commitments,
                slot_info: SlotInfo {
                    slot: SlotNumber::ZERO,
                    global_challenge: Blake3Hash::from(rand::random::<[u8; 32]>()),
                    // Solution is guaranteed to be found
                    solution_range: SolutionRange::MAX,
                    shard_rotation_index: ShardRotationIndex::ZERO,
                    // Only used by farming to skip sectors due for replotting
                    history_size: HistorySize::ONE,
                },
                pieces_in_sector,
                sectors_metadata: &sectors_metadata,
                erasure_coding: &erasure_coding,
                table_generator: &table_generator,
            };

            let mut audit_results = plot_audit.audit(options).unwrap();

            group.bench_function("plot/rayon/unbuffered", |b| {
                b.iter_batched(
                    || {
                        if let Some(result) = audit_results.pop() {
                            return result;
                        }

                        options.slot_info.global_challenge =
                            Blake3Hash::from(rand::random::<[u8; 32]>());
                        audit_results = plot_audit.audit(options).unwrap();

                        audit_results.pop().unwrap()
                    },
                    |(_sector_index, provable_solutions)| {
                        let mut provable_solutions = provable_solutions.unwrap();
                        while black_box(provable_solutions.next()).is_none() {
                            // Try to create one solution and exit
                        }
                    },
                    BatchSize::SmallInput,
                );
            });
        }
        {
            let plot = RayonFiles::open(disk_farm.join(SingleDiskFarm::PLOT_FILE))
                .map_err(|error| anyhow::anyhow!("Failed to open plot: {error}"))?;
            let plot_audit = PlotAudit::new(&plot);
            let mut options = PlotAuditOptions::<PosTable> {
                farm_commitments,
                slot_info: SlotInfo {
                    slot: SlotNumber::ZERO,
                    global_challenge: Blake3Hash::from(rand::random::<[u8; 32]>()),
                    // Solution is guaranteed to be found
                    solution_range: SolutionRange::MAX,
                    shard_rotation_index: ShardRotationIndex::ZERO,
                    // Only used by farming to skip sectors due for replotting
                    history_size: HistorySize::ONE,
                },
                pieces_in_sector,
                sectors_metadata: &sectors_metadata,
                erasure_coding: &erasure_coding,
                table_generator: &table_generator,
            };

            let mut audit_results = plot_audit.audit(options).unwrap();

            group.bench_function("plot/rayon/regular", |b| {
                b.iter_batched(
                    || {
                        if let Some(result) = audit_results.pop() {
                            return result;
                        }

                        options.slot_info.global_challenge =
                            Blake3Hash::from(rand::random::<[u8; 32]>());
                        audit_results = plot_audit.audit(options).unwrap();

                        audit_results.pop().unwrap()
                    },
                    |(_sector_index, provable_solutions)| {
                        let mut provable_solutions = provable_solutions.unwrap();
                        while black_box(provable_solutions.next()).is_none() {
                            // Try to create one solution and exit
                        }
                    },
                    BatchSize::SmallInput,
                );
            });
        }
    }

    criterion.final_summary();

    Ok(())
}
