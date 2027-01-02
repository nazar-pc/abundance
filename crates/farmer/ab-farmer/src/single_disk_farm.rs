//! Primary [`Farm`] implementation that deals with hardware directly
//!
//! Single disk farm is an abstraction that contains an identity, associated plot with metadata and
//! a small piece cache. It fully manages farming and plotting process, including listening to node
//! notifications, producing solutions and sealing blocks.

mod block_sealing;
pub mod farming;
pub mod identity;
mod metrics;
pub mod piece_cache;
pub mod piece_reader;
pub mod plot_cache;
mod plotted_sectors;
mod plotting;
#[cfg(test)]
mod tests;

use crate::disk_piece_cache::{DiskPieceCache, DiskPieceCacheError};
use crate::farm::{
    Farm, FarmId, FarmingError, FarmingNotification, HandlerFn, PieceCacheId, PieceReader,
    PlottedSectors, SectorUpdate,
};
use crate::node_client::NodeClient;
use crate::plotter::Plotter;
use crate::single_disk_farm::block_sealing::block_sealing;
use crate::single_disk_farm::farming::rayon_files::RayonFiles;
use crate::single_disk_farm::farming::{
    FarmingOptions, PlotAudit, farming, slot_notification_forwarder,
};
use crate::single_disk_farm::identity::{Identity, IdentityError};
use crate::single_disk_farm::metrics::SingleDiskFarmMetrics;
use crate::single_disk_farm::piece_cache::SingleDiskPieceCache;
use crate::single_disk_farm::piece_reader::DiskPieceReader;
use crate::single_disk_farm::plot_cache::DiskPlotCache;
use crate::single_disk_farm::plotted_sectors::SingleDiskPlottedSectors;
pub use crate::single_disk_farm::plotting::PlottingError;
use crate::single_disk_farm::plotting::{
    PlottingOptions, SectorPlottingOptions, plotting, read_new_segment_index_notifications,
};
use crate::utils::{AsyncJoinOnDrop, tokio_rayon_spawn_handler};
use crate::{KNOWN_PEERS_CACHE_SIZE, farm};
use ab_core_primitives::address::Address;
use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{Piece, PieceIndex, Record};
use ab_core_primitives::replot_schedule::ReplotPositionKey;
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_direct_io_file::{DirectIoFile, IoBufError, OwnedPages};
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::farm_commitments::{FarmCommitments, ShardMembershipCommitments};
use ab_farmer_components::file_ext::FileExt;
use ab_farmer_components::seal_keys::{RealSealKeySubtrees, SealKeys, SealKeysError};
use ab_farmer_components::sector::{SectorMetadataChecksummed, sector_size};
use ab_farmer_rpc_primitives::{FarmerAppInfo, FarmerShardMembershipInfo, SolutionResponse};
use ab_networking::KnownPeersManager;
use ab_proof_of_space::Table;
use async_lock::{Mutex as AsyncMutex, RwLock as AsyncRwLock};
use async_trait::async_trait;
use bytesize::ByteSize;
use cast_as::CastFrom;
use event_listener_primitives::{Bag, HandlerId};
use fs4::FileExt as _;
use futures::channel::{mpsc, oneshot};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, StreamExt, select};
use parking_lot::Mutex;
use prometheus_client::registry::Registry;
use rayon::prelude::*;
use rayon::{ThreadPoolBuildError, ThreadPoolBuilder};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::Write;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use std::{fmt, fs, io};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, watch};
use tokio::task;
use tracing::{Instrument, Span, error, info, trace, warn};
use triomphe::Arc;

// Refuse to compile on non-64-bit platforms, offsets may fail on those when converting from u64 to
// usize depending on chain parameters
const {
    assert!(size_of::<usize>() >= size_of::<u64>());
}

/// Reserve 1M of space for farm info (for potential future expansion)
const RESERVED_FARM_INFO: u64 = 1024 * 1024;
/// Maximum random delay before the farmer acts on a new super segment, which gives newly archived
/// pieces time to spread over the network.
///
/// A burst of super segments costs at most one extra delay, since the node client keeps only the
/// newest one. Sectors that become due for replotting are not farmed during the delay.
const NEW_SEGMENT_PROCESSING_DELAY: Duration = Duration::from_mins(10);
/// Maximum number of sector metadata entries read from the metadata file at once, about 1 MiB
const SECTOR_METADATA_READ_BATCH: u16 = {
    let batch = 1024 * 1024 / SectorMetadataChecksummed::disk_size();
    assert!(batch > 0);
    batch.strict_cast::<u16>()
};

/// Size of an entry with metadata of one sector in the metadata file
fn sector_metadata_entry_size() -> u64 {
    u64::from(SectorMetadataChecksummed::DISK_PAGES) * u64::from(OwnedPages::ALIGN)
}

/// Offset of metadata of the sector with `sector_index` in the metadata file
fn sector_metadata_offset(sector_index: SectorIndex) -> u64 {
    u64::from(sector_index) * sector_metadata_entry_size()
}

/// Read metadata of `sector_count` sectors starting with `first_sector_index` from `metadata_file`
/// at once and append it to `sectors_metadata`, `None` for sectors that are not plotted.
///
/// `buffer` is returned for reuse. Nothing is appended in case of an error.
fn read_sectors_metadata_batch(
    metadata_file: &DirectIoFile,
    buffer: OwnedPages,
    first_sector_index: u16,
    sector_count: u16,
    sectors_metadata: &mut Vec<Option<SectorMetadataChecksummed>>,
) -> Result<OwnedPages, IoBufError<OwnedPages>> {
    let buffer = metadata_file.read_pages_at(
        buffer,
        u32::from(sector_count) * SectorMetadataChecksummed::DISK_PAGES,
        sector_metadata_offset(SectorIndex::from(first_sector_index))
            / u64::from(OwnedPages::ALIGN),
    )?;

    // Whole entries were read, so there is no remainder
    let (sectors_metadata_bytes, _remainder) = buffer
        .as_slice()
        .as_chunks::<{ SectorMetadataChecksummed::disk_size() }>();
    for (sector_index, sector_metadata_bytes) in (first_sector_index..)
        .map(SectorIndex::from)
        .zip(sectors_metadata_bytes)
    {
        // Metadata of a sector that is not plotted was either never written or is corrupted,
        // either way it fails to decode or belongs to a different sector
        let maybe_sector_metadata =
            SectorMetadataChecksummed::decode_from_disk(sector_metadata_bytes)
                .ok()
                .filter(|sector_metadata| sector_metadata.sector_index == sector_index);
        sectors_metadata.push(maybe_sector_metadata);
    }

    Ok(buffer)
}

/// Read metadata of `sector_count` sectors from `metadata_file` in batches of up to
/// [`SECTOR_METADATA_READ_BATCH`] sectors, `None` for sectors that are not plotted.
///
/// A sector whose metadata can't be read is considered not plotted, the same as one with corrupted
/// metadata, so it will be plotted again. An error is only returned if metadata can't be read for
/// any of the sectors.
fn read_sectors_metadata(
    metadata_file: &DirectIoFile,
    sector_count: u16,
) -> Result<Vec<Option<SectorMetadataChecksummed>>, IoBufError<OwnedPages>> {
    let mut sectors_metadata = Vec::with_capacity(usize::from(sector_count));
    let mut any_sector_read = false;
    let mut last_error = None;
    let mut buffer = OwnedPages::EMPTY;

    for first_sector_index in (0..sector_count).step_by(usize::from(SECTOR_METADATA_READ_BATCH)) {
        let batch_len = SECTOR_METADATA_READ_BATCH.min(sector_count - first_sector_index);
        let batch_result = read_sectors_metadata_batch(
            metadata_file,
            buffer,
            first_sector_index,
            batch_len,
            &mut sectors_metadata,
        );
        let batch_error = match batch_result {
            Ok(batch_buffer) => {
                any_sector_read = true;
                buffer = batch_buffer;
                continue;
            }
            Err(error) => error,
        };
        buffer = batch_error.buffer;

        // Only some of the sectors in the batch may be affected, so read them one by one
        for sector_index in first_sector_index..first_sector_index + batch_len {
            let sector_result = read_sectors_metadata_batch(
                metadata_file,
                buffer,
                sector_index,
                1,
                &mut sectors_metadata,
            );
            buffer = match sector_result {
                Ok(buffer) => {
                    any_sector_read = true;
                    buffer
                }
                Err(IoBufError { error, buffer }) => {
                    warn!(
                        %sector_index,
                        %error,
                        "Failed to read sector metadata, the sector will be plotted again"
                    );
                    sectors_metadata.push(None);
                    last_error.replace(error);
                    buffer
                }
            };
        }
    }

    // The problem is with the whole file rather than with individual sectors
    if !any_sector_read && let Some(error) = last_error {
        return Err(IoBufError { error, buffer });
    }

    Ok(sectors_metadata)
}

/// Exclusive lock for single disk farm info file, ensuring no concurrent edits by cooperating
/// processes is done
#[derive(Debug)]
#[must_use = "Lock file must be kept around or as long as farm is used"]
pub struct SingleDiskFarmInfoLock {
    _file: File,
}

/// Important information about the contents of the `SingleDiskFarm`
#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SingleDiskFarmInfo {
    /// V0 of the info
    #[serde(rename_all = "camelCase")]
    V0 {
        /// ID of the farm
        id: FarmId,
        /// Genesis root of the beacon chain used for farm creation
        genesis_root: BlockRoot,
        /// Secret seed of shard membership commitment chains of the farm
        shard_membership_commitments_seed: ShardMembershipCommitmentsSeed,
        /// How many pieces does one sector contain.
        pieces_in_sector: u16,
        /// How much space in bytes is allocated for this farm
        allocated_space: u64,
    },
}

impl SingleDiskFarmInfo {
    const FILE_NAME: &'static str = "single_disk_farm.json";

    /// Create a new instance
    pub fn new(
        id: FarmId,
        genesis_root: BlockRoot,
        shard_membership_commitments_seed: ShardMembershipCommitmentsSeed,
        pieces_in_sector: u16,
        allocated_space: u64,
    ) -> Self {
        Self::V0 {
            id,
            genesis_root,
            shard_membership_commitments_seed,
            pieces_in_sector,
            allocated_space,
        }
    }

    /// Load `SingleDiskFarm` from path is supposed to be stored, `None` means no info file was
    /// found, happens during first start.
    pub fn load_from(directory: &Path) -> io::Result<Option<Self>> {
        let bytes = match fs::read(directory.join(Self::FILE_NAME)) {
            Ok(bytes) => bytes,
            Err(error) => {
                return if error.kind() == io::ErrorKind::NotFound {
                    Ok(None)
                } else {
                    Err(error)
                };
            }
        };

        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Store `SingleDiskFarm` info to path, so it can be loaded again upon restart.
    ///
    /// Can optionally return a lock.
    pub fn store_to(
        &self,
        directory: &Path,
        lock: bool,
    ) -> io::Result<Option<SingleDiskFarmInfoLock>> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(Self::FILE_NAME))?;
        if lock {
            file.try_lock()?;
        }
        file.set_len(0)?;
        file.write_all(&serde_json::to_vec(self).expect("Info serialization never fails; qed"))?;

        Ok(lock.then_some(SingleDiskFarmInfoLock { _file: file }))
    }

    /// Try to acquire exclusive lock on the single disk farm info file, ensuring no concurrent
    /// edits by cooperating processes is done
    pub fn try_lock(directory: &Path) -> io::Result<SingleDiskFarmInfoLock> {
        let file = File::open(directory.join(Self::FILE_NAME))?;
        file.try_lock()?;

        Ok(SingleDiskFarmInfoLock { _file: file })
    }

    /// ID of the farm
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Do not need other fields"
    )]
    pub fn id(&self) -> &FarmId {
        let Self::V0 { id, .. } = self;
        id
    }

    /// Genesis hash of the chain used for farm creation
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Do not need other fields"
    )]
    pub fn genesis_root(&self) -> &BlockRoot {
        let Self::V0 { genesis_root, .. } = self;
        genesis_root
    }

    /// Secret seed of shard membership commitment chains of the farm
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Do not need other fields"
    )]
    pub fn shard_membership_commitments_seed(&self) -> &ShardMembershipCommitmentsSeed {
        let Self::V0 {
            shard_membership_commitments_seed,
            ..
        } = self;
        shard_membership_commitments_seed
    }

    /// How many pieces does one sector contain
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Do not need other fields"
    )]
    pub fn pieces_in_sector(&self) -> u16 {
        match self {
            SingleDiskFarmInfo::V0 {
                pieces_in_sector, ..
            } => *pieces_in_sector,
        }
    }

    /// How much space in bytes is allocated for this farm
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Do not need other fields"
    )]
    pub fn allocated_space(&self) -> u64 {
        match self {
            SingleDiskFarmInfo::V0 {
                allocated_space, ..
            } => *allocated_space,
        }
    }
}

/// Summary of single disk farm for presentational purposes
#[derive(Debug)]
pub enum SingleDiskFarmSummary {
    /// Farm was found and read successfully
    Found {
        /// Farm info
        info: SingleDiskFarmInfo,
        /// Path to directory where farm is stored.
        directory: PathBuf,
    },
    /// Farm was not found
    NotFound {
        /// Path to directory where farm is stored.
        directory: PathBuf,
    },
    /// Failed to open farm
    Error {
        /// Path to directory where farm is stored.
        directory: PathBuf,
        /// Error itself
        error: io::Error,
    },
}

/// Options used to open single disk farm
#[derive(Debug)]
pub struct SingleDiskFarmOptions<'a, NC>
where
    NC: Clone,
{
    /// Path to directory where farm is stored.
    pub directory: PathBuf,
    /// Information necessary for farmer application
    pub farmer_app_info: FarmerAppInfo,
    /// The amount of space in bytes that was allocated
    pub allocated_space: u64,
    /// How many pieces one sector is supposed to contain (max)
    pub max_pieces_in_sector: u16,
    /// RPC client connected to the node
    pub node_client: NC,
    /// Address where farming rewards should go
    pub reward_address: Address,
    /// Plotter
    pub plotter: StdArc<dyn Plotter + Send + Sync>,
    /// Erasure coding instance to use.
    pub erasure_coding: ErasureCoding,
    /// Percentage of allocated space dedicated for caching purposes
    pub cache_percentage: u8,
    /// Thread pool size used for farming (mostly for blocking I/O, but also for some
    /// compute-intensive operations during proving and for generating seal key commitments once
    /// per identity)
    pub farming_thread_pool_size: usize,
    /// Notification for plotter to start, can be used to delay plotting until some initialization
    /// has happened externally
    pub plotting_delay: Option<oneshot::Receiver<()>>,
    /// Global mutex that can restrict concurrency of resource-intensive operations and make sure
    /// that those operations that are very sensitive (like proving) have all the resources
    /// available to them for the highest probability of success
    pub global_mutex: Arc<AsyncMutex<()>>,
    /// How many sectors a will be plotted concurrently per farm
    pub max_plotting_sectors_per_farm: NonZeroUsize,
    /// Disable farm locking, for example if file system doesn't support it
    pub disable_farm_locking: bool,
    /// Prometheus registry
    pub registry: Option<&'a Mutex<&'a mut Registry>>,
    /// Whether to create a farm if it doesn't yet exist
    pub create: bool,
}

/// Errors happening when trying to create/open single disk farm
#[derive(Debug, Error)]
pub enum SingleDiskFarmError {
    /// Failed to open or create identity
    #[error("Failed to open or create identity: {0}")]
    FailedToOpenIdentity(#[from] IdentityError),
    /// Seal keys file of the identity doesn't exist
    #[error(
        "Seal keys file doesn't exist, using the identity of the farm without it could reuse seal \
        keys, the farm needs to be wiped"
    )]
    SealKeysFileMissing,
    /// Failed to open or create seal keys
    #[error("Failed to open or create seal keys: {0}")]
    FailedToOpenSealKeys(#[from] SealKeysError),
    /// Farm is likely already in use, make sure no other farmer is using it
    #[error("Farm is likely already in use, make sure no other farmer is using it: {0}")]
    LikelyAlreadyInUse(io::Error),
    /// I/O error occurred
    #[error("Single disk farm I/O error: {0}")]
    Io(#[from] io::Error),
    /// Failed to spawn task for blocking thread
    #[error("Failed to spawn task for blocking thread: {0}")]
    TokioJoinError(#[from] task::JoinError),
    /// Piece cache error
    #[error("Piece cache error: {0}")]
    PieceCacheError(#[from] DiskPieceCacheError),
    /// Can't preallocate metadata file, probably not enough space on disk
    #[error("Can't preallocate metadata file, probably not enough space on disk: {0}")]
    CantPreallocateMetadataFile(io::Error),
    /// Can't preallocate plot file, probably not enough space on disk
    #[error("Can't preallocate plot file, probably not enough space on disk: {0}")]
    CantPreallocatePlotFile(io::Error),
    /// Wrong chain (genesis hash)
    #[error(
        "Genesis hash of farm {id} {wrong_chain} is different from {correct_chain} when farm was \
        created, it is not possible to use farm on a different chain"
    )]
    WrongChain {
        /// Farm ID
        id: FarmId,
        /// Hex-encoded genesis hash during farm creation
        // TODO: Wrapper type with `Display` impl for genesis hash
        correct_chain: String,
        /// Hex-encoded current genesis hash
        wrong_chain: String,
    },
    /// Identity doesn't match the one the farm was created with
    #[error(
        "Identity of farm {id} is different from the one the farm was created with, something went \
        wrong, likely due to manual edits"
    )]
    IdentityMismatch {
        /// Farm ID
        id: FarmId,
    },
    /// Invalid number pieces in sector
    #[error(
        "Invalid number pieces in sector: max supported {max_supported}, farm initialized with \
        {initialized_with}"
    )]
    InvalidPiecesInSector {
        /// Farm ID
        id: FarmId,
        /// Max supported pieces in sector
        max_supported: u16,
        /// Number of pieces in sector farm is initialized with
        initialized_with: u16,
    },
    /// Allocated space is not enough for one sector
    #[error(
        "Allocated space is not enough for one sector. \
        The lowest acceptable value for allocated space is {min_space} bytes, \
        provided {allocated_space} bytes."
    )]
    InsufficientAllocatedSpace {
        /// Minimal allocated space
        min_space: u64,
        /// Current allocated space
        allocated_space: u64,
    },
    /// Farm is too large
    #[error(
        "Farm is too large: allocated {allocated_sectors} sectors ({allocated_space} bytes), max \
        supported is {max_sectors} ({max_space} bytes). Consider creating multiple smaller farms \
        instead."
    )]
    FarmTooLarge {
        /// Allocated space
        allocated_space: u64,
        /// Allocated space in sectors
        allocated_sectors: u64,
        /// Max supported allocated space
        max_space: u64,
        /// Max supported allocated space in sectors
        max_sectors: u16,
    },
    /// Failed to create thread pool
    #[error("Failed to create thread pool: {0}")]
    FailedToCreateThreadPool(ThreadPoolBuildError),
}

impl<B> From<IoBufError<B>> for SingleDiskFarmError {
    #[inline]
    fn from(error: IoBufError<B>) -> Self {
        Self::Io(error.into())
    }
}

/// Errors happening during scrubbing
#[derive(Debug, Error)]
pub enum SingleDiskFarmScrubError {
    /// Farm is likely already in use, make sure no other farmer is using it
    #[error("Farm is likely already in use, make sure no other farmer is using it: {0}")]
    LikelyAlreadyInUse(io::Error),
    /// Failed to determine file size
    #[error("Failed to file size of {file}: {error}")]
    FailedToDetermineFileSize {
        /// Affected file
        file: PathBuf,
        /// Low-level error
        error: io::Error,
    },
    /// Failed to write bytes from file
    #[error("Failed to write {size} bytes from {file} at offset {offset}: {error}")]
    FailedToWriteBytes {
        /// Affected file
        file: PathBuf,
        /// Number of bytes to read
        size: u64,
        /// Offset in the file
        offset: u64,
        /// Low-level error
        error: io::Error,
    },
    /// Farm info file does not exist
    #[error("Farm info file does not exist at {file}")]
    FarmInfoFileDoesNotExist {
        /// Info file
        file: PathBuf,
    },
    /// Farm info can't be opened
    #[error("Farm info at {file} can't be opened: {error}")]
    FarmInfoCantBeOpened {
        /// Info file
        file: PathBuf,
        /// Low-level error
        error: io::Error,
    },
    /// Identity file does not exist
    #[error("Identity file does not exist at {file}")]
    IdentityFileDoesNotExist {
        /// Identity file
        file: PathBuf,
    },
    /// Identity can't be opened
    #[error("Identity at {file} can't be opened: {error}")]
    IdentityCantBeOpened {
        /// Identity file
        file: PathBuf,
        /// Low-level error
        error: IdentityError,
    },
    /// Identity doesn't match the one in the disk farm info
    #[error("Identity doesn't match the one in the disk farm info")]
    IdentityMismatch,
    /// Metadata file does not exist
    #[error("Metadata file does not exist at {file}")]
    MetadataFileDoesNotExist {
        /// Metadata file
        file: PathBuf,
    },
    /// Metadata can't be opened
    #[error("Metadata at {file} can't be opened: {error}")]
    MetadataCantBeOpened {
        /// Metadata file
        file: PathBuf,
        /// Low-level error
        error: io::Error,
    },
    /// Cache can't be opened
    #[error("Cache at {file} can't be opened: {error}")]
    CacheCantBeOpened {
        /// Cache file
        file: PathBuf,
        /// Low-level error
        error: io::Error,
    },
}

/// Errors that happen in background tasks
#[derive(Debug, Error)]
pub enum BackgroundTaskError {
    /// Plotting error
    #[error(transparent)]
    Plotting(#[from] PlottingError),
    /// Farming error
    #[error(transparent)]
    Farming(#[from] FarmingError),
    /// Block sealing
    #[error(transparent)]
    BlockSealing(#[from] anyhow::Error),
    /// Seal keys
    #[error("Seal keys error: {0}")]
    SealKeys(#[from] SealKeysError),
    /// Background task panicked
    #[error("Background task {task} panicked")]
    BackgroundTaskPanicked {
        /// Name of the task
        task: String,
    },
}

type BackgroundTask = Pin<Box<dyn Future<Output = Result<(), BackgroundTaskError>> + Send>>;

/// Scrub target
#[derive(Debug, Copy, Clone)]
pub enum ScrubTarget {
    /// Scrub everything
    All,
    /// Scrub just metadata
    Metadata,
    /// Scrub metadata and corresponding plot
    Plot,
    /// Only scrub cache
    Cache,
}

impl fmt::Display for ScrubTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::All => f.write_str("all"),
            Self::Metadata => f.write_str("metadata"),
            Self::Plot => f.write_str("plot"),
            Self::Cache => f.write_str("cache"),
        }
    }
}

impl FromStr for ScrubTarget {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "all" => Ok(Self::All),
            "metadata" => Ok(Self::Metadata),
            "plot" => Ok(Self::Plot),
            "cache" => Ok(Self::Cache),
            s => Err(format!("Can't parse {s} as `ScrubTarget`")),
        }
    }
}

impl ScrubTarget {
    fn metadata(self) -> bool {
        match self {
            Self::All | Self::Metadata | Self::Plot => true,
            Self::Cache => false,
        }
    }

    fn plot(self) -> bool {
        match self {
            Self::All | Self::Plot => true,
            Self::Metadata | Self::Cache => false,
        }
    }

    fn cache(self) -> bool {
        match self {
            Self::All | Self::Cache => true,
            Self::Metadata | Self::Plot => false,
        }
    }
}

struct AllocatedSpaceDistribution {
    piece_cache_file_size: u64,
    piece_cache_capacity: u32,
    plot_file_size: u64,
    target_sector_count: u16,
    metadata_file_size: u64,
}

impl AllocatedSpaceDistribution {
    fn new(
        allocated_space: u64,
        sector_size: u64,
        cache_percentage: u8,
        sector_metadata_size: u64,
    ) -> Result<Self, SingleDiskFarmError> {
        let single_sector_overhead = sector_size + sector_metadata_size;
        // Fixed space usage regardless of plot size
        let fixed_space_usage = RESERVED_FARM_INFO
            + u64::cast_from(Identity::file_size())
            + u64::cast_from(SealKeys::STORAGE_SIZE)
            + u64::cast_from(KnownPeersManager::file_size(KNOWN_PEERS_CACHE_SIZE));
        // Calculate how many sectors can fit
        let target_sector_count = {
            let potentially_plottable_space = allocated_space.saturating_sub(fixed_space_usage)
                / 100
                * (100 - u64::from(cache_percentage));
            // Do the rounding to make sure we have exactly as much space as fits whole number of
            // sectors, account for disk sector size just in case
            (potentially_plottable_space - u64::from(OwnedPages::ALIGN)) / single_sector_overhead
        };

        if target_sector_count == 0 {
            let mut single_plot_with_cache_space =
                single_sector_overhead.div_ceil(100 - u64::from(cache_percentage)) * 100;
            // Cache must not be empty, ensure it contains at least one element even if
            // percentage-wise it will use more space
            if single_plot_with_cache_space - single_sector_overhead
                < u64::from(DiskPieceCache::element_size())
            {
                single_plot_with_cache_space =
                    single_sector_overhead + u64::from(DiskPieceCache::element_size());
            }

            return Err(SingleDiskFarmError::InsufficientAllocatedSpace {
                min_space: fixed_space_usage + single_plot_with_cache_space,
                allocated_space,
            });
        }
        let plot_file_size = target_sector_count * sector_size;
        // Align plot file size for disk sector size
        let plot_file_size = plot_file_size.next_multiple_of(u64::from(OwnedPages::ALIGN));

        // Remaining space will be used for caching purposes
        let piece_cache_capacity = if cache_percentage > 0 {
            let cache_space = allocated_space
                - fixed_space_usage
                - plot_file_size
                - (sector_metadata_size * target_sector_count);
            // Offsets in the cache are `u32`, so space past the last of them is not used
            (cache_space / u64::from(DiskPieceCache::element_size())).saturating_truncate::<u32>()
        } else {
            0
        };
        let target_sector_count = match u16::try_from(target_sector_count).map(SectorIndex::from) {
            Ok(target_sector_count) if target_sector_count < SectorIndex::MAX => {
                u16::from(target_sector_count)
            }
            _ => {
                // We use `u16` for both count and index, hence index must not reach actual `MAX`
                // (consensus doesn't care about this, just farmer implementation detail)
                let max_sectors = u16::from(SectorIndex::MAX) - 1;
                return Err(SingleDiskFarmError::FarmTooLarge {
                    allocated_space: target_sector_count * sector_size,
                    allocated_sectors: target_sector_count,
                    max_space: u64::from(max_sectors) * sector_size,
                    max_sectors,
                });
            }
        };

        Ok(Self {
            piece_cache_file_size: u64::from(piece_cache_capacity)
                * u64::from(DiskPieceCache::element_size()),
            piece_cache_capacity,
            plot_file_size,
            target_sector_count,
            metadata_file_size: sector_metadata_size * u64::from(target_sector_count),
        })
    }
}

type Handler<A> = Bag<HandlerFn<A>, A>;

#[derive(Default, Debug)]
struct Handlers {
    sector_update: Handler<(SectorIndex, SectorUpdate)>,
    farming_notification: Handler<FarmingNotification>,
    solution: Handler<SolutionResponse>,
}

struct SingleDiskFarmInit {
    identity: Identity,
    single_disk_farm_info: SingleDiskFarmInfo,
    single_disk_farm_info_lock: Option<SingleDiskFarmInfoLock>,
    seal_keys_file: File,
    plot_file: StdArc<DirectIoFile>,
    metadata_file: DirectIoFile,
    target_sector_count: u16,
    sectors_metadata: StdArc<AsyncRwLock<Box<[Option<SectorMetadataChecksummed>]>>>,
    piece_cache_capacity: u32,
    plot_cache: DiskPlotCache,
}

/// Single disk farm abstraction is a container for everything necessary to plot/farm with a single
/// disk.
///
/// Farm starts operating during creation and doesn't stop until dropped (or error happens).
#[derive(Debug)]
#[must_use = "Plot does not function properly unless run() method is called"]
pub struct SingleDiskFarm {
    farmer_protocol_info: FarmerProtocolInfo,
    single_disk_farm_info: SingleDiskFarmInfo,
    farm_commitments: StdArc<FarmCommitments>,
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
    /// Metadata of all sectors, `None` for sectors that are not plotted
    sectors_metadata: StdArc<AsyncRwLock<Box<[Option<SectorMetadataChecksummed>]>>>,
    pieces_in_sector: u16,
    total_sectors_count: u16,
    span: Span,
    tasks: FuturesUnordered<BackgroundTask>,
    handlers: Arc<Handlers>,
    piece_cache: SingleDiskPieceCache,
    plot_cache: DiskPlotCache,
    piece_reader: DiskPieceReader,
    /// Sender that will be used to signal to background threads that they should start
    start_sender: Option<broadcast::Sender<()>>,
    /// Sender that will be used to signal to background threads that they must stop
    stop_sender: Option<broadcast::Sender<()>>,
    _single_disk_farm_info_lock: Option<SingleDiskFarmInfoLock>,
}

impl Drop for SingleDiskFarm {
    #[inline]
    fn drop(&mut self) {
        self.piece_reader.close_all_readers();
        // Make background threads that are waiting to do something exit immediately
        self.start_sender.take();
        // Notify background tasks that they must stop
        self.stop_sender.take();
    }
}

#[async_trait(?Send)]
impl Farm for SingleDiskFarm {
    fn id(&self) -> &FarmId {
        self.id()
    }

    fn total_sectors_count(&self) -> u16 {
        self.total_sectors_count
    }

    fn plotted_sectors(&self) -> StdArc<dyn PlottedSectors + 'static> {
        StdArc::new(self.plotted_sectors())
    }

    fn piece_reader(&self) -> StdArc<dyn PieceReader + 'static> {
        StdArc::new(self.piece_reader())
    }

    fn on_sector_update(
        &self,
        callback: HandlerFn<(SectorIndex, SectorUpdate)>,
    ) -> Box<dyn farm::HandlerId> {
        Box::new(self.on_sector_update(callback))
    }

    fn on_farming_notification(
        &self,
        callback: HandlerFn<FarmingNotification>,
    ) -> Box<dyn farm::HandlerId> {
        Box::new(self.on_farming_notification(callback))
    }

    fn on_solution(&self, callback: HandlerFn<SolutionResponse>) -> Box<dyn farm::HandlerId> {
        Box::new(self.on_solution(callback))
    }

    fn run(self: Box<Self>) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
        Box::pin((*self).run())
    }
}

impl SingleDiskFarm {
    /// Name of the plot file
    pub const PLOT_FILE: &'static str = "plot.bin";
    /// Name of the metadata file
    pub const METADATA_FILE: &'static str = "metadata.bin";
    /// Name of the seal keys file, see [`SealKeys`]
    pub const SEAL_KEYS_FILE: &'static str = "seal_keys.bin";

    /// Create new single disk farm instance
    pub async fn new<NC, PosTable>(
        options: SingleDiskFarmOptions<'_, NC>,
        farm_index: usize,
    ) -> Result<Self, SingleDiskFarmError>
    where
        NC: NodeClient + Clone,
        PosTable: Table,
    {
        let span = Span::current();

        let SingleDiskFarmOptions {
            directory,
            farmer_app_info,
            allocated_space,
            max_pieces_in_sector,
            node_client,
            reward_address,
            plotter,
            erasure_coding,
            cache_percentage,
            farming_thread_pool_size,
            plotting_delay,
            global_mutex,
            max_plotting_sectors_per_farm,
            disable_farm_locking,
            registry,
            create,
        } = options;

        let single_disk_farm_init_fut = task::spawn_blocking({
            let directory = directory.clone();
            let farmer_app_info = farmer_app_info.clone();
            let span = span.clone();

            move || {
                let _span_guard = span.enter();
                Self::init(
                    &directory,
                    &farmer_app_info,
                    allocated_space,
                    max_pieces_in_sector,
                    cache_percentage,
                    disable_farm_locking,
                    create,
                )
            }
        });

        let single_disk_farm_init =
            AsyncJoinOnDrop::new(single_disk_farm_init_fut, false).await??;

        let SingleDiskFarmInit {
            identity,
            single_disk_farm_info,
            single_disk_farm_info_lock,
            seal_keys_file,
            plot_file,
            metadata_file,
            target_sector_count,
            sectors_metadata,
            piece_cache_capacity,
            plot_cache,
        } = single_disk_farm_init;

        let piece_cache = {
            // Convert farm ID into cache ID for single disk farm
            let FarmId::Ulid(id) = *single_disk_farm_info.id();
            let id = PieceCacheId::Ulid(id);

            SingleDiskPieceCache::new(
                id,
                if let Some(piece_cache_capacity) = NonZeroU32::new(piece_cache_capacity) {
                    Some(task::block_in_place(|| {
                        if let Some(registry) = registry {
                            DiskPieceCache::open(
                                &directory,
                                piece_cache_capacity,
                                Some(id),
                                Some(*registry.lock()),
                            )
                        } else {
                            DiskPieceCache::open(&directory, piece_cache_capacity, Some(id), None)
                        }
                    })?)
                } else {
                    None
                },
            )
        };

        let genesis_root = *single_disk_farm_info.genesis_root();

        let metrics = registry.map(|registry| {
            let plotted_sectors_count = sectors_metadata.read_blocking().iter().flatten().count();

            Arc::new(SingleDiskFarmMetrics::new(
                *registry.lock(),
                single_disk_farm_info.id(),
                target_sector_count,
                u16::try_from(plotted_sectors_count)
                    .expect("There is metadata of at most `target_sector_count` sectors; qed"),
            ))
        });

        let (error_sender, error_receiver) = oneshot::channel();
        let error_sender = Arc::new(Mutex::new(Some(error_sender)));

        let tasks = FuturesUnordered::<BackgroundTask>::new();

        tasks.push(Box::pin(async move {
            if let Ok(error) = error_receiver.await {
                return Err(error);
            }

            Ok(())
        }));

        let handlers = Arc::<Handlers>::default();
        let (start_sender, mut start_receiver) = broadcast::channel::<()>(1);
        let (stop_sender, mut stop_receiver) = broadcast::channel::<()>(1);
        // Proxy channel with atomically updatable last archived segment that allows to not buffer
        // messages from RPC subscription but also access the most recent value at any time
        let (new_segment_index_sender, new_segment_index_receiver) =
            watch::channel(farmer_app_info.protocol_info.history_size.segment_index());

        let farming_thread_pool = ThreadPoolBuilder::new()
            .thread_name(move |thread_index| format!("farming-{farm_index}.{thread_index}"))
            .num_threads(farming_thread_pool_size)
            .spawn_handler(tokio_rayon_spawn_handler())
            .build()
            .map_err(SingleDiskFarmError::FailedToCreateThreadPool)?;
        let farming_plot_fut = task::spawn_blocking({
            let shard_membership_commitments_seed =
                *single_disk_farm_info.shard_membership_commitments_seed();
            let wots_secret_seed = identity.identity_secret().wots_secret_seed();
            let span = span.clone();

            move || {
                farming_thread_pool
                    .install(move || {
                        let _span_guard = span.enter();

                        // Keys of seal key commitments are derived from shard membership
                        // commitments, so seal keys come after them
                        let shard_membership_commitments = ShardMembershipCommitments::new(
                            &shard_membership_commitments_seed,
                            &genesis_root,
                        );
                        // Seal key commitments are generated in parallel on the farming thread
                        // pool if they are not stored yet, which happens once per identity
                        let (seal_keys, seal_keys_worker) = SealKeys::new(
                            seal_keys_file,
                            &wots_secret_seed,
                            &shard_membership_commitments.seal_key_hashing_keys(),
                            RealSealKeySubtrees::ALL,
                        )?;
                        let farm_commitments = FarmCommitments::new(
                            shard_membership_commitments,
                            &seal_keys.seal_key_commitments_root(),
                        );

                        let farming_plot =
                            RayonFiles::open_with(directory.join(Self::PLOT_FILE), |path| {
                                let mut open_options = OpenOptions::new();
                                open_options
                                    .read(true)
                                    .write(true)
                                    .create(true)
                                    .truncate(false);
                                DirectIoFile::open(open_options, path)
                            })?;

                        Ok::<_, SingleDiskFarmError>((
                            farming_plot,
                            seal_keys,
                            seal_keys_worker,
                            farm_commitments,
                        ))
                    })
                    .map(
                        |(farming_plot, seal_keys, seal_keys_worker, farm_commitments)| {
                            (
                                farming_plot,
                                seal_keys,
                                seal_keys_worker,
                                farm_commitments,
                                farming_thread_pool,
                            )
                        },
                    )
            }
        });

        let (farming_plot, seal_keys, seal_keys_worker, farm_commitments, farming_thread_pool) =
            AsyncJoinOnDrop::new(farming_plot_fut, false).await??;
        let seal_key_commitments_root = seal_keys.seal_key_commitments_root();
        let shard_membership_commitments_root =
            farm_commitments.shard_membership_commitments_root();
        let farm_commitments = StdArc::new(farm_commitments);
        let replot_position_key =
            ReplotPositionKey::derive(&farm_commitments.farm_commitments_root());
        let pieces_in_sector = single_disk_farm_info.pieces_in_sector();

        let plotting_join_handle = task::spawn_blocking({
            let farm_commitments = StdArc::clone(&farm_commitments);
            let sectors_metadata = StdArc::clone(&sectors_metadata);
            let handlers = Arc::clone(&handlers);
            let plot_file = StdArc::clone(&plot_file);
            let plot_cache = plot_cache.clone();
            let error_sender = Arc::clone(&error_sender);
            let span = span.clone();
            let global_mutex = Arc::clone(&global_mutex);
            let metrics = metrics.clone();

            move || {
                let _span_guard = span.enter();

                let plotting_options = PlottingOptions {
                    replot_position_key,
                    new_segment_index_receiver,
                    sector_plotting_options: SectorPlottingOptions {
                        farm_commitments,
                        farmer_protocol_info: farmer_app_info.protocol_info,
                        pieces_in_sector,
                        sectors_metadata: &sectors_metadata,
                        plot_file,
                        metadata_file: Arc::new(metadata_file),
                        plot_cache,
                        handlers: &handlers,
                        global_mutex: &global_mutex,
                        plotter,
                        metrics,
                    },
                    max_plotting_sectors_per_farm,
                };

                let plotting_fut = async {
                    if start_receiver.recv().await.is_err() {
                        // Dropped before starting
                        return Ok(());
                    }

                    if let Some(plotting_delay) = plotting_delay
                        && plotting_delay.await.is_err()
                    {
                        // Dropped before resolving
                        return Ok(());
                    }

                    plotting(plotting_options).await
                };

                Handle::current().block_on(async {
                    select! {
                        plotting_result = plotting_fut.fuse() => {
                            if let Err(error) = plotting_result
                                && let Some(error_sender) = error_sender.lock().take()
                                && let Err(error) = error_sender.send(error.into())
                            {
                                error!(
                                    %error,
                                    "Plotting failed to send error to background task"
                                );
                            }
                        }
                        _ = stop_receiver.recv().fuse() => {
                            // Nothing, just exit
                        }
                    }
                });
            }
        });
        let plotting_join_handle = AsyncJoinOnDrop::new(plotting_join_handle, false);

        tasks.push(Box::pin(async move {
            // Panic will already be printed by now
            plotting_join_handle.await.map_err(|_error| {
                BackgroundTaskError::BackgroundTaskPanicked {
                    task: format!("plotting-{farm_index}"),
                }
            })
        }));

        let seal_keys_join_handle = task::spawn_blocking({
            let mut start_receiver = start_sender.subscribe();
            let mut stop_receiver = stop_sender.subscribe();
            let error_sender = Arc::clone(&error_sender);
            let span = span.clone();

            move || {
                let _span_guard = span.enter();

                let seal_keys_fut = async move {
                    if start_receiver.recv().await.is_err() {
                        // Dropped before starting
                        return Ok(());
                    }

                    seal_keys_worker.run().await
                };

                Handle::current().block_on(async {
                    select! {
                        seal_keys_result = seal_keys_fut.fuse() => {
                            if let Err(error) = seal_keys_result
                                && let Some(error_sender) = error_sender.lock().take()
                                && let Err(error) = error_sender.send(error.into())
                            {
                                error!(
                                    %error,
                                    "Seal keys worker failed to send error to background task",
                                );
                            }
                        }
                        _ = stop_receiver.recv().fuse() => {
                            // Nothing, just exit
                        }
                    }
                });
            }
        });
        let seal_keys_join_handle = AsyncJoinOnDrop::new(seal_keys_join_handle, false);

        tasks.push(Box::pin(async move {
            // Panic will already be printed by now
            seal_keys_join_handle.await.map_err(|_error| {
                BackgroundTaskError::BackgroundTaskPanicked {
                    task: format!("seal-keys-{farm_index}"),
                }
            })
        }));

        tasks.push(Box::pin({
            let node_client = node_client.clone();

            async move {
                read_new_segment_index_notifications(
                    &node_client,
                    new_segment_index_sender,
                    NEW_SEGMENT_PROCESSING_DELAY,
                )
                .await
            }
        }));

        let (slot_info_forwarder_sender, slot_info_forwarder_receiver) = mpsc::channel(0);

        tasks.push(Box::pin({
            let node_client = node_client.clone();
            let metrics = metrics.clone();

            async move {
                slot_notification_forwarder(&node_client, slot_info_forwarder_sender, metrics)
                    .await
                    .map_err(BackgroundTaskError::Farming)
            }
        }));

        let farming_join_handle = task::spawn_blocking({
            let farm_commitments = StdArc::clone(&farm_commitments);
            let erasure_coding = erasure_coding.clone();
            let handlers = Arc::clone(&handlers);
            let sectors_metadata = StdArc::clone(&sectors_metadata);
            let mut start_receiver = start_sender.subscribe();
            let mut stop_receiver = stop_sender.subscribe();
            let node_client = node_client.clone();
            let span = span.clone();
            let global_mutex = Arc::clone(&global_mutex);

            move || {
                let _span_guard = span.enter();

                let farming_fut = async move {
                    if start_receiver.recv().await.is_err() {
                        // Dropped before starting
                        return Ok(());
                    }

                    let plot_audit = PlotAudit::new(&farming_plot);

                    let farming_options = FarmingOptions {
                        farm_commitments,
                        reward_address,
                        node_client,
                        plot_audit,
                        pieces_in_sector,
                        sectors_metadata,
                        erasure_coding,
                        handlers,
                        slot_info_notifications: slot_info_forwarder_receiver,
                        thread_pool: farming_thread_pool,
                        global_mutex,
                        metrics,
                    };
                    farming::<PosTable, _, _>(farming_options).await
                };

                Handle::current().block_on(async {
                    select! {
                        farming_result = farming_fut.fuse() => {
                            if let Err(error) = farming_result
                                && let Some(error_sender) = error_sender.lock().take()
                                && let Err(error) = error_sender.send(error.into())
                            {
                                error!(
                                    %error,
                                    "Farming failed to send error to background task",
                                );
                            }
                        }
                        _ = stop_receiver.recv().fuse() => {
                            // Nothing, just exit
                        }
                    }
                });
            }
        });
        let farming_join_handle = AsyncJoinOnDrop::new(farming_join_handle, false);

        tasks.push(Box::pin(async move {
            // Panic will already be printed by now
            farming_join_handle.await.map_err(|_error| {
                BackgroundTaskError::BackgroundTaskPanicked {
                    task: format!("farming-{farm_index}"),
                }
            })
        }));

        let (piece_reader, reading_fut) = DiskPieceReader::new::<PosTable>(
            StdArc::clone(&farm_commitments),
            pieces_in_sector,
            plot_file,
            StdArc::clone(&sectors_metadata),
            erasure_coding,
            global_mutex,
        );

        let reading_join_handle = task::spawn_blocking({
            let mut stop_receiver = stop_sender.subscribe();
            let reading_fut = reading_fut.instrument(span.clone());

            move || {
                Handle::current().block_on(async {
                    select! {
                        () = reading_fut.fuse() => {
                            // Nothing, just exit
                        }
                        _ = stop_receiver.recv().fuse() => {
                            // Nothing, just exit
                        }
                    }
                });
            }
        });

        let reading_join_handle = AsyncJoinOnDrop::new(reading_join_handle, false);

        tasks.push(Box::pin(async move {
            // Panic will already be printed by now
            reading_join_handle.await.map_err(|_error| {
                BackgroundTaskError::BackgroundTaskPanicked {
                    task: format!("reading-{farm_index}"),
                }
            })
        }));

        tasks.push(Box::pin(async move {
            match block_sealing(node_client, shard_membership_commitments_root, seal_keys).await {
                Ok(block_sealing_fut) => {
                    block_sealing_fut.await;
                }
                Err(error) => {
                    return Err(BackgroundTaskError::BlockSealing(anyhow::anyhow!(
                        "Failed to subscribe to block sealing notifications: {error}"
                    )));
                }
            }

            Ok(())
        }));

        let farm = Self {
            farmer_protocol_info: farmer_app_info.protocol_info,
            single_disk_farm_info,
            farm_commitments,
            seal_key_commitments_root,
            sectors_metadata,
            pieces_in_sector,
            total_sectors_count: target_sector_count,
            span,
            tasks,
            handlers,
            piece_cache,
            plot_cache,
            piece_reader,
            start_sender: Some(start_sender),
            stop_sender: Some(stop_sender),
            _single_disk_farm_info_lock: single_disk_farm_info_lock,
        };
        Ok(farm)
    }

    /// Open the identity of the farm in `directory`, or create a new identity together with its
    /// seal keys
    pub fn open_or_create_identity(directory: &Path) -> Result<Identity, SingleDiskFarmError> {
        if let Some(identity) = Identity::open(directory)? {
            return Ok(identity);
        }

        // Seal keys are created before the identity, such that the identity never exists without
        // them
        let seal_keys_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(Self::SEAL_KEYS_FILE))?;
        seal_keys_file.preallocate(u64::cast_from(SealKeys::STORAGE_SIZE))?;
        SealKeys::create(&seal_keys_file)?;

        Ok(Identity::create(directory)?)
    }

    fn init(
        directory: &PathBuf,
        farmer_app_info: &FarmerAppInfo,
        allocated_space: u64,
        max_pieces_in_sector: u16,
        cache_percentage: u8,
        disable_farm_locking: bool,
        create: bool,
    ) -> Result<SingleDiskFarmInit, SingleDiskFarmError> {
        fs::create_dir_all(directory)?;

        let identity = if create {
            Self::open_or_create_identity(directory)?
        } else {
            Identity::open(directory)?.ok_or_else(|| {
                IdentityError::Io(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Farm does not exist and creation was explicitly disabled",
                ))
            })?
        };
        let (single_disk_farm_info, single_disk_farm_info_lock) = if let Some(
            mut single_disk_farm_info,
        ) =
            SingleDiskFarmInfo::load_from(directory)?
        {
            if &farmer_app_info.genesis_root != single_disk_farm_info.genesis_root() {
                return Err(SingleDiskFarmError::WrongChain {
                    id: *single_disk_farm_info.id(),
                    correct_chain: hex::encode(single_disk_farm_info.genesis_root()),
                    wrong_chain: hex::encode(farmer_app_info.genesis_root),
                });
            }

            if &identity.shard_membership_commitments_seed()
                != single_disk_farm_info.shard_membership_commitments_seed()
            {
                return Err(SingleDiskFarmError::IdentityMismatch {
                    id: *single_disk_farm_info.id(),
                });
            }

            let pieces_in_sector = single_disk_farm_info.pieces_in_sector();

            if max_pieces_in_sector < pieces_in_sector {
                return Err(SingleDiskFarmError::InvalidPiecesInSector {
                    id: *single_disk_farm_info.id(),
                    max_supported: max_pieces_in_sector,
                    initialized_with: pieces_in_sector,
                });
            }

            if max_pieces_in_sector > pieces_in_sector {
                info!(
                    pieces_in_sector,
                    max_pieces_in_sector,
                    "Farm initialized with smaller number of pieces in sector, farm needs \
                        to be re-created for increase"
                );
            }

            let mut single_disk_farm_info_lock = None;

            if allocated_space != single_disk_farm_info.allocated_space() {
                info!(
                    old_space = %ByteSize::b(single_disk_farm_info.allocated_space()).display().iec(),
                    new_space = %ByteSize::b(allocated_space).display().iec(),
                    "Farm size has changed"
                );

                let new_allocated_space = allocated_space;
                #[expect(
                    clippy::rest_pattern_accessible_field,
                    reason = "Do not need other fields"
                )]
                match &mut single_disk_farm_info {
                    SingleDiskFarmInfo::V0 {
                        allocated_space, ..
                    } => {
                        *allocated_space = new_allocated_space;
                    }
                }

                single_disk_farm_info_lock =
                    single_disk_farm_info.store_to(directory, !disable_farm_locking)?;
            } else if !disable_farm_locking {
                single_disk_farm_info_lock = Some(
                    SingleDiskFarmInfo::try_lock(directory)
                        .map_err(SingleDiskFarmError::LikelyAlreadyInUse)?,
                );
            }

            (single_disk_farm_info, single_disk_farm_info_lock)
        } else {
            let single_disk_farm_info = SingleDiskFarmInfo::new(
                FarmId::new(),
                farmer_app_info.genesis_root,
                identity.shard_membership_commitments_seed(),
                max_pieces_in_sector,
                allocated_space,
            );

            let single_disk_farm_info_lock =
                single_disk_farm_info.store_to(directory, !disable_farm_locking)?;

            (single_disk_farm_info, single_disk_farm_info_lock)
        };

        // Seal keys are written to, so they are opened once the farm is locked, unless locking is
        // disabled
        let seal_keys_file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(directory.join(Self::SEAL_KEYS_FILE))
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    SingleDiskFarmError::SealKeysFileMissing
                } else {
                    SingleDiskFarmError::Io(error)
                }
            })?;

        let pieces_in_sector = single_disk_farm_info.pieces_in_sector();
        let sector_size = u64::cast_from(sector_size(pieces_in_sector));
        let sector_metadata_size = SectorMetadataChecksummed::disk_size();
        let allocated_space_distribution = AllocatedSpaceDistribution::new(
            allocated_space,
            sector_size,
            cache_percentage,
            u64::cast_from(sector_metadata_size),
        )?;
        let target_sector_count = allocated_space_distribution.target_sector_count;

        let metadata_file_path = directory.join(Self::METADATA_FILE);
        let mut open_options = OpenOptions::new();
        open_options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        let metadata_file = DirectIoFile::open(open_options.clone(), &metadata_file_path)?;

        let metadata_size = metadata_file.len()?;
        let expected_metadata_size = allocated_space_distribution.metadata_file_size;
        // Align metadata file size for disk sector size
        let expected_metadata_size =
            expected_metadata_size.next_multiple_of(u64::from(OwnedPages::ALIGN));
        if metadata_size != expected_metadata_size {
            // Allocating the whole file (`set_len` below can create a sparse file, which will cause
            // writes to fail later)
            metadata_file
                .file()
                .allocate(expected_metadata_size)
                .map_err(SingleDiskFarmError::CantPreallocateMetadataFile)?;
            // Truncating file (if necessary)
            metadata_file.set_len(expected_metadata_size)?;
        }

        let sectors_metadata = read_sectors_metadata(&metadata_file, target_sector_count)?;
        let sectors_metadata = StdArc::new(AsyncRwLock::new(sectors_metadata.into_boxed_slice()));

        let plot_file = DirectIoFile::open(open_options, directory.join(Self::PLOT_FILE))?;

        if plot_file.len()? != allocated_space_distribution.plot_file_size {
            // Allocating the whole file (`set_len` below can create a sparse file, which will cause
            // writes to fail later)
            plot_file
                .file()
                .allocate(allocated_space_distribution.plot_file_size)
                .map_err(SingleDiskFarmError::CantPreallocatePlotFile)?;
            // Truncating file (if necessary)
            plot_file.set_len(allocated_space_distribution.plot_file_size)?;
        }

        let plot_file = StdArc::new(plot_file);

        let plot_cache = DiskPlotCache::new(
            &plot_file,
            &sectors_metadata,
            target_sector_count,
            sector_size,
        );

        Ok(SingleDiskFarmInit {
            identity,
            single_disk_farm_info,
            single_disk_farm_info_lock,
            seal_keys_file,
            plot_file,
            metadata_file,
            target_sector_count,
            sectors_metadata,
            piece_cache_capacity: allocated_space_distribution.piece_cache_capacity,
            plot_cache,
        })
    }

    /// Collect summary of single disk farm for presentational purposes
    pub fn collect_summary(directory: PathBuf) -> SingleDiskFarmSummary {
        let single_disk_farm_info = match SingleDiskFarmInfo::load_from(&directory) {
            Ok(Some(single_disk_farm_info)) => single_disk_farm_info,
            Ok(None) => {
                return SingleDiskFarmSummary::NotFound { directory };
            }
            Err(error) => {
                return SingleDiskFarmSummary::Error { directory, error };
            }
        };

        SingleDiskFarmSummary::Found {
            info: single_disk_farm_info,
            directory,
        }
    }

    /// Effective on-disk allocation of the files related to the farm (takes some buffer space
    /// into consideration).
    ///
    /// This is a helpful number in case some files were not allocated properly or were removed and
    /// do not correspond to allocated space in the farm info accurately.
    pub fn effective_disk_usage(
        directory: &Path,
        cache_percentage: u8,
    ) -> Result<u64, SingleDiskFarmError> {
        let mut effective_disk_usage;
        match SingleDiskFarmInfo::load_from(directory)? {
            Some(single_disk_farm_info) => {
                let allocated_space_distribution = AllocatedSpaceDistribution::new(
                    single_disk_farm_info.allocated_space(),
                    u64::cast_from(sector_size(single_disk_farm_info.pieces_in_sector())),
                    cache_percentage,
                    u64::cast_from(SectorMetadataChecksummed::disk_size()),
                )?;

                effective_disk_usage = single_disk_farm_info.allocated_space();
                effective_disk_usage -= u64::cast_from(Identity::file_size());
                effective_disk_usage -= u64::cast_from(SealKeys::STORAGE_SIZE);
                effective_disk_usage -= allocated_space_distribution.metadata_file_size;
                effective_disk_usage -= allocated_space_distribution.plot_file_size;
                effective_disk_usage -= allocated_space_distribution.piece_cache_file_size;
            }
            None => {
                // No farm info, try to collect actual file sizes is any
                effective_disk_usage = 0;
            }
        }

        if Identity::open(directory)?.is_some() {
            effective_disk_usage += u64::cast_from(Identity::file_size());
        }

        match OpenOptions::new()
            .read(true)
            .open(directory.join(Self::SEAL_KEYS_FILE))
        {
            Ok(seal_keys_file) => {
                effective_disk_usage += seal_keys_file.size()?;
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    // File is not stored on disk
                } else {
                    return Err(error.into());
                }
            }
        }

        match OpenOptions::new()
            .read(true)
            .open(directory.join(Self::METADATA_FILE))
        {
            Ok(metadata_file) => {
                effective_disk_usage += metadata_file.size()?;
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    // File is not stored on disk
                } else {
                    return Err(error.into());
                }
            }
        }

        match OpenOptions::new()
            .read(true)
            .open(directory.join(Self::PLOT_FILE))
        {
            Ok(plot_file) => {
                effective_disk_usage += plot_file.size()?;
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    // File is not stored on disk
                } else {
                    return Err(error.into());
                }
            }
        }

        match OpenOptions::new()
            .read(true)
            .open(directory.join(DiskPieceCache::FILE_NAME))
        {
            Ok(piece_cache) => {
                effective_disk_usage += piece_cache.size()?;
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    // File is not stored on disk
                } else {
                    return Err(error.into());
                }
            }
        }

        Ok(effective_disk_usage)
    }

    /// Read metadata of all sectors, `None` for sectors that are not plotted
    pub fn read_all_sectors_metadata(
        directory: &Path,
    ) -> io::Result<Vec<Option<SectorMetadataChecksummed>>> {
        let mut open_options = OpenOptions::new();
        open_options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        let metadata_file = DirectIoFile::open(open_options, directory.join(Self::METADATA_FILE))?;

        let metadata_size = metadata_file.len()?;
        let sector_count =
            u16::try_from(metadata_size / sector_metadata_entry_size()).map_err(|error| {
                io::Error::other(format!("Too many sectors in metadata file: {error}"))
            })?;

        Ok(read_sectors_metadata(&metadata_file, sector_count)?)
    }

    /// ID of this farm
    pub fn id(&self) -> &FarmId {
        self.single_disk_farm_info.id()
    }

    /// Info of this farm
    pub fn info(&self) -> &SingleDiskFarmInfo {
        &self.single_disk_farm_info
    }

    /// Shard membership info of the identity of this farm, which allows the node to follow the
    /// shard assignment of the farm
    pub fn shard_membership_info(&self) -> FarmerShardMembershipInfo {
        FarmerShardMembershipInfo {
            shard_membership_commitments_seed: *self
                .single_disk_farm_info
                .shard_membership_commitments_seed(),
            seal_key_commitments_root: self.seal_key_commitments_root,
        }
    }

    /// Number of sectors in this farm
    pub fn total_sectors_count(&self) -> u16 {
        self.total_sectors_count
    }

    /// Read information about sectors plotted so far
    pub fn plotted_sectors(&self) -> SingleDiskPlottedSectors {
        SingleDiskPlottedSectors {
            farm_commitments: StdArc::clone(&self.farm_commitments),
            pieces_in_sector: self.pieces_in_sector,
            farmer_protocol_info: self.farmer_protocol_info,
            sectors_metadata: StdArc::clone(&self.sectors_metadata),
        }
    }

    /// Get piece cache instance
    pub fn piece_cache(&self) -> SingleDiskPieceCache {
        self.piece_cache.clone()
    }

    /// Get plot cache instance
    pub fn plot_cache(&self) -> DiskPlotCache {
        self.plot_cache.clone()
    }

    /// Get piece reader to read plotted pieces later
    pub fn piece_reader(&self) -> DiskPieceReader {
        self.piece_reader.clone()
    }

    /// Subscribe to sector updates
    pub fn on_sector_update(&self, callback: HandlerFn<(SectorIndex, SectorUpdate)>) -> HandlerId {
        self.handlers.sector_update.add(callback)
    }

    /// Subscribe to farming notifications
    pub fn on_farming_notification(&self, callback: HandlerFn<FarmingNotification>) -> HandlerId {
        self.handlers.farming_notification.add(callback)
    }

    /// Subscribe to new solution notification
    pub fn on_solution(&self, callback: HandlerFn<SolutionResponse>) -> HandlerId {
        self.handlers.solution.add(callback)
    }

    /// Run and wait for background threads to exit or return an error
    pub async fn run(mut self) -> anyhow::Result<()> {
        if let Some(start_sender) = self.start_sender.take() {
            // Do not care if anyone is listening on the other side
            let _: Result<_, _> = start_sender.send(());
        }

        while let Some(result) = self.tasks.next().instrument(self.span.clone()).await {
            result?;
        }

        Ok(())
    }

    /// Wipe everything that belongs to this single disk farm
    pub fn wipe(directory: &Path) -> io::Result<()> {
        let single_disk_info_info_path = directory.join(SingleDiskFarmInfo::FILE_NAME);
        match SingleDiskFarmInfo::load_from(directory) {
            Ok(Some(single_disk_farm_info)) => {
                info!("Found single disk farm {}", single_disk_farm_info.id());
            }
            Ok(None) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "Single disk farm info not found at {}",
                        single_disk_info_info_path.display()
                    ),
                ));
            }
            Err(error) => {
                warn!("Found unknown single disk farm: {}", error);
            }
        }

        {
            let plot = directory.join(Self::PLOT_FILE);
            if plot.exists() {
                info!("Deleting plot file at {}", plot.display());
                fs::remove_file(plot)?;
            }
        }
        {
            let metadata = directory.join(Self::METADATA_FILE);
            if metadata.exists() {
                info!("Deleting metadata file at {}", metadata.display());
                fs::remove_file(metadata)?;
            }
        }
        {
            let identity = directory.join(Identity::FILE_NAME);
            if identity.exists() {
                info!("Deleting identity file at {}", identity.display());
                fs::remove_file(identity)?;
            }
        }
        // Seal keys are deleted after the identity, such that the identity never exists without
        // them
        {
            let seal_keys = directory.join(Self::SEAL_KEYS_FILE);
            if seal_keys.exists() {
                info!("Deleting seal keys file at {}", seal_keys.display());
                fs::remove_file(seal_keys)?;
            }
        }

        DiskPieceCache::wipe(directory)?;

        info!(
            "Deleting info file at {}",
            single_disk_info_info_path.display()
        );
        fs::remove_file(single_disk_info_info_path)
    }

    /// Check the farm for corruption and repair errors (caused by disk errors or something else),
    /// returns an error when irrecoverable errors occur.
    pub fn scrub(
        directory: &Path,
        disable_farm_locking: bool,
        target: ScrubTarget,
        dry_run: bool,
    ) -> Result<(), SingleDiskFarmScrubError> {
        let span = Span::current();

        if dry_run {
            info!("Dry run is used, no changes will be written to disk");
        }

        if target.metadata() || target.plot() {
            let info = {
                let file = directory.join(SingleDiskFarmInfo::FILE_NAME);
                info!(path = %file.display(), "Checking info file");

                match SingleDiskFarmInfo::load_from(directory) {
                    Ok(Some(info)) => info,
                    Ok(None) => {
                        return Err(SingleDiskFarmScrubError::FarmInfoFileDoesNotExist { file });
                    }
                    Err(error) => {
                        return Err(SingleDiskFarmScrubError::FarmInfoCantBeOpened { file, error });
                    }
                }
            };

            let _single_disk_farm_info_lock = if disable_farm_locking {
                None
            } else {
                Some(
                    SingleDiskFarmInfo::try_lock(directory)
                        .map_err(SingleDiskFarmScrubError::LikelyAlreadyInUse)?,
                )
            };

            let identity = {
                let file = directory.join(Identity::FILE_NAME);
                info!(path = %file.display(), "Checking identity file");

                match Identity::open(directory) {
                    Ok(Some(identity)) => identity,
                    Ok(None) => {
                        return Err(SingleDiskFarmScrubError::IdentityFileDoesNotExist { file });
                    }
                    Err(error) => {
                        return Err(SingleDiskFarmScrubError::IdentityCantBeOpened { file, error });
                    }
                }
            };

            if &identity.shard_membership_commitments_seed()
                != info.shard_membership_commitments_seed()
            {
                return Err(SingleDiskFarmScrubError::IdentityMismatch);
            }

            let sector_metadata_size = SectorMetadataChecksummed::disk_size();

            let metadata_file_path = directory.join(Self::METADATA_FILE);
            let (metadata_file, sector_count) = {
                info!(path = %metadata_file_path.display(), "Checking metadata file");

                let metadata_file = match OpenOptions::new()
                    .read(true)
                    .write(!dry_run)
                    .open(&metadata_file_path)
                {
                    Ok(metadata_file) => metadata_file,
                    Err(error) => {
                        return Err(if error.kind() == io::ErrorKind::NotFound {
                            SingleDiskFarmScrubError::MetadataFileDoesNotExist {
                                file: metadata_file_path,
                            }
                        } else {
                            SingleDiskFarmScrubError::MetadataCantBeOpened {
                                file: metadata_file_path,
                                error,
                            }
                        });
                    }
                };

                // Error doesn't matter here
                let _: Result<(), _> = metadata_file.advise_sequential_access();

                let metadata_size = match metadata_file.size() {
                    Ok(metadata_size) => metadata_size,
                    Err(error) => {
                        return Err(SingleDiskFarmScrubError::FailedToDetermineFileSize {
                            file: metadata_file_path,
                            error,
                        });
                    }
                };

                // A farm has fewer than `u16::MAX` sectors, extra entries of a larger file are
                // ignored
                let sector_count =
                    u16::try_from(metadata_size / sector_metadata_entry_size()).unwrap_or(u16::MAX);

                (metadata_file, sector_count)
            };

            let pieces_in_sector = info.pieces_in_sector();
            let sector_size = u64::cast_from(sector_size(pieces_in_sector));

            let plot_file_path = directory.join(Self::PLOT_FILE);
            let (plot_file, plot_sector_count) = {
                let plot_file_path = directory.join(Self::PLOT_FILE);
                info!(path = %plot_file_path.display(), "Checking plot file");

                let plot_file = match OpenOptions::new()
                    .read(true)
                    .write(!dry_run)
                    .open(&plot_file_path)
                {
                    Ok(plot_file) => plot_file,
                    Err(error) => {
                        return Err(if error.kind() == io::ErrorKind::NotFound {
                            SingleDiskFarmScrubError::MetadataFileDoesNotExist {
                                file: plot_file_path,
                            }
                        } else {
                            SingleDiskFarmScrubError::MetadataCantBeOpened {
                                file: plot_file_path,
                                error,
                            }
                        });
                    }
                };

                // Error doesn't matter here
                let _: Result<(), _> = plot_file.advise_sequential_access();

                let plot_size = match plot_file.size() {
                    Ok(metadata_size) => metadata_size,
                    Err(error) => {
                        return Err(SingleDiskFarmScrubError::FailedToDetermineFileSize {
                            file: plot_file_path,
                            error,
                        });
                    }
                };

                (plot_file, plot_size / sector_size)
            };

            let sector_bytes_range = 0..(usize::cast_from(sector_size) - Blake3Hash::SIZE);

            info!("Checking sectors and corresponding metadata");
            (0..sector_count)
                .into_par_iter()
                .map(SectorIndex::from)
                .map_init(
                    || vec![0u8; Record::SIZE],
                    |scratch_buffer, sector_index| {
                        let _span_guard = span.enter();

                        let offset = sector_metadata_offset(sector_index);
                        if let Err(error) = metadata_file
                            .read_exact_at(&mut scratch_buffer[..sector_metadata_size], offset)
                        {
                            warn!(
                                path = %metadata_file_path.display(),
                                %error,
                                %offset,
                                size = %sector_metadata_size,
                                %sector_index,
                                "Failed to read sector metadata, erasing it"
                            );

                            if !dry_run {
                                erase_sector_metadata(
                                    &metadata_file,
                                    &metadata_file_path,
                                    sector_index,
                                )?;
                            }
                            return Ok(());
                        }

                        let sector_metadata = match SectorMetadataChecksummed::decode_from_disk(
                            scratch_buffer
                                .first_chunk()
                                .expect("Scratch buffer is larger than sector metadata; qed"),
                        ) {
                            Ok(sector_metadata) => sector_metadata,
                            Err(error) => {
                                // Metadata of a sector that is not plotted was either never
                                // written or is corrupted, either way it fails to decode
                                trace!(%error, %sector_index, "Sector is not plotted");
                                return Ok(());
                            }
                        };

                        if sector_metadata.sector_index != sector_index {
                            warn!(
                                path = %metadata_file_path.display(),
                                %sector_index,
                                found_sector_index = %sector_metadata.sector_index,
                                "Sector index mismatch, erasing sector metadata"
                            );

                            if !dry_run {
                                erase_sector_metadata(
                                    &metadata_file,
                                    &metadata_file_path,
                                    sector_index,
                                )?;
                            }
                            return Ok(());
                        }

                        if u64::from(sector_index) >= plot_sector_count {
                            warn!(
                                path = %plot_file_path.display(),
                                %sector_index,
                                %plot_sector_count,
                                "Plot file is too small to contain the sector, erasing sector \
                                metadata"
                            );

                            if !dry_run {
                                erase_sector_metadata(
                                    &metadata_file,
                                    &metadata_file_path,
                                    sector_index,
                                )?;
                            }
                            return Ok(());
                        }

                        if target.plot() {
                            let mut hasher = blake3::Hasher::new();
                            // Read sector bytes and compute checksum
                            for offset_in_sector in
                                sector_bytes_range.clone().step_by(scratch_buffer.len())
                            {
                                let offset = u64::from(sector_index) * sector_size
                                    + u64::cast_from(offset_in_sector);
                                let bytes_to_read = (offset_in_sector + scratch_buffer.len())
                                    .min(sector_bytes_range.end)
                                    - offset_in_sector;

                                let bytes = &mut scratch_buffer[..bytes_to_read];

                                if let Err(error) = plot_file.read_exact_at(bytes, offset) {
                                    warn!(
                                        path = %plot_file_path.display(),
                                        %error,
                                        %sector_index,
                                        %offset,
                                        size = %u64::cast_from(bytes.len()),
                                        "Failed to read sector bytes"
                                    );

                                    continue;
                                }

                                hasher.update(bytes);
                            }

                            let actual_checksum = *hasher.finalize().as_bytes();
                            let mut expected_checksum = [0; Blake3Hash::SIZE];
                            {
                                let offset = u64::from(sector_index) * sector_size
                                    + u64::cast_from(sector_bytes_range.end);
                                if let Err(error) =
                                    plot_file.read_exact_at(&mut expected_checksum, offset)
                                {
                                    warn!(
                                        path = %plot_file_path.display(),
                                        %error,
                                        %sector_index,
                                        %offset,
                                        size = %u64::cast_from(expected_checksum.len()),
                                        "Failed to read sector checksum bytes"
                                    );
                                }
                            }

                            // Verify checksum
                            if actual_checksum != expected_checksum {
                                warn!(
                                    path = %plot_file_path.display(),
                                    %sector_index,
                                    actual_checksum = %hex::encode(actual_checksum),
                                    expected_checksum = %hex::encode(expected_checksum),
                                    "Plotted sector checksum mismatch, erasing sector and its \
                                    metadata"
                                );

                                if !dry_run {
                                    erase_sector_metadata(
                                        &metadata_file,
                                        &metadata_file_path,
                                        sector_index,
                                    )?;
                                }

                                scratch_buffer.fill(0);

                                hasher.reset();
                                // Fill sector with zeroes and compute checksum
                                for offset_in_sector in
                                    sector_bytes_range.clone().step_by(scratch_buffer.len())
                                {
                                    let offset = u64::from(sector_index) * sector_size
                                        + u64::cast_from(offset_in_sector);
                                    let bytes_to_write = (offset_in_sector + scratch_buffer.len())
                                        .min(sector_bytes_range.end)
                                        - offset_in_sector;
                                    let bytes = &mut scratch_buffer[..bytes_to_write];

                                    if !dry_run
                                        && let Err(error) = plot_file.write_all_at(bytes, offset)
                                    {
                                        return Err(SingleDiskFarmScrubError::FailedToWriteBytes {
                                            file: plot_file_path.clone(),
                                            size: u64::cast_from(scratch_buffer.len()),
                                            offset,
                                            error,
                                        });
                                    }

                                    hasher.update(bytes);
                                }
                                // Write checksum
                                {
                                    let checksum = *hasher.finalize().as_bytes();
                                    let offset = u64::from(sector_index) * sector_size
                                        + u64::cast_from(sector_bytes_range.end);
                                    if !dry_run
                                        && let Err(error) =
                                            plot_file.write_all_at(&checksum, offset)
                                    {
                                        return Err(SingleDiskFarmScrubError::FailedToWriteBytes {
                                            file: plot_file_path.clone(),
                                            size: u64::cast_from(checksum.len()),
                                            offset,
                                            error,
                                        });
                                    }
                                }

                                return Ok(());
                            }
                        }

                        trace!(%sector_index, "Sector is in good shape");

                        Ok(())
                    },
                )
                .try_for_each({
                    let span = &span;
                    let checked_sectors = AtomicUsize::new(0);

                    move |result| {
                        let _span_guard = span.enter();

                        let checked_sectors = checked_sectors.fetch_add(1, Ordering::Relaxed);
                        if checked_sectors > 1 && checked_sectors.is_multiple_of(10) {
                            info!("Checked {}/{} sectors", checked_sectors, sector_count);
                        }

                        result
                    }
                })?;
        }

        if target.cache() {
            Self::scrub_cache(directory, dry_run)?;
        }

        info!("Farm check completed");

        Ok(())
    }

    fn scrub_cache(directory: &Path, dry_run: bool) -> Result<(), SingleDiskFarmScrubError> {
        let span = Span::current();

        let file = directory.join(DiskPieceCache::FILE_NAME);
        info!(path = %file.display(), "Checking cache file");

        let cache_file = match OpenOptions::new().read(true).write(!dry_run).open(&file) {
            Ok(plot_file) => plot_file,
            Err(error) => {
                return if error.kind() == io::ErrorKind::NotFound {
                    warn!(
                        file = %file.display(),
                        "Cache file does not exist, this is expected in farming cluster"
                    );
                    Ok(())
                } else {
                    Err(SingleDiskFarmScrubError::CacheCantBeOpened { file, error })
                };
            }
        };

        // Error doesn't matter here
        let _: Result<(), _> = cache_file.advise_sequential_access();

        let cache_size = match cache_file.size() {
            Ok(cache_size) => cache_size,
            Err(error) => {
                return Err(SingleDiskFarmScrubError::FailedToDetermineFileSize { file, error });
            }
        };

        let element_size = DiskPieceCache::element_size();
        let number_of_cached_elements = cache_size / u64::from(element_size);
        let dummy_element = vec![0; usize::cast_from(element_size)];
        (0..number_of_cached_elements)
            .into_par_iter()
            .map_with(
                vec![0; usize::cast_from(element_size)],
                |element, cache_offset| {
                    let _span_guard = span.enter();

                    let offset = cache_offset * u64::from(element_size);
                    if let Err(error) = cache_file.read_exact_at(element, offset) {
                        warn!(
                            path = %file.display(),
                            %cache_offset,
                            size = %u64::cast_from(element.len()),
                            %offset,
                            %error,
                            "Failed to read cached piece, replacing with dummy element"
                        );

                        if !dry_run
                            && let Err(error) = cache_file.write_all_at(&dummy_element, offset)
                        {
                            return Err(SingleDiskFarmScrubError::FailedToWriteBytes {
                                file: file.clone(),
                                size: u64::from(element_size),
                                offset,
                                error,
                            });
                        }

                        return Ok(());
                    }

                    let (index_and_piece_bytes, remaining_bytes) =
                        element.split_at(PieceIndex::SIZE + Piece::SIZE);
                    // The rest of the element after the checksum is zero padding
                    let (expected_checksum, _padding) = remaining_bytes.split_at(Blake3Hash::SIZE);
                    let actual_checksum = *blake3::hash(index_and_piece_bytes).as_bytes();
                    if actual_checksum != expected_checksum && element != &dummy_element {
                        warn!(
                            %cache_offset,
                            actual_checksum = %hex::encode(actual_checksum),
                            expected_checksum = %hex::encode(expected_checksum),
                            "Cached piece checksum mismatch, replacing with dummy element"
                        );

                        if !dry_run
                            && let Err(error) = cache_file.write_all_at(&dummy_element, offset)
                        {
                            return Err(SingleDiskFarmScrubError::FailedToWriteBytes {
                                file: file.clone(),
                                size: u64::from(element_size),
                                offset,
                                error,
                            });
                        }

                        return Ok(());
                    }

                    Ok(())
                },
            )
            .try_for_each({
                let span = &span;
                let checked_elements = AtomicUsize::new(0);

                move |result| {
                    let _span_guard = span.enter();

                    let checked_elements = checked_elements.fetch_add(1, Ordering::Relaxed);
                    if checked_elements > 1 && checked_elements.is_multiple_of(1000) {
                        info!(
                            "Checked {}/{} cache elements",
                            checked_elements, number_of_cached_elements
                        );
                    }

                    result
                }
            })?;

        Ok(())
    }
}

/// Erase metadata of a sector with zeroes, which fail to decode, so the sector is not plotted
fn erase_sector_metadata(
    metadata_file: &File,
    metadata_file_path: &Path,
    sector_index: SectorIndex,
) -> Result<(), SingleDiskFarmScrubError> {
    let zeroes = OwnedPages::zeroed(SectorMetadataChecksummed::DISK_PAGES * OwnedPages::ALIGN);
    let sector_offset = sector_metadata_offset(sector_index);
    metadata_file
        .write_all_at(zeroes.as_slice(), sector_offset)
        .map_err(|error| SingleDiskFarmScrubError::FailedToWriteBytes {
            file: metadata_file_path.to_path_buf(),
            size: u64::from(zeroes.len()),
            offset: sector_offset,
            error,
        })
}
