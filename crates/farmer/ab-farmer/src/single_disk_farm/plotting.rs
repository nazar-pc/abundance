use crate::farm::{SectorExpirationDetails, SectorPlottingDetails, SectorUpdate};
use crate::node_client::NodeClient;
use crate::plotter::{Plotter, SectorPlottingProgress};
use crate::single_disk_farm::metrics::{SectorState, SingleDiskFarmMetrics};
use crate::single_disk_farm::{
    BackgroundTaskError, Handlers, PlotMetadataHeader, RESERVED_PLOT_METADATA,
};
use ab_core_primitives::ed25519::Ed25519PublicKey;
use ab_core_primitives::pieces::PieceOffset;
use ab_core_primitives::replot_schedule::{
    ReplotPeriodEntropy, ReplotPeriodIndex, ReplotPositionKey, ReplotSchedule,
};
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::{HistorySize, SegmentIndex};
use ab_direct_io_file::{DirectIoFile, IoBufError, OwnedPages};
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::plotting::PlottedSector;
use ab_farmer_components::sector::SectorMetadataChecksummed;
use async_lock::{Mutex as AsyncMutex, RwLock as AsyncRwLock, Semaphore, SemaphoreGuard};
use futures::channel::{mpsc, oneshot};
use futures::stream::FuturesOrdered;
use futures::{FutureExt, SinkExt, StreamExt, select};
use rand::prelude::*;
use std::collections::HashSet;
use std::future::Future;
use std::io;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::pin::pin;
use std::sync::Arc as StdArc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::watch;
use tokio::task;
use tracing::{Instrument, debug, info, info_span, trace, warn};
use triomphe::Arc;

const PLOTTING_RETRY_DELAY: Duration = Duration::from_secs(1);

pub(super) struct SectorToPlot {
    sector_index: SectorIndex,
    /// Current history size as seen by the scheduler when the sector was queued
    current_history_size: HistorySize,
    /// Progress so far in % (not including this sector)
    progress: f32,
    /// Whether this is the last sector queued so far
    last_queued: bool,
    acknowledgement_sender: oneshot::Sender<()>,
}

/// Errors that happen during plotting
#[derive(Debug, Error)]
pub enum PlottingError {
    /// Failed to retrieve farmer info
    #[error("Failed to retrieve farmer info: {error}")]
    FailedToGetFarmerInfo {
        /// Lower-level error
        error: anyhow::Error,
    },
    /// Failed to get super segment root
    #[error("Failed to get super segment root: {error}")]
    FailedToGetSuperSegmentRoot {
        /// Lower-level error
        error: anyhow::Error,
    },
    /// Failed to subscribe to archived segments
    #[error("Failed to subscribe to archived segments: {error}")]
    FailedToSubscribeArchivedSegments {
        /// Lower-level error
        error: anyhow::Error,
    },
    /// Low-level plotting error
    #[error("Low-level plotting error: {0}")]
    LowLevel(String),
    /// I/O error occurred
    #[error("Plotting I/O error: {0}")]
    Io(#[from] io::Error),
    /// Background downloading panicked
    #[error("Background downloading panicked")]
    BackgroundDownloadingPanicked,
}

impl<B> From<IoBufError<B>> for PlottingError {
    #[inline]
    fn from(error: IoBufError<B>) -> Self {
        Self::Io(error.into())
    }
}

pub(super) struct SectorPlottingOptions<'a, NC> {
    pub(super) public_key: Ed25519PublicKey,
    pub(super) farm_commitments: StdArc<FarmCommitments>,
    pub(super) replot_schedule: ReplotSchedule,
    pub(super) replot_position_key: ReplotPositionKey,
    pub(super) node_client: &'a NC,
    pub(super) pieces_in_sector: u16,
    pub(super) sector_size: usize,
    pub(super) plot_file: StdArc<DirectIoFile>,
    pub(super) metadata_file: Arc<DirectIoFile>,
    pub(super) handlers: &'a Handlers,
    pub(super) global_mutex: &'a AsyncMutex<()>,
    pub(super) plotter: StdArc<dyn Plotter>,
    pub(super) metrics: Option<Arc<SingleDiskFarmMetrics>>,
}

pub(super) struct PlottingOptions<'a, NC> {
    pub(super) metadata_header: PlotMetadataHeader,
    pub(super) sectors_metadata: &'a AsyncRwLock<Vec<SectorMetadataChecksummed>>,
    pub(super) sectors_being_modified: &'a AsyncRwLock<HashSet<SectorIndex>>,
    pub(super) sectors_to_plot_receiver: mpsc::Receiver<SectorToPlot>,
    pub(super) sector_plotting_options: SectorPlottingOptions<'a, NC>,
    pub(super) max_plotting_sectors_per_farm: NonZeroUsize,
}

/// Starts plotting process.
///
/// NOTE: Returned future is async, but does blocking operations and should be running in dedicated
/// thread.
pub(super) async fn plotting<NC>(
    plotting_options: PlottingOptions<'_, NC>,
) -> Result<(), PlottingError>
where
    NC: NodeClient,
{
    let PlottingOptions {
        mut metadata_header,
        sectors_metadata,
        sectors_being_modified,
        mut sectors_to_plot_receiver,
        sector_plotting_options,
        max_plotting_sectors_per_farm,
    } = plotting_options;

    let sector_plotting_options = &sector_plotting_options;
    let plotting_semaphore = Semaphore::new(max_plotting_sectors_per_farm.get());
    let mut sectors_being_plotted = FuturesOrdered::new();
    // Channel size is intentionally unbounded for easier analysis, but it is bounded by plotting
    // semaphore in practice due to permit stored in `SectorPlottingResult`
    let (sector_plotting_result_sender, mut sector_plotting_result_receiver) = mpsc::unbounded();
    let process_plotting_result_fut = async move {
        while let Some(sector_plotting_result) = sector_plotting_result_receiver.next().await {
            process_plotting_result(
                sector_plotting_result,
                sectors_metadata,
                sectors_being_modified,
                &mut metadata_header,
                Arc::clone(&sector_plotting_options.metadata_file),
            )
            .await?;
        }

        unreachable!(
            "Stream will not end before the rest of the plotting process is shutting down"
        );
    };
    let process_plotting_result_fut = process_plotting_result_fut.fuse();
    let mut process_plotting_result_fut = pin!(process_plotting_result_fut);

    // Wait for new sectors to plot from `sectors_to_plot_receiver` and wait for sectors that
    // already started plotting to finish plotting and then update metadata header
    loop {
        select! {
            maybe_sector_to_plot = sectors_to_plot_receiver.next() => {
                let Some(sector_to_plot) = maybe_sector_to_plot else {
                    break;
                };

                let sector_index = sector_to_plot.sector_index;
                let sector_plotting_init_fut = plot_single_sector(
                    sector_to_plot,
                    sector_plotting_options,
                    sectors_metadata,
                    sectors_being_modified,
                    &plotting_semaphore,
                )
                    .instrument(info_span!("", %sector_index))
                    .fuse();
                let mut sector_plotting_init_fut = pin!(sector_plotting_init_fut);

                // Wait for plotting of new sector to start (backpressure), while also waiting
                // for sectors that already started plotting to finish plotting and then update
                // metadata header
                loop {
                    select! {
                        sector_plotting_init_result = sector_plotting_init_fut => {
                            let sector_plotting_fut = match sector_plotting_init_result {
                                PlotSingleSectorResult::Scheduled(future) => future,
                                PlotSingleSectorResult::Skipped => {
                                    break;
                                }
                                PlotSingleSectorResult::FatalError(error) => {
                                    return Err(error);
                                }
                            };
                            sectors_being_plotted.push_back(
                                sector_plotting_fut.instrument(info_span!("", %sector_index))
                            );
                            break;
                        }
                        maybe_sector_plotting_result = sectors_being_plotted.select_next_some() => {
                            sector_plotting_result_sender
                                .unbounded_send(maybe_sector_plotting_result?)
                                .expect("Sending means receiver is not dropped yet; qed");
                        }
                        result = process_plotting_result_fut => {
                            return result;
                        }
                    }
                }
            }
            maybe_sector_plotting_result = sectors_being_plotted.select_next_some() => {
                sector_plotting_result_sender
                    .unbounded_send(maybe_sector_plotting_result?)
                    .expect("Sending means receiver is not dropped yet; qed");
            }
            result = process_plotting_result_fut => {
                return result;
            }
        }
    }

    Ok(())
}

async fn process_plotting_result(
    sector_plotting_result: SectorPlottingResult<'_>,
    sectors_metadata: &AsyncRwLock<Vec<SectorMetadataChecksummed>>,
    sectors_being_modified: &AsyncRwLock<HashSet<SectorIndex>>,
    metadata_header: &mut PlotMetadataHeader,
    metadata_file: Arc<DirectIoFile>,
) -> Result<(), PlottingError> {
    let SectorPlottingResult {
        sector_metadata,
        replotting,
        last_queued,
        plotting_permit,
    } = sector_plotting_result;

    let sector_index = sector_metadata.sector_index;

    {
        let mut sectors_metadata = sectors_metadata.write().await;
        // If exists then we're replotting, otherwise we create sector for the first time
        if let Some(existing_sector_metadata) = sectors_metadata.get_mut(usize::from(sector_index))
        {
            *existing_sector_metadata = sector_metadata;
        } else {
            sectors_metadata.push(sector_metadata);
        }
    }

    // Inform others that this sector is no longer being modified
    sectors_being_modified.write().await.remove(&sector_index);

    if u16::from(sector_index) + 1 > metadata_header.plotted_sector_count {
        metadata_header.plotted_sector_count = u16::from(sector_index) + 1;

        let encoded_metadata_header = metadata_header.encode_page();
        let write_fut =
            task::spawn_blocking(move || metadata_file.write_at(encoded_metadata_header, 0));
        write_fut.await.map_err(|error| {
            PlottingError::LowLevel(format!("Failed to spawn blocking tokio task: {error}"))
        })??;
    }

    if last_queued {
        if replotting {
            info!("Replotting complete");
        } else {
            info!("Initial plotting complete");
        }
    }

    drop(plotting_permit);

    Ok(())
}

enum PlotSingleSectorResult<F> {
    Scheduled(F),
    Skipped,
    FatalError(PlottingError),
}

struct SectorPlottingResult<'a> {
    sector_metadata: SectorMetadataChecksummed,
    replotting: bool,
    last_queued: bool,
    plotting_permit: SemaphoreGuard<'a>,
}

/// Entropy of the period with `period_index`, `None` if it is not known yet
async fn period_entropy<NC>(
    node_client: &NC,
    replot_schedule: &ReplotSchedule,
    period_index: ReplotPeriodIndex,
) -> Result<Option<ReplotPeriodEntropy>, PlottingError>
where
    NC: NodeClient,
{
    let maybe_super_segment_header = node_client
        .super_segment_header_for_segment_index(replot_schedule.entropy_segment_index(period_index))
        .await
        .map_err(|error| PlottingError::FailedToGetSuperSegmentRoot { error })?;

    Ok(maybe_super_segment_header
        .map(|super_segment_header| ReplotPeriodEntropy::from(super_segment_header.root)))
}

/// Entropies of the period of `current_history_size` and of the period before it, the ones
/// [`ReplotPositionKey::latest_replot_point()`] needs, each `None` if it is not known yet or not
/// needed
async fn latest_point_entropies<NC>(
    node_client: &NC,
    replot_schedule: &ReplotSchedule,
    current_history_size: HistorySize,
) -> Result<(Option<ReplotPeriodEntropy>, Option<ReplotPeriodEntropy>), PlottingError>
where
    NC: NodeClient,
{
    // No entropy is needed at history size 1
    if current_history_size == HistorySize::ONE {
        return Ok((None, None));
    }

    let current_period_index = ReplotPeriodIndex::from_history_size(current_history_size);
    let current_period_entropy =
        period_entropy(node_client, replot_schedule, current_period_index).await?;
    let previous_period_entropy =
        if let Some(previous_period_index) = current_period_index.checked_previous() {
            period_entropy(node_client, replot_schedule, previous_period_index).await?
        } else {
            None
        };

    Ok((current_period_entropy, previous_period_entropy))
}

async fn plot_single_sector<'a, NC>(
    sector_to_plot: SectorToPlot,
    sector_plotting_options: &'a SectorPlottingOptions<'a, NC>,
    sectors_metadata: &'a AsyncRwLock<Vec<SectorMetadataChecksummed>>,
    sectors_being_modified: &'a AsyncRwLock<HashSet<SectorIndex>>,
    plotting_semaphore: &'a Semaphore,
) -> PlotSingleSectorResult<
    impl Future<Output = Result<SectorPlottingResult<'a>, PlottingError>> + 'a,
>
where
    NC: NodeClient,
{
    let SectorPlottingOptions {
        public_key,
        farm_commitments,
        replot_schedule,
        replot_position_key,
        node_client,
        pieces_in_sector,
        sector_size,
        plot_file,
        metadata_file,
        handlers,
        global_mutex,
        plotter,
        metrics,
    } = sector_plotting_options;

    let SectorToPlot {
        sector_index,
        current_history_size: scheduler_history_size,
        progress,
        last_queued,
        acknowledgement_sender: _acknowledgement_sender,
    } = sector_to_plot;
    trace!("Preparing to plot sector");

    // Inform others that this sector is being modified
    {
        let mut sectors_being_modified = sectors_being_modified.write().await;
        if !sectors_being_modified.insert(sector_index) {
            debug!("Skipped sector plotting, it is already in progress");
            return PlotSingleSectorResult::Skipped;
        }
    }

    let plotting_permit = plotting_semaphore.acquire().await;

    let maybe_old_sector_metadata = sectors_metadata
        .read()
        .await
        .get(usize::from(sector_index))
        .cloned();
    let replotting = maybe_old_sector_metadata.is_some();

    // Initial plotting queues every new sector only once, so a new sector waits until the node
    // knows the period entropies instead of being skipped, while a sector being replotted is
    // checked again by the scheduler with every super segment and is skipped
    let (mut protocol_info, target) = loop {
        let protocol_info = match node_client.farmer_app_info().await {
            Ok(farmer_app_info) => farmer_app_info.protocol_info,
            Err(error) => {
                return PlotSingleSectorResult::FatalError(PlottingError::FailedToGetFarmerInfo {
                    error,
                });
            }
        };
        // The scheduler and the node may each be behind the other, so use the newer history size
        let current_history_size = scheduler_history_size.max(protocol_info.history_size);

        let latest_point_entropies_fut =
            latest_point_entropies(*node_client, replot_schedule, current_history_size);
        let (current_period_entropy, previous_period_entropy) =
            match latest_point_entropies_fut.await {
                Ok(latest_point_entropies) => latest_point_entropies,
                Err(error) => {
                    return PlotSingleSectorResult::FatalError(error);
                }
            };

        // The latest replot point of the index, the same whether the index is new, due for
        // replotting or missed its grace
        let Some(target) = replot_position_key.latest_replot_point(
            sector_index,
            current_history_size,
            current_period_entropy.as_ref(),
            previous_period_entropy.as_ref(),
        ) else {
            if replotting {
                debug!(
                    %current_history_size,
                    "Skipped sector replotting, replot period entropy is not known yet"
                );
                sectors_being_modified.write().await.remove(&sector_index);
                return PlotSingleSectorResult::Skipped;
            }

            warn!(
                %current_history_size,
                "Replot period entropy is not known yet, retrying in {PLOTTING_RETRY_DELAY:?}"
            );
            tokio::time::sleep(PLOTTING_RETRY_DELAY).await;
            continue;
        };

        // The scheduler may queue a sector again before it was replotted
        if let Some(old_sector_metadata) = &maybe_old_sector_metadata
            && old_sector_metadata.history_size == target
        {
            debug!(
                %current_history_size,
                %target,
                "Skipped sector plotting, the old sector is already at the latest replot point"
            );
            sectors_being_modified.write().await.remove(&sector_index);
            return PlotSingleSectorResult::Skipped;
        }

        break (protocol_info, target);
    };

    if let Some(metrics) = metrics {
        metrics.sector_plotting.inc();
    }
    let sector_state = SectorUpdate::Plotting(SectorPlottingDetails::Starting {
        progress,
        replotting,
        last_queued,
    });
    handlers
        .sector_update
        .call_simple(&(sector_index, sector_state));

    let start = Instant::now();

    // TODO: This is a hack: plotters take the history size of the sector from the protocol info,
    //  which also has fields they don't use, they should take the history size and only the fields
    //  they use instead
    protocol_info.history_size = target;

    let (progress_sender, mut progress_receiver) = mpsc::channel(10);
    let farm_commitments_root = farm_commitments.farm_commitments_root();

    // Initiate plotting
    plotter
        .plot_sector(
            *public_key,
            farm_commitments_root,
            sector_index,
            protocol_info,
            *pieces_in_sector,
            replotting,
            progress_sender,
        )
        .await;

    if replotting {
        info!("Replotting sector ({progress:.2}% complete)");
    } else {
        info!("Plotting sector ({progress:.2}% complete)");
    }

    PlotSingleSectorResult::Scheduled(async move {
        let plotted_sector = loop {
            match plot_single_sector_internal(
                sector_index,
                *sector_size,
                plot_file,
                metadata_file,
                handlers,
                global_mutex,
                progress_receiver,
                metrics.as_ref(),
            )
            .await?
            {
                Ok(plotted_sector) => {
                    break plotted_sector;
                }
                Err(error) => {
                    warn!(
                        %error,
                        "Failed to plot sector, retrying in {PLOTTING_RETRY_DELAY:?}"
                    );

                    tokio::time::sleep(PLOTTING_RETRY_DELAY).await;
                }
            }

            let (retry_progress_sender, retry_progress_receiver) = mpsc::channel(10);
            progress_receiver = retry_progress_receiver;

            // Initiate plotting
            plotter
                .plot_sector(
                    *public_key,
                    farm_commitments_root,
                    sector_index,
                    protocol_info,
                    *pieces_in_sector,
                    replotting,
                    retry_progress_sender,
                )
                .await;

            if replotting {
                info!("Replotting sector retry");
            } else {
                info!("Plotting sector retry");
            }
        };

        let maybe_old_plotted_sector = maybe_old_sector_metadata.map(|old_sector_metadata| {
            let old_history_size = old_sector_metadata.history_size;
            let old_sector_id = SectorId::new(
                &public_key.hash(),
                &farm_commitments.farm_commitments_root(),
                sector_index,
                old_history_size,
            );

            PlottedSector {
                sector_id: old_sector_id,
                sector_index: plotted_sector.sector_index,
                sector_metadata: old_sector_metadata,
                piece_indexes: {
                    let mut piece_indexes = Vec::with_capacity(usize::from(*pieces_in_sector));
                    (PieceOffset::ZERO..)
                        .take(usize::from(*pieces_in_sector))
                        .map(|piece_offset| {
                            old_sector_id.derive_piece_index(
                                piece_offset,
                                old_history_size,
                                protocol_info.max_pieces_in_sector,
                                protocol_info.recent_segments,
                                protocol_info.recent_history_fraction,
                            )
                        })
                        .collect_into(&mut piece_indexes);
                    piece_indexes
                },
            }
        });

        if replotting {
            debug!("Sector replotted successfully");
        } else {
            debug!("Sector plotted successfully");
        }

        let sector_metadata = plotted_sector.sector_metadata.clone();

        let time = start.elapsed();
        if let Some(metrics) = metrics {
            metrics.sector_plotting_time.observe(time.as_secs_f64());
            metrics.sector_plotted.inc();
            metrics.update_sector_state(SectorState::Plotted);
        }
        let sector_state = SectorUpdate::Plotting(SectorPlottingDetails::Finished {
            plotted_sector,
            old_plotted_sector: maybe_old_plotted_sector,
            time,
        });
        handlers
            .sector_update
            .call_simple(&(sector_index, sector_state));

        Ok(SectorPlottingResult {
            sector_metadata,
            replotting,
            last_queued,
            plotting_permit,
        })
    })
}

/// Outer error is used to indicate irrecoverable plotting errors, while inner result is for
/// recoverable errors
#[expect(clippy::too_many_arguments, reason = "Internal API")]
async fn plot_single_sector_internal(
    sector_index: SectorIndex,
    sector_size: usize,
    plot_file: &StdArc<DirectIoFile>,
    metadata_file: &Arc<DirectIoFile>,
    handlers: &Handlers,
    global_mutex: &AsyncMutex<()>,
    mut progress_receiver: mpsc::Receiver<SectorPlottingProgress>,
    metrics: Option<&Arc<SingleDiskFarmMetrics>>,
) -> Result<Result<PlottedSector, PlottingError>, PlottingError> {
    // Process plotting progress notifications
    let progress_processor_fut = async {
        while let Some(progress) = progress_receiver.next().await {
            match progress {
                SectorPlottingProgress::Downloading => {
                    if let Some(metrics) = metrics {
                        metrics.sector_downloading.inc();
                    }
                    handlers.sector_update.call_simple(&(
                        sector_index,
                        SectorUpdate::Plotting(SectorPlottingDetails::Downloading),
                    ));
                }
                SectorPlottingProgress::Downloaded(time) => {
                    if let Some(metrics) = metrics {
                        metrics.sector_downloading_time.observe(time.as_secs_f64());
                        metrics.sector_downloaded.inc();
                    }
                    handlers.sector_update.call_simple(&(
                        sector_index,
                        SectorUpdate::Plotting(SectorPlottingDetails::Downloaded(time)),
                    ));
                }
                SectorPlottingProgress::Encoding => {
                    if let Some(metrics) = metrics {
                        metrics.sector_encoding.inc();
                    }
                    handlers.sector_update.call_simple(&(
                        sector_index,
                        SectorUpdate::Plotting(SectorPlottingDetails::Encoding),
                    ));
                }
                SectorPlottingProgress::Encoded(time) => {
                    if let Some(metrics) = metrics {
                        metrics.sector_encoding_time.observe(time.as_secs_f64());
                        metrics.sector_encoded.inc();
                    }
                    handlers.sector_update.call_simple(&(
                        sector_index,
                        SectorUpdate::Plotting(SectorPlottingDetails::Encoded(time)),
                    ));
                }
                SectorPlottingProgress::Finished {
                    plotted_sector,
                    time: _,
                    sector,
                } => {
                    return Ok((plotted_sector, sector));
                }
                SectorPlottingProgress::Error { error } => {
                    if let Some(metrics) = metrics {
                        metrics.sector_plotting_error.inc();
                    }
                    handlers.sector_update.call_simple(&(
                        sector_index,
                        SectorUpdate::Plotting(SectorPlottingDetails::Error(error.clone())),
                    ));
                    return Err(error);
                }
            }
        }

        Err("Plotting progress stream ended before plotting finished".to_string())
    };

    let (plotted_sector, mut sector) = match progress_processor_fut.await {
        Ok(result) => result,
        Err(error) => {
            return Ok(Err(PlottingError::LowLevel(error)));
        }
    };

    {
        // Take mutex briefly to make sure writing is allowed right now
        global_mutex.lock().await;

        if let Some(metrics) = metrics {
            metrics.sector_writing.inc();
        }
        handlers.sector_update.call_simple(&(
            sector_index,
            SectorUpdate::Plotting(SectorPlottingDetails::Writing),
        ));

        let start = Instant::now();

        {
            let sector_write_base_offset = u64::from(sector_index) * sector_size as u64;
            let mut total_received = 0;
            let mut sector_write_offset = sector_write_base_offset;
            while let Some(maybe_sector_chunk) = sector.next().await {
                let sector_chunk = match maybe_sector_chunk {
                    Ok(sector_chunk) => sector_chunk,
                    Err(error) => {
                        return Ok(Err(PlottingError::LowLevel(format!(
                            "Sector chunk receive error: {error}"
                        ))));
                    }
                };

                total_received += sector_chunk.len() as usize;

                if total_received > sector_size {
                    return Ok(Err(PlottingError::LowLevel(format!(
                        "Received too many bytes {total_received} instead of expected \
                        {sector_size} bytes"
                    ))));
                }

                let sector_chunk_size = u64::from(sector_chunk.len());

                trace!(sector_chunk_size, "Writing sector chunk to disk");
                let write_fut = task::spawn_blocking({
                    let plot_file = StdArc::clone(plot_file);

                    move || plot_file.write_at(sector_chunk, sector_write_offset)
                });
                write_fut.await.map_err(|error| {
                    PlottingError::LowLevel(format!("Failed to spawn blocking tokio task: {error}"))
                })??;

                sector_write_offset += sector_chunk_size;
            }
            drop(sector);

            if total_received != sector_size {
                return Ok(Err(PlottingError::LowLevel(format!(
                    "Received only {total_received} sector bytes out of {sector_size} \
                    expected bytes"
                ))));
            }
        }
        // Sector metadata is written after the sector on purpose. A sector is only (re)plotted when
        // it is plotted for the first time, is due under the replot schedule, is invalid or is
        // corrupted, and in all those cases the old sector is replaced anyway, so invalidating its
        // metadata before writing the sector would only increase write amplification.
        {
            let encoded_sector_metadata = plotted_sector.sector_metadata.encode_for_disk();
            let sector_metadata_offset = RESERVED_PLOT_METADATA
                + u64::from(sector_index)
                    * u64::from(SectorMetadataChecksummed::DISK_PAGES)
                    * u64::from(OwnedPages::ALIGN);
            let write_fut = task::spawn_blocking({
                let metadata_file = Arc::clone(metadata_file);

                move || metadata_file.write_at(encoded_sector_metadata, sector_metadata_offset)
            });
            write_fut.await.map_err(|error| {
                PlottingError::LowLevel(format!("Failed to spawn blocking tokio task: {error}"))
            })??;
        }

        let time = start.elapsed();
        if let Some(metrics) = metrics {
            metrics.sector_writing_time.observe(time.as_secs_f64());
            metrics.sector_written.inc();
        }
        handlers.sector_update.call_simple(&(
            sector_index,
            SectorUpdate::Plotting(SectorPlottingDetails::Written(time)),
        ));
    }

    Ok(Ok(plotted_sector))
}

pub(super) struct PlottingSchedulerOptions<NC> {
    pub(super) replot_schedule: ReplotSchedule,
    pub(super) replot_position_key: ReplotPositionKey,
    pub(super) sectors_indices_left_to_plot: Range<SectorIndex>,
    pub(super) target_sector_count: u16,
    pub(super) last_archived_segment_index: SegmentIndex,
    pub(super) node_client: NC,
    pub(super) handlers: Arc<Handlers>,
    pub(super) sectors_metadata: StdArc<AsyncRwLock<Vec<SectorMetadataChecksummed>>>,
    pub(super) sectors_to_plot_sender: mpsc::Sender<SectorToPlot>,
    // Max delay between segment header being acknowledged by farmer and potentially
    // triggering replotting
    pub(super) new_segment_processing_delay: Duration,
    pub(super) metrics: Option<Arc<SingleDiskFarmMetrics>>,
}

pub(super) async fn plotting_scheduler<NC>(
    plotting_scheduler_options: PlottingSchedulerOptions<NC>,
) -> Result<(), BackgroundTaskError>
where
    NC: NodeClient,
{
    let PlottingSchedulerOptions {
        replot_schedule,
        replot_position_key,
        sectors_indices_left_to_plot,
        target_sector_count,
        last_archived_segment_index,
        node_client,
        handlers,
        sectors_metadata,
        sectors_to_plot_sender,
        new_segment_processing_delay,
        metrics,
    } = plotting_scheduler_options;

    // Create a proxy channel with atomically updatable last archived segment that allows to not
    // buffer messages from RPC subscription but also access the most recent value at any time
    let (new_segment_index_sender, new_segment_index_receiver) =
        watch::channel(last_archived_segment_index);

    let read_new_super_segments_notifications_fut = read_new_segment_index_notifications(
        &node_client,
        new_segment_index_sender,
        new_segment_processing_delay,
    );

    let send_plotting_notifications_fut = send_plotting_notifications(
        &replot_schedule,
        &replot_position_key,
        sectors_indices_left_to_plot,
        target_sector_count,
        &node_client,
        &handlers,
        sectors_metadata,
        new_segment_index_receiver,
        sectors_to_plot_sender,
        metrics.as_ref(),
    );

    select! {
        result = read_new_super_segments_notifications_fut.fuse() => {
            result
        }
        result = send_plotting_notifications_fut.fuse() => {
            result
        }
    }
}

async fn read_new_segment_index_notifications<NC>(
    node_client: &NC,
    new_super_segments_sender: watch::Sender<SegmentIndex>,
    new_segment_processing_delay: Duration,
) -> Result<(), BackgroundTaskError>
where
    NC: NodeClient,
{
    info!("Subscribing to new super segments");

    let mut super_segment_headers_notifications = node_client
        .subscribe_new_super_segment_headers()
        .await
        .map_err(|error| PlottingError::FailedToSubscribeArchivedSegments { error })?;

    while let Some(super_segment_header) = super_segment_headers_notifications.next().await {
        debug!(?super_segment_header, "New super segment");

        // There is no urgent need to rush replotting sectors immediately, and this delay allows for
        // newly archived pieces to be both cached locally and on other farmers on the network
        let delay = Duration::from_secs(rand::rng().random_range(
            new_segment_processing_delay.as_secs() / 10..=new_segment_processing_delay.as_secs(),
        ));
        tokio::time::sleep(delay).await;

        if new_super_segments_sender
            .send(super_segment_header.max_segment_index.as_inner())
            .is_err()
        {
            break;
        }
    }

    Ok(())
}

struct SectorToReplot {
    sector_index: SectorIndex,
    /// History size the sector is replotted at, the latest replot point of its index
    target: HistorySize,
}

/// State of a sector last reported by the scheduler, so that every change is reported once
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum ReportedSectorState {
    /// Valid until history reaches this next replot point
    Valid { next_point: HistorySize },
    /// The sector at this history size needs replotting
    NeedsReplotting { history_size: HistorySize },
}

#[expect(clippy::too_many_arguments, reason = "Internal API")]
async fn send_plotting_notifications<NC>(
    replot_schedule: &ReplotSchedule,
    replot_position_key: &ReplotPositionKey,
    sectors_indices_left_to_plot: Range<SectorIndex>,
    target_sector_count: u16,
    node_client: &NC,
    handlers: &Handlers,
    sectors_metadata: StdArc<AsyncRwLock<Vec<SectorMetadataChecksummed>>>,
    mut new_segment_index_receiver: watch::Receiver<SegmentIndex>,
    mut sectors_to_plot_sender: mpsc::Sender<SectorToPlot>,
    metrics: Option<&Arc<SingleDiskFarmMetrics>>,
) -> Result<(), BackgroundTaskError>
where
    NC: NodeClient,
{
    // Finish initial plotting if some sectors were not plotted fully yet
    for sector_index in sectors_indices_left_to_plot {
        let current_history_size = HistorySize::from(*new_segment_index_receiver.borrow());
        let (acknowledgement_sender, acknowledgement_receiver) = oneshot::channel();
        if let Err(error) = sectors_to_plot_sender
            .send(SectorToPlot {
                sector_index,
                current_history_size,
                progress: f32::from(u16::from(sector_index)) / f32::from(target_sector_count)
                    * 100.0,
                last_queued: u16::from(sector_index) + 1 == target_sector_count,
                acknowledgement_sender,
            })
            .await
        {
            warn!(%error, "Failed to send sector index for initial plotting");
            return Ok(());
        }

        // We do not care if message was sent back or sender was just dropped
        let _: Result<(), _> = acknowledgement_receiver.await;
    }

    // States that were last reported for each sector index
    let mut reported_states = vec![None::<ReportedSectorState>; usize::from(target_sector_count)];
    // 10% capacity is generous and should prevent reallocation in most cases
    let mut sectors_to_replot = Vec::with_capacity(usize::from(target_sector_count) / 10);

    loop {
        let current_history_size =
            HistorySize::from(*new_segment_index_receiver.borrow_and_update());
        trace!(%current_history_size, "New super segment received");

        // At history size 1 every sector is at the latest replot point of its index or above it
        if current_history_size != HistorySize::ONE {
            let (current_period_entropy, previous_period_entropy) =
                latest_point_entropies(node_client, replot_schedule, current_history_size).await?;
            let current_period_index = ReplotPeriodIndex::from_history_size(current_history_size);
            // Whether some sectors can't be checked until the node knows the period entropies
            let mut period_entropy_missing = false;

            let sectors_metadata = sectors_metadata.read().await;
            for sector_metadata in sectors_metadata.iter() {
                let sector_index = sector_metadata.sector_index;
                let history_size = sector_metadata.history_size;

                // The sector was plotted with a node that was ahead of the current one
                if history_size > current_history_size {
                    continue;
                }

                let Some(target) = replot_position_key.latest_replot_point(
                    sector_index,
                    current_history_size,
                    current_period_entropy.as_ref(),
                    previous_period_entropy.as_ref(),
                ) else {
                    period_entropy_missing = true;
                    continue;
                };

                let state = if history_size == target {
                    // The next replot point is only known without fetching more entropy if it is
                    // in the current period
                    current_period_entropy
                        .map(|current_period_entropy| {
                            replot_position_key.replot_point(
                                sector_index,
                                current_period_index,
                                &current_period_entropy,
                            )
                        })
                        .filter(|&next_point| next_point > current_history_size)
                        .map(|next_point| ReportedSectorState::Valid { next_point })
                } else {
                    // Whether the sector is due within its grace, missed it or isn't at a replot
                    // point, it is replotted at the latest replot point once there is capacity
                    debug!(
                        %sector_index,
                        %history_size,
                        %target,
                        "Sector needs replotting, scheduling replotting"
                    );
                    sectors_to_replot.push(SectorToReplot {
                        sector_index,
                        target,
                    });
                    Some(ReportedSectorState::NeedsReplotting { history_size })
                };

                if let Some(reported_state) = reported_states.get_mut(usize::from(sector_index))
                    && *reported_state != state
                {
                    *reported_state = state;
                    match state {
                        Some(ReportedSectorState::Valid { next_point }) => {
                            handlers.sector_update.call_simple(&(
                                sector_index,
                                SectorUpdate::Expiration(SectorExpirationDetails::Determined {
                                    expires_at: next_point.segment_index(),
                                }),
                            ));
                        }
                        Some(ReportedSectorState::NeedsReplotting { history_size: _ }) => {
                            if let Some(metrics) = metrics {
                                metrics.update_sector_state(SectorState::Expired);
                            }
                            handlers.sector_update.call_simple(&(
                                sector_index,
                                SectorUpdate::Expiration(SectorExpirationDetails::Expired),
                            ));
                        }
                        None => {}
                    }
                }
            }
            drop(sectors_metadata);

            if period_entropy_missing {
                warn!(
                    %current_history_size,
                    "Replot period entropy is not known yet, checking sectors again with the next \
                    super segment"
                );
            }
        }

        let sectors_queued = sectors_to_replot.len();
        // A sector whose latest replot point is older was due earlier, so its grace ends earlier
        sectors_to_replot.sort_by_key(|sector_to_replot| {
            (sector_to_replot.target, sector_to_replot.sector_index)
        });
        for (
            index,
            SectorToReplot {
                sector_index,
                target: _,
            },
        ) in sectors_to_replot.drain(..).enumerate()
        {
            let (acknowledgement_sender, acknowledgement_receiver) = oneshot::channel();
            if let Err(error) = sectors_to_plot_sender
                .send(SectorToPlot {
                    sector_index,
                    current_history_size,
                    progress: index as f32 / sectors_queued as f32 * 100.0,
                    last_queued: index + 1 == sectors_queued,
                    acknowledgement_sender,
                })
                .await
            {
                warn!(%error, "Failed to send sector index for replotting");
                return Ok(());
            }

            // We do not care if message was sent back or sender was just dropped
            let _: Result<(), _> = acknowledgement_receiver.await;
        }

        if new_segment_index_receiver.changed().await.is_err() {
            break;
        }
    }

    Ok(())
}
