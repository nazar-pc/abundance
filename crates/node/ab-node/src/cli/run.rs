mod chain_spec;
#[cfg(test)]
mod tests;

use crate::cli::CliCommand;
use crate::cli::run::chain_spec::ChainSpec;
use crate::storage_backend::FileStorageBackend;
use crate::{DEV_PAGE_GROUP_SIZE, Error, PAGE_GROUP_SIZE};
use ab_cli_utils::shutdown_signal;
use ab_client_api::{ChainInfo, ChainSyncStatus};
use ab_client_archiving::task::{SegmentArchiverTaskError, create_segment_archiver_task};
use ab_client_block_authoring::beacon_chain::BeaconChainBlockProducer;
use ab_client_block_authoring::slot_worker::{SlotWorker, SlotWorkerOptions};
use ab_client_block_builder::beacon_chain::BeaconChainBlockBuilder;
use ab_client_block_import::beacon_chain::BeaconChainBlockImport;
use ab_client_block_verification::beacon_chain::BeaconChainBlockVerification;
use ab_client_database::storage_backend::OwnedPages;
use ab_client_database::worker::ClientDatabaseWorkerError;
use ab_client_database::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatError, ClientDatabaseFormatOptions,
    ClientDatabaseOptions, GenesisBlockBuilderResult, OpenedClientDatabase,
};
use ab_client_informer::run_informer;
use ab_client_proof_of_time::source::block_import::BestBlockPotInfo;
use ab_client_proof_of_time::source::timekeeper::Timekeeper;
use ab_client_proof_of_time::source::{PotSourceWorker, init_pot_state};
use ab_client_proof_of_time::verifier::PotVerifier;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::pot::PotParametersChange;
use ab_core_primitives::segments::{HistorySize, RecordedHistorySegment};
use ab_direct_io_file::DirectIoFile;
use ab_erasure_coding::ErasureCoding;
use ab_networking::libp2p::Multiaddr;
use ab_node_rpc_server::{FarmerRpcConfig, FarmerRpcWorker};
use ab_proof_of_space::chia::ChiaTable;
use bytesize::ByteSize;
use cast_as::CastFrom;
use clap::{Parser, ValueEnum};
use core_affinity::CoreId;
use fs4::FileExt;
use futures::channel::mpsc;
use futures::prelude::*;
use futures::select;
use futures::task::noop_waker_ref;
use gdt_cpus::{ThreadPriority, set_thread_priority};
use std::collections::HashSet;
use std::fs::{OpenOptions, TryLockError};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::pin::pin;
use std::task::{Context, Poll};
use std::time::Duration;
use std::{io, panic, thread};
use tokio::runtime::Handle;
use tracing::{Span, debug, error, info, warn};
use triomphe::Arc;

// TODO: Get rid of this, make verifier clean up cache based on slots of confirmed blocks
/// One entry per slot, so this is over 8 hours of slots, several times the slots of the blocks that
/// are not confirmed yet on a few forks, while still small enough to handle
const POT_VERIFIER_CACHE_SIZE: u32 = 30_000;
const INFORMER_INTERVAL: Duration = Duration::from_secs(5);
/// Number of segments up to the one the archiver resumes from whose blocks are kept in the
/// database, on chains other than the dev chain.
///
/// Farmer RPC recreates pieces of the last that many segments.
// TODO: Use it for chains other than the dev chain once they exist
#[cfg(test)]
const RETAINED_SEGMENTS: NonZeroU64 = NonZeroU64::new(5).expect("Not zero; qed");
/// Number of retained segments on the dev chain, see [`ChainKind::retained_segments()`].
///
/// Fewer segments than on other chains make the minimum size of the database smaller.
const DEV_CHAIN_RETAINED_SEGMENTS: NonZeroU64 = NonZeroU64::new(2).expect("Not zero; qed");
/// Reference value of the max block size of the beacon chain.
///
/// It is hard-coded, since the database needs it before the beacon chain can be queried. Other
/// shards will use the value from beacon chain state.
const BEACON_CHAIN_MAX_BLOCK_SIZE: u32 = 5 * 1024 * 1024;
/// Default of `--upper-bound-history-size`
const UPPER_BOUND_HISTORY_SIZE: ByteSize = ByteSize::pib(1);
/// Default of `--upper-bound-history-size` in `--dev` mode
const DEV_UPPER_BOUND_HISTORY_SIZE: ByteSize = ByteSize::tib(1);
/// Default of `--upper-bound-global-history-size`
const UPPER_BOUND_GLOBAL_HISTORY_SIZE: ByteSize = ByteSize::pib(10);
/// Default of `--upper-bound-global-history-size` in `--dev` mode
const DEV_UPPER_BOUND_GLOBAL_HISTORY_SIZE: ByteSize = ByteSize::tib(10);
/// Default of `--orphaned-blocks-budget`
const ORPHANED_BLOCKS_BUDGET: ByteSize = ByteSize::gib(4);
/// Default of `--orphaned-blocks-budget` in `--dev` mode
const DEV_ORPHANED_BLOCKS_BUDGET: ByteSize = ByteSize::mib(256);

type PosTable = ChiaTable;

#[derive(Debug, Clone)]
struct ChainSyncStatusPlaceholder;

impl ChainSyncStatus for ChainSyncStatusPlaceholder {
    #[inline(always)]
    fn target_block_number(&self) -> BlockNumber {
        BlockNumber::from(0)
    }

    #[inline(always)]
    fn is_syncing(&self) -> bool {
        false
    }

    #[inline(always)]
    fn is_offline(&self) -> bool {
        false
    }
}

/// Error for [`Run`]
#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    /// Bad option
    #[error("Bad option: {error}")]
    BadOption {
        /// Low-level error
        error: &'static str,
    },
    /// Failed to compute the minimum size of the database
    #[error("Failed to compute the minimum size of the database: {error}")]
    MinDatabaseSize {
        /// Low-level error
        error: ClientDatabaseError,
    },
    /// Failed to create a temporary database
    #[error("Failed to create a temporary database: {error}")]
    TemporaryDatabase {
        /// Low-level error
        error: io::Error,
    },
    /// Database path required
    #[error("Database path required, specify it with `--db-path`")]
    DatabasePathRequired,
    /// Failed to open the database file
    #[error("Failed to open the database file: {error}")]
    OpenDatabaseFile {
        /// Low-level error
        error: io::Error,
    },
    /// The database is already in use by another process
    #[error("The database is already in use by another process")]
    DatabaseInUse,
    /// Failed to lock the database file
    #[error("Failed to lock the database file: {error}")]
    LockDatabaseFile {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to allocate the database
    #[error("Failed to allocate the database: {error}")]
    AllocateDatabase {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to instantiate the storage backend
    #[error("Failed to instantiate the storage backend: {error}")]
    InstantiateStorageBackend {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to format the database
    #[error("Failed to format the database: {error}")]
    FormatDatabase {
        /// Low-level error
        #[from]
        error: ClientDatabaseFormatError,
    },
    /// Failed to open the client database
    #[error("Failed to open the client database: {error}")]
    OpenClientDatabase {
        /// Low-level error
        #[from]
        error: ClientDatabaseError,
    },
    /// Client database worker failed
    #[error("Client database worker failed: {error}")]
    ClientDatabaseWorker {
        /// Low-level error
        error: ClientDatabaseWorkerError,
    },
    /// Client database worker exited
    #[error("Client database worker exited")]
    ClientDatabaseWorkerExited,
    /// Failed to spawn the timekeeper thread
    #[error("Failed to spawn the timekeeper thread: {error}")]
    SpawnTimekeeperThread {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to create a segment archiver task
    #[error("Failed to create a segment archiver task: {error}")]
    SegmentArchiverTask {
        /// Low-level error
        #[from]
        error: SegmentArchiverTaskError,
    },
    /// Failed to start farmer RPC server
    #[error("Failed to start farmer RPC server: {error}")]
    FarmerRpcServer {
        /// Low-level error
        error: io::Error,
    },
}

// TODO: Support loading serialized chain spec from a file?
/// Chain kind
#[derive(Debug, Copy, Clone, ValueEnum)]
pub(crate) enum ChainKind {
    Dev,
}

impl ChainKind {
    /// Chain spec of this chain
    fn chain_spec(self) -> ChainSpec {
        match self {
            Self::Dev => ChainSpec::new(),
        }
    }

    /// Number of segments up to the one the archiver resumes from whose blocks are kept in the
    /// database of this chain.
    ///
    /// Farmer RPC recreates pieces of the last that many segments.
    pub(crate) fn retained_segments(self) -> NonZeroU64 {
        match self {
            Self::Dev => DEV_CHAIN_RETAINED_SEGMENTS,
        }
    }
}

/// History size of `size` bytes of blockchain history, rounded up to whole segments of
/// [`RecordedHistorySegment::SIZE`] bytes, at least one
fn history_size(size: ByteSize) -> HistorySize {
    let segment_size = u64::cast_from(RecordedHistorySegment::SIZE);

    HistorySize::new(
        NonZeroU64::new(size.as_u64().div_ceil(segment_size)).unwrap_or(NonZeroU64::MIN),
    )
}

/// Options that determine the minimum size of the database
#[derive(Debug, Parser)]
pub(crate) struct DatabaseSizeOptions {
    /// Expected upper bound of the size of blockchain history of each shard, the same value for
    /// every shard.
    ///
    /// The database keeps segment headers of the whole history, so its minimum size depends on
    /// this. Rounded up to whole segments, at least one. 1 PiB by default, 1 TiB in `--dev` mode.
    #[arg(long)]
    upper_bound_history_size: Option<ByteSize>,
    /// Expected upper bound of the size of blockchain history of all shards together.
    ///
    /// Only the beacon chain uses it. Its database keeps super segment headers of the whole
    /// history and the highest local segment indices of shards, so its minimum size depends on
    /// this. Rounded up to whole segments, at least one. 10 PiB by default, 10 TiB in `--dev`
    /// mode.
    #[arg(long)]
    upper_bound_global_history_size: Option<ByteSize>,
    /// Space that blocks orphaned by reorgs may take in the database.
    ///
    /// Blocks are written to the database before they are confirmed, unless orphaned blocks take
    /// more than this. 4 GiB by default, 256 MiB in `--dev` mode.
    #[arg(long)]
    orphaned_blocks_budget: Option<ByteSize>,
}

impl DatabaseSizeOptions {
    /// Use `--dev` mode defaults for options that are not specified
    pub(crate) fn set_dev_defaults(&mut self) {
        self.upper_bound_history_size
            .get_or_insert(DEV_UPPER_BOUND_HISTORY_SIZE);
        self.upper_bound_global_history_size
            .get_or_insert(DEV_UPPER_BOUND_GLOBAL_HISTORY_SIZE);
        self.orphaned_blocks_budget
            .get_or_insert(DEV_ORPHANED_BLOCKS_BUDGET);
    }

    /// Options of the client database of `chain` with these sizes
    pub(crate) fn client_database_options<GBB, StorageBackend>(
        &self,
        chain: ChainKind,
        genesis_block_builder: GBB,
        storage_backend: StorageBackend,
    ) -> ClientDatabaseOptions<GBB, StorageBackend> {
        let chain_spec = chain.chain_spec();
        let consensus_constants = chain_spec.consensus_constants();

        ClientDatabaseOptions {
            block_confirmation_depth: consensus_constants.block_confirmation_depth,
            shard_confirmation_depth: consensus_constants.shard_confirmation_depth,
            retarget_interval: consensus_constants.retarget_interval,
            entropy_injection_interval: consensus_constants.pot.entropy_injection_interval,
            entropy_injection_lookback_depth: consensus_constants
                .pot
                .entropy_injection_lookback_depth,
            shard_rotation_interval: consensus_constants.shard_rotation_interval,
            shard_rotation_delay: consensus_constants.shard_rotation_delay,
            retained_segments: chain.retained_segments(),
            max_block_size: BEACON_CHAIN_MAX_BLOCK_SIZE,
            upper_bound_history_size: history_size(
                self.upper_bound_history_size
                    .unwrap_or(UPPER_BOUND_HISTORY_SIZE),
            ),
            upper_bound_global_history_size: history_size(
                self.upper_bound_global_history_size
                    .unwrap_or(UPPER_BOUND_GLOBAL_HISTORY_SIZE),
            ),
            orphaned_blocks_budget: self
                .orphaned_blocks_budget
                .unwrap_or(ORPHANED_BLOCKS_BUDGET)
                .as_u64(),
            genesis_block_builder,
            storage_backend,
            ..
        }
    }
}

fn parse_timekeeper_cpu_cores(
    s: &str,
) -> Result<HashSet<usize>, Box<dyn std::error::Error + Send + Sync>> {
    if s.is_empty() {
        return Ok(HashSet::new());
    }

    let mut cpu_cores = HashSet::new();
    for s in s.split(',') {
        let mut parts = s.split('-');
        let range_start = parts
            .next()
            .ok_or("Bad string format. Must be a comma-separated list of CPU cores or ranges.")?
            .parse()?;
        if let Some(range_end) = parts.next() {
            let range_end = range_end.parse()?;

            cpu_cores.extend(range_start..=range_end);
        } else {
            cpu_cores.insert(range_start);
        }
    }

    Ok(cpu_cores)
}

/// Options for timekeeper
#[derive(Debug, Parser)]
struct TimekeeperOptions {
    /// Assigned PoT role for this node.
    #[arg(long)]
    timekeeper: bool,

    /// CPU cores that timekeeper can use.
    ///
    /// At least 2 cores should be provided, if more cores than necessary are provided, random
    /// cores out of provided will be utilized, if not enough cores are provided, timekeeper
    /// may occupy random CPU cores.
    ///
    /// Comma-separated list of individual cores or ranges of cores.
    ///
    /// Examples:
    /// * `0,1` - use cores 0 and 1
    /// * `0-3` - use cores 0, 1, 2 and 3
    /// * `0,1,6-7` - use cores 0, 1, 6 and 7
    #[arg(long, default_value = "", value_parser = parse_timekeeper_cpu_cores, verbatim_doc_comment)]
    timekeeper_cpu_cores: HashSet<usize>,
}

/// Options for DSN
#[derive(Debug, Parser)]
struct NetworkOptions {
    // TODO: Un-comment once networking stack is added to dependencies
    // /// Listen for incoming connections on these multiaddresses
    // #[arg(long, default_values_t = [
    //     Multiaddr::from(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
    //         .with(Protocol::Tcp(30433)),
    //     Multiaddr::from(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
    //         .with(Protocol::Tcp(30433))
    // ])]
    // listen_on: Vec<Multiaddr>,
    /// Bootstrap nodes
    #[arg(long = "bootstrap-node")]
    bootstrap_nodes: Vec<Multiaddr>,
    // /// Reserved peers
    // #[arg(long = "reserved-peer")]
    // reserved_peers: Vec<Multiaddr>,
    //
    // /// Maximum established incoming connection limit
    // #[arg(long, default_value_t = 50)]
    // in_connections: u32,
    //
    // /// Maximum established outgoing swarm connection limit
    // #[arg(long, default_value_t = 150)]
    // out_connections: u32,
    //
    // /// Maximum pending incoming connection limit
    // #[arg(long, default_value_t = 100)]
    // pending_in_connections: u32,
    //
    // /// Maximum pending outgoing swarm connection limit
    // #[arg(long, default_value_t = 150)]
    // pending_out_connections: u32,
    //
    // /// Known external addresses.
    // #[arg(long = "external-address")]
    // external_addresses: Vec<Multiaddr>,
}

fn derive_pot_external_entropy<'a>(
    chain_spec: &'a ChainSpec,
    maybe_pot_external_entropy: Option<&'a [u8]>,
) -> &'a [u8] {
    let maybe_chain_spec_pot_external_entropy = chain_spec.pot_external_entropy();
    if maybe_chain_spec_pot_external_entropy.is_some()
        && maybe_pot_external_entropy.is_some()
        && maybe_chain_spec_pot_external_entropy != maybe_pot_external_entropy
    {
        warn!(
            "`--pot-external-entropy` CLI argument was ignored due to chain spec having a \
            different explicit value"
        );
    }
    maybe_chain_spec_pot_external_entropy
        .or(maybe_pot_external_entropy)
        .unwrap_or_default()
}

/// Run the blockchain node
#[derive(Debug, Parser)]
pub(crate) struct Run {
    /// Path to the database file.
    ///
    /// Required unless --dev mode is used.
    #[arg(long)]
    db_path: Option<PathBuf>,
    // TODO: Use enum with chain specs instead of a string
    /// Chain kind to use
    #[arg(long)]
    chain: Option<ChainKind>,
    // TODO: Update flags in the docs once something is actually runnable
    /// Enable development mode.
    ///
    /// Implies following flags (unless customized):
    /// * `--chain dev` (unless specified explicitly)
    /// * `--farmer`
    /// * `--tmp` (unless `--db-path` specified explicitly)
    /// * `--force-synced`
    /// * `--force-authoring`
    /// * `--create-object-mappings`
    /// * `--allow-private-ips`
    /// * `--dsn-disable-bootstrap-on-start`
    /// * `--timekeeper`
    /// * `--upper-bound-history-size 1TiB` (unless specified explicitly)
    /// * `--upper-bound-global-history-size 10TiB` (unless specified explicitly)
    /// * `--orphaned-blocks-budget 256MiB` (unless specified explicitly)
    ///
    /// A temporary database uses page groups of 64 MiB instead of 256 MiB.
    #[arg(long, verbatim_doc_comment)]
    dev: bool,
    // TODO: This should take database size as an argument like on the farmer
    /// Run a temporary node.
    ///
    /// This will create a temporary database file of the minimum size and delete it when the node
    /// exits.
    #[arg(long)]
    tmp: bool,
    /// Database size options
    #[clap(flatten)]
    database_size_options: DatabaseSizeOptions,
    // TODO: This is only for farmer, would be nice to have a binary protocol instead of JSON-RPC
    /// IP and port (TCP) on which to listen for farmer RPC requests
    #[arg(long, default_value_t = SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        9944,
    ))]
    farmer_rpc_listen_on: SocketAddr,
    /// IP and port (TCP) to start Prometheus exporter on
    #[clap(long)]
    prometheus_listen_on: Option<SocketAddr>,
    /// Make the node forcefully assume it is synced, needed for network bootstrapping only. As
    /// long as two synced nodes remain on the network at any time, this doesn't need to be used.
    ///
    /// --dev mode enables this option automatically.
    #[clap(long)]
    force_synced: bool,
    /// Enable authoring even when offline, needed for network bootstrapping only.
    #[arg(long)]
    force_authoring: bool,
    // TODO: A better type than a string here
    /// External entropy, which the proof of time of the genesis block is derived from, so it
    /// determines the genesis root
    #[arg(long)]
    pot_external_entropy: Option<String>,
    /// Network options
    #[clap(flatten)]
    network_options: NetworkOptions,
    // TODO: Timekeeper should eventually be a separate binary, meaning this will only be used for
    //  `--dev` mode and timekeeper feature should probably be removed from the node
    #[clap(flatten)]
    timekeeper_options: TimekeeperOptions,
}

impl CliCommand for Run {
    fn run(self) -> Result<(), Error> {
        Ok(self.run()?)
    }
}

impl Run {
    #[tokio::main]
    async fn run(self) -> Result<(), RunError> {
        let Self {
            db_path,
            mut chain,
            dev,
            mut tmp,
            mut database_size_options,
            farmer_rpc_listen_on,
            prometheus_listen_on,
            mut force_synced,
            mut force_authoring,
            pot_external_entropy,
            network_options,
            mut timekeeper_options,
        } = self;

        let mut shutdown_signal_fut = pin!(shutdown_signal());
        // Poll once to register signal handlers and ensure a graceful shutdown later
        let _: Poll<()> =
            shutdown_signal_fut.poll_unpin(&mut Context::from_waker(noop_waker_ref()));

        let mut page_group_size = PAGE_GROUP_SIZE;

        // Development mode handling is limited to this section
        {
            if dev {
                if chain.is_none() {
                    chain = Some(ChainKind::Dev);
                }
                tmp = true;
                page_group_size = DEV_PAGE_GROUP_SIZE;
                database_size_options.set_dev_defaults();
                force_synced = true;
                force_authoring = true;
                // TODO: Un-comment once networking stack is integrated
                // network_options.allow_private_ips = true;
                timekeeper_options.timekeeper = true;
            }
        }

        let Some(chain) = chain else {
            return Err(RunError::BadOption {
                error: "Chain must be provided unless `--dev` mode is used",
            });
        };
        let chain_spec = chain.chain_spec();
        let pot_external_entropy = derive_pot_external_entropy(
            &chain_spec,
            pot_external_entropy.as_deref().map(str::as_bytes),
        );
        let genesis_block = chain_spec.genesis_block(pot_external_entropy);
        let genesis_root = *genesis_block.header.root();
        let consensus_constants = *chain_spec.consensus_constants();

        let mut maybe_tmp_file = None;
        let db_path = match db_path {
            Some(db_path) => db_path,
            None => {
                if tmp {
                    let tmp = tempfile::Builder::new()
                        .prefix("ab-node-")
                        .tempfile()
                        .map_err(|error| RunError::TemporaryDatabase { error })?;

                    maybe_tmp_file.insert(tmp).path().to_path_buf()
                } else {
                    return Err(RunError::DatabasePathRequired);
                }
            }
        };

        let file = DirectIoFile::open(
            {
                let mut open_options = OpenOptions::new();
                open_options.read(true).write(true);
                open_options
            },
            &db_path,
        )
        .map_err(|error| RunError::OpenDatabaseFile { error })?;
        // The lock is advisory on Unix, it keeps other nodes and `format-db` away from the database
        match file.file().try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(RunError::DatabaseInUse);
            }
            Err(TryLockError::Error(error)) => {
                // Some platforms may not support locking block devices
                if file.is_block_device().unwrap_or_default() {
                    warn!(
                        %error,
                        "Failed to lock the database block device, make sure it is not used by \
                        another process"
                    );
                } else {
                    return Err(RunError::LockDatabaseFile { error });
                }
            }
        }

        if maybe_tmp_file.is_some() {
            let min_num_pages = ClientDatabase::<OwnedBeaconChainBlock, ()>::min_num_pages(
                &database_size_options.client_database_options(chain, (), ()),
                page_group_size,
            )
            .map_err(|error| RunError::MinDatabaseSize { error })?;

            // The temporary file is empty, so allocation extends it to the full size
            file.file()
                .allocate(u64::from(min_num_pages) * u64::from(OwnedPages::ALIGN))
                .map_err(|error| RunError::AllocateDatabase { error })?;
        }

        let storage_backend = FileStorageBackend::new(Arc::new(file))
            .map_err(|error| RunError::InstantiateStorageBackend { error })?;

        if maybe_tmp_file.is_some() {
            ClientDatabase::<OwnedBeaconChainBlock, _>::format(
                &storage_backend,
                ClientDatabaseFormatOptions {
                    page_group_size,
                    force: true,
                },
            )
            .await?;
        }

        // TODO: Run shards:
        //  * open shards of farms and, within limits set with CLI options, other closed shards, so
        //    a crash of many nodes doesn't leave a shard without anyone to sync from
        //  * join shards of the next rotation in advance if there is enough space
        //  * keep shards that farms left open until their space is needed, farms may return to them
        //  * warn if the database is too small for the limits or for joining in advance, and return
        //    an error if a shard of a farm can't be opened
        let OpenedClientDatabase {
            beacon_chain: client_database,
            worker: client_database_worker,
            closed_shards: _,
        } = ClientDatabase::<OwnedBeaconChainBlock, _>::open(
            database_size_options.client_database_options(
                chain,
                || GenesisBlockBuilderResult {
                    block: genesis_block,
                    // TODO: Fill correct initial state
                    system_contract_states: Arc::from(Vec::new()),
                },
                storage_backend,
            ),
        )
        .await?;
        // TODO: Better thread management, probably move to its own dedicated thread
        let client_database_worker = tokio::spawn(client_database_worker.run());

        info!("✌️ Abundance {}", env!("CARGO_PKG_VERSION"));
        // TODO: Un-comment when there is a chain spec notion
        info!("📋 Chain specification: {}", chain_spec.name(),);
        info!("💾 Database path: {}", db_path.display());

        let pot_verifier = PotVerifier::new(POT_VERIFIER_CACHE_SIZE);

        // The header is not kept, the database doesn't drop blocks while they are referenced
        let pot_state = Arc::new(init_pot_state(
            client_database.best_header().header(),
            pot_verifier.clone(),
            consensus_constants.block_authoring_delay,
        ));

        let mut timekeeper_proof_receiver = None;
        if timekeeper_options.timekeeper {
            let span = Span::current();
            let (timekeeper_source, proof_receiver) = Timekeeper::new(
                Arc::clone(&pot_state),
                pot_verifier.clone(),
                consensus_constants.slot_duration,
            );
            timekeeper_proof_receiver.replace(proof_receiver);

            thread::Builder::new()
                .name("timekeeper".to_string())
                .spawn(move || {
                    let _guard = span.enter();

                    if let Some(core) = timekeeper_options.timekeeper_cpu_cores.into_iter().next()
                        && !core_affinity::set_for_current(CoreId { id: core })
                    {
                        warn!(
                            %core,
                            "Failed to set core affinity, timekeeper will run on random CPU \
                            core",
                        );
                    }

                    if let Err(error) = set_thread_priority(ThreadPriority::TimeCritical) {
                        warn!(
                            %error,
                            "Failed to set thread priority, timekeeper performance may be \
                            negatively impacted by other software running on this machine",
                        );
                    }

                    if let Err(error) = timekeeper_source.run() {
                        error!(%error, "Timekeeper exited with an error");
                    }
                })
                .map_err(|error| RunError::SpawnTimekeeperThread { error })?;
        }

        // TODO: These are currently not implementable, but should be eventually
        // let (pot_gossip_worker, to_gossip_sender, from_gossip_receiver) =
        //     PotGossipWorker::<Block>::new(
        //         pot_verifier.clone(),
        //         Arc::clone(&pot_state),
        //         StdArc::clone(&network_service),
        //         pot_gossip_notification_service,
        //         sync_service.clone(),
        //         sync_oracle.clone(),
        //     );
        // let (best_block_pot_source, best_block_pot_info_receiver) =
        //     BestBlockPotSource::new(client.clone()).map_err(|error| Error::Other(error.into()))?;
        // TODO: Code below is just a placeholder
        let (to_gossip_sender, to_gossip_receiver) = mpsc::channel(10);
        let (from_gossip_sender, from_gossip_receiver) = mpsc::channel(10);
        let (mut best_block_pot_info_sender, best_block_pot_info_receiver) = mpsc::channel(1);

        let chain_sync_status = ChainSyncStatusPlaceholder {};

        let (pot_source_worker, pot_slot_info_stream) = PotSourceWorker::new(
            timekeeper_proof_receiver,
            to_gossip_sender,
            from_gossip_receiver,
            best_block_pot_info_receiver,
            chain_sync_status.clone(),
            pot_state,
        );

        // TODO: Better thread management, probably move to its own dedicated thread
        tokio::spawn(pot_source_worker.run());

        let block_builder =
            BeaconChainBlockBuilder::new(consensus_constants, client_database.clone());

        let block_verification = BeaconChainBlockVerification::<PosTable, _, _>::new(
            consensus_constants,
            genesis_root,
            pot_verifier.clone(),
            client_database.clone(),
            chain_sync_status.clone(),
        );

        let (block_importing_notification_sender, block_importing_notification_receiver) =
            mpsc::channel(1);
        let (super_segments_sender, super_segments_receiver) = mpsc::channel(0);
        let (block_imported_notification_sender, mut block_imported_notification_receiver) =
            mpsc::channel(1);
        let block_import = BeaconChainBlockImport::<PosTable, _, _>::new(
            client_database.clone(),
            block_verification,
            block_importing_notification_sender,
            super_segments_sender,
            block_imported_notification_sender,
        );

        tokio::spawn(async move {
            while let Some(notification) = block_imported_notification_receiver.next().await {
                if !notification.is_new_best {
                    // Fork blocks don't change the PoT chain that is followed
                    continue;
                }

                let header = notification.block.header().header();
                let slot = header.consensus_info.slot + consensus_constants.block_authoring_delay;
                let pot_parameters_change = header
                    .consensus_parameters()
                    .pot_parameters_change
                    .copied()
                    .map(PotParametersChange::from);

                if let Err(error) = best_block_pot_info_sender
                    .send(BestBlockPotInfo {
                        slot,
                        pot_output: header.consensus_info.future_proof_of_time,
                        pot_parameters_change,
                    })
                    .await
                {
                    if error.is_disconnected() {
                        debug!(%error, "Failed to send best block PoT info");
                        break;
                    }
                    error!(%error, "Failed to send best block PoT info");
                }
            }
        });

        let (new_slot_notification_sender, new_slot_notification_receiver) = mpsc::channel(1);
        let (block_sealing_notification_sender, block_sealing_notification_receiver) =
            mpsc::channel(0);
        let (archived_segment_notification_sender, archived_segment_notification_receiver) =
            mpsc::channel(0);
        let (shard_membership_updates_sender, shard_membership_updates_receiver) = mpsc::channel(0);

        let erasure_coding = ErasureCoding::new();

        let farmer_rpc_worker_fut = FarmerRpcWorker::new(FarmerRpcConfig {
            listen_on: farmer_rpc_listen_on,
            genesis_root,
            consensus_constants,
            new_slot_notification_receiver,
            block_sealing_notification_receiver,
            new_super_segment_notification_receiver: super_segments_receiver,
            shard_membership_updates_sender,
            // TODO: Correct values once networking stack is integrated
            dsn_bootstrap_nodes: Vec::new(),
            beacon_chain_info: client_database.clone(),
            chain_sync_status: chain_sync_status.clone(),
            erasure_coding: erasure_coding.clone(),
            retained_segments: chain.retained_segments(),
        });
        let farmer_rpc_worker = farmer_rpc_worker_fut
            .await
            .map_err(|error| RunError::FarmerRpcServer { error })?;

        // TODO: Initialize in a blocking task
        let archiver_task = tokio::task::block_in_place(|| {
            Handle::current().block_on(create_segment_archiver_task(
                client_database.clone(),
                block_importing_notification_receiver,
                archived_segment_notification_sender,
                consensus_constants,
                erasure_coding,
            ))
        })?;

        // TODO: Better thread management, probably move to its own dedicated thread
        tokio::spawn(archiver_task);

        let block_producer =
            BeaconChainBlockProducer::new(block_builder, block_import, client_database.clone());

        let slot_worker = SlotWorker::<PosTable, _, _, _>::new(SlotWorkerOptions {
            block_producer,
            beacon_chain_info: client_database.clone(),
            chain_sync_status,
            force_authoring,
            new_slot_notification_sender,
            block_sealing_notification_sender,
            consensus_constants,
            pot_verifier,
        });

        // TODO: Better thread management, probably move to its own dedicated thread
        tokio::spawn(slot_worker.run(pot_slot_info_stream));

        // TODO: Code below is just a placeholder
        tokio::spawn(async move {
            let _from_gossip_sender = from_gossip_sender;
            let mut to_gossip_receiver = to_gossip_receiver.fuse();
            let mut archived_segment_notification_receiver =
                archived_segment_notification_receiver.fuse();
            let mut shard_membership_updates_receiver = shard_membership_updates_receiver.fuse();

            loop {
                select! {
                    _ = to_gossip_receiver.next() => {
                        // TODO
                    }
                    _ = archived_segment_notification_receiver.next() => {
                        // TODO
                    }
                    _ = shard_membership_updates_receiver.next() => {
                        // TODO
                    }
                }
            }
        });

        // TODO: Better thread management, probably move to its own dedicated thread
        tokio::spawn(farmer_rpc_worker.run());

        // TODO: Better thread management, probably move to its own dedicated thread
        tokio::spawn(async move { run_informer(&client_database, INFORMER_INTERVAL).await });

        // TODO: This is just a placeholder to keep the node running
        select! {
            () = shutdown_signal_fut.fuse() => {}
            result = client_database_worker.fuse() => {
                // Nothing is written to the client database anymore, so the node can't make
                // progress
                match result {
                    Ok(Ok(())) => {
                        return Err(RunError::ClientDatabaseWorkerExited);
                    }
                    Ok(Err(error)) => {
                        return Err(RunError::ClientDatabaseWorker { error });
                    }
                    Err(error) => {
                        if error.is_panic() {
                            panic::resume_unwind(error.into_panic());
                        }
                        return Err(RunError::ClientDatabaseWorkerExited);
                    }
                }
            }
        }

        // TODO: These should be used
        let _: bool = force_synced;
        let _: Option<_> = prometheus_listen_on;
        let _: NetworkOptions = network_options;

        Ok(())
    }
}
