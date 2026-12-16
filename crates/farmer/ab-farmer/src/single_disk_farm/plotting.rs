#[cfg(test)]
mod tests;

use crate::farm::{SectorExpirationDetails, SectorPlottingDetails, SectorUpdate};
use crate::node_client::NodeClient;
use crate::plotter::{Plotter, SectorPlottingProgress};
use crate::single_disk_farm::metrics::{SectorState, SingleDiskFarmMetrics};
use crate::single_disk_farm::plot_cache::DiskPlotCache;
use crate::single_disk_farm::{BackgroundTaskError, Handlers, RESERVED_PLOT_METADATA};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_aligned_buffer::alignment::Align4096;
use ab_core_primitives::ed25519::Ed25519PublicKey;
use ab_core_primitives::replot_schedule::{
    ReplotPeriodEntropy, ReplotPeriodIndex, ReplotPositionKey, ReplotSchedule,
};
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::{HistorySize, SegmentIndex};
use ab_direct_io_file::{DirectIoFile, IoBufError, OwnedPages};
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::plotting::PlottedSector;
use ab_farmer_components::sector::{SectorMetadataChecksummed, sector_size};
use async_lock::{Mutex as AsyncMutex, RwLock as AsyncRwLock, RwLockReadGuard};
use futures::channel::mpsc;
use futures::future::{Fuse, FusedFuture};
use futures::stream::FuturesUnordered;
use futures::{FutureExt, Stream, StreamExt, select};
use rand::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::num::NonZeroUsize;
use std::pin::{Pin, pin};
use std::sync::Arc as StdArc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::watch;
use tokio::task;
use tracing::{Instrument, debug, info, info_span, trace, warn};
use triomphe::Arc;

const PLOTTING_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Errors that happen during plotting
#[derive(Debug, Error)]
pub enum PlottingError {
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
}

impl<B> From<IoBufError<B>> for PlottingError {
    #[inline]
    fn from(error: IoBufError<B>) -> Self {
        Self::Io(error.into())
    }
}

pub(super) struct SectorPlottingOptions<'a> {
    pub(super) public_key: Ed25519PublicKey,
    pub(super) farm_commitments: StdArc<FarmCommitments>,
    /// Protocol info, all fields except history size are chain constants
    pub(super) farmer_protocol_info: FarmerProtocolInfo,
    pub(super) pieces_in_sector: u16,
    pub(super) sectors_metadata: &'a AsyncRwLock<Box<[Option<SectorMetadataChecksummed>]>>,
    pub(super) plot_file: StdArc<DirectIoFile>,
    pub(super) metadata_file: Arc<DirectIoFile>,
    pub(super) plot_cache: DiskPlotCache,
    pub(super) handlers: &'a Handlers,
    pub(super) global_mutex: &'a AsyncMutex<()>,
    pub(super) plotter: StdArc<dyn Plotter>,
    pub(super) metrics: Option<Arc<SingleDiskFarmMetrics>>,
}

pub(super) struct PlottingOptions<'a, NC> {
    pub(super) node_client: &'a NC,
    pub(super) replot_position_key: ReplotPositionKey,
    /// Max segment index of the newest super segment, after the processing delay
    pub(super) new_segment_index_receiver: watch::Receiver<SegmentIndex>,
    pub(super) sector_plotting_options: SectorPlottingOptions<'a>,
    pub(super) max_plotting_sectors_per_farm: NonZeroUsize,
}

/// A sector to plot at the latest replot point of its index
#[derive(Debug, Copy, Clone, PartialEq)]
struct SectorToPlot {
    sector_index: SectorIndex,
    /// History size the sector is plotted at, the latest replot point of its index
    target: HistorySize,
    /// Whether a sector that is plotted is replotted rather than plotted for the first time
    replotting: bool,
    /// Whether the plotted sector is invalidated
    invalidated: bool,
    /// Progress so far in % (not including this sector)
    progress: f32,
    /// Whether this is the last sector queued so far
    last_queued: bool,
}

/// State of a sector last reported by the plotting loop
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum ReportedSectorState {
    /// Valid until history reaches this next replot point
    Valid { next_point: HistorySize },
    /// The sector needs replotting
    NeedsReplotting,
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

/// Everything a [scan](PlottingState::scan()) at a history size needs
struct ScanInputs<'a> {
    history_size: HistorySize,
    current_period_entropy: Option<ReplotPeriodEntropy>,
    previous_period_entropy: Option<ReplotPeriodEntropy>,
    sectors_metadata: RwLockReadGuard<'a, Box<[Option<SectorMetadataChecksummed>]>>,
}

impl<'a> ScanInputs<'a> {
    /// Fetch the period entropies needed at `history_size` and lock sectors metadata for reading
    async fn fetch<NC>(
        history_size: HistorySize,
        node_client: &NC,
        replot_schedule: &ReplotSchedule,
        sectors_metadata: &'a AsyncRwLock<Box<[Option<SectorMetadataChecksummed>]>>,
    ) -> Result<Self, PlottingError>
    where
        NC: NodeClient,
    {
        let (current_period_entropy, previous_period_entropy) =
            latest_point_entropies(node_client, replot_schedule, history_size).await?;

        Ok(Self {
            history_size,
            current_period_entropy,
            previous_period_entropy,
            sectors_metadata: sectors_metadata.read().await,
        })
    }
}

/// Sectors to plot at the latest scanned history size and sectors being plotted
struct PlottingState<'a> {
    replot_position_key: ReplotPositionKey,
    /// Sectors that are not plotted yet, lowest sector index first
    sectors_to_plot: VecDeque<SectorToPlot>,
    /// Sectors to replot, invalidated sectors first, then ordered by target and sector index
    sectors_to_replot: VecDeque<SectorToPlot>,
    /// Sectors being plotted and whether each of them is being replotted
    sectors_in_flight: HashMap<SectorIndex, bool>,
    /// States that were last reported for each sector index, so that every change is reported once
    reported_states: Box<[Option<ReportedSectorState>]>,
    handlers: &'a Handlers,
    metrics: Option<&'a Arc<SingleDiskFarmMetrics>>,
}

impl<'a> PlottingState<'a> {
    fn new(
        replot_position_key: ReplotPositionKey,
        sector_count: usize,
        handlers: &'a Handlers,
        metrics: Option<&'a Arc<SingleDiskFarmMetrics>>,
    ) -> Self {
        Self {
            replot_position_key,
            sectors_to_plot: VecDeque::new(),
            sectors_to_replot: VecDeque::new(),
            sectors_in_flight: HashMap::new(),
            reported_states: vec![None; sector_count].into_boxed_slice(),
            handlers,
            metrics,
        }
    }

    /// Replace sectors to plot with sectors that need plotting at `history_size`, except those
    /// being plotted, and report changes of sector states
    fn scan(
        &mut self,
        history_size: HistorySize,
        current_period_entropy: Option<&ReplotPeriodEntropy>,
        previous_period_entropy: Option<&ReplotPeriodEntropy>,
        sectors_metadata: &[Option<SectorMetadataChecksummed>],
    ) {
        trace!(%history_size, "Scanning sectors");

        let sector_count = u16::try_from(sectors_metadata.len())
            .expect("There is metadata of at most `u16::MAX` sectors; qed");
        let current_period_index = ReplotPeriodIndex::from_history_size(history_size);
        // Whether some sectors can't be checked until the node knows the period entropies
        let mut period_entropy_missing = false;

        self.sectors_to_plot.clear();
        self.sectors_to_replot.clear();

        for (sector_index, maybe_sector_metadata) in (0..sector_count)
            .map(SectorIndex::from)
            .zip(sectors_metadata)
        {
            // A sector being plotted is checked again by the first scan after it is plotted
            if self.sectors_in_flight.contains_key(&sector_index) {
                continue;
            }

            // A sector plotted with a node that was ahead of the current one is left alone unless
            // it is invalidated
            if let Some(sector_metadata) = maybe_sector_metadata
                && sector_metadata.history_size > history_size
                && !sector_metadata.is_invalidated()
            {
                continue;
            }

            let Some(target) = self.replot_position_key.latest_replot_point(
                sector_index,
                history_size,
                current_period_entropy,
                previous_period_entropy,
            ) else {
                period_entropy_missing = true;
                continue;
            };

            let Some(sector_metadata) = maybe_sector_metadata else {
                self.sectors_to_plot.push_back(SectorToPlot {
                    sector_index,
                    target,
                    replotting: false,
                    invalidated: false,
                    progress: f32::from(u16::from(sector_index)) / f32::from(sector_count) * 100.0,
                    last_queued: false,
                });
                continue;
            };
            let sector_history_size = sector_metadata.history_size;
            let invalidated = sector_metadata.is_invalidated();

            let state = if sector_history_size == target && !invalidated {
                // The next replot point is only known without fetching more entropy if it is in
                // the current period
                current_period_entropy
                    .map(|current_period_entropy| {
                        self.replot_position_key.replot_point(
                            sector_index,
                            current_period_index,
                            current_period_entropy,
                        )
                    })
                    .filter(|&next_point| next_point > history_size)
                    .map(|next_point| ReportedSectorState::Valid { next_point })
            } else {
                // Whether the sector is due within its grace, missed it, isn't at a replot point or
                // is invalidated, it is replotted at the latest replot point
                debug!(
                    %sector_index,
                    %sector_history_size,
                    %target,
                    "Sector needs replotting, scheduling replotting"
                );
                self.sectors_to_replot.push_back(SectorToPlot {
                    sector_index,
                    target,
                    replotting: true,
                    invalidated,
                    progress: 0.0,
                    last_queued: false,
                });
                Some(ReportedSectorState::NeedsReplotting)
            };

            self.report(sector_index, state);
        }

        if period_entropy_missing {
            // This is practically unreachable, history size comes from super segments that the
            // node already has, while the entropies come from super segments before them
            warn!(
                %history_size,
                "Replot period entropy is not known yet, checking sectors again with the next \
                super segment"
            );
        }

        // An invalidated sector earns nothing until it is replotted, while a sector that is due
        // still farms within its grace, so invalidated sectors are replotted first. Otherwise, a
        // sector whose latest replot point is older was due earlier, so its grace ends earlier.
        self.sectors_to_replot
            .make_contiguous()
            .sort_by_key(|sector_to_plot| {
                (
                    !sector_to_plot.invalidated,
                    sector_to_plot.target,
                    sector_to_plot.sector_index,
                )
            });
        let sectors_to_replot_count = u16::try_from(self.sectors_to_replot.len())
            .expect("There are at most `u16::MAX` sectors; qed");
        for (sector_to_plot, position) in self.sectors_to_replot.iter_mut().zip(0_u16..) {
            sector_to_plot.progress =
                f32::from(position) / f32::from(sectors_to_replot_count) * 100.0;
        }

        if let Some(sector_to_plot) = self.sectors_to_plot.back_mut() {
            sector_to_plot.last_queued = true;
        }
        if let Some(sector_to_plot) = self.sectors_to_replot.back_mut() {
            sector_to_plot.last_queued = true;
        }
    }

    /// Take the next sector to plot, it is being plotted until [`Self::sector_plotted()`] is
    /// called.
    ///
    /// Sectors that are not plotted come before sectors to replot, including invalidated ones,
    /// since neither earns anything until it is plotted.
    fn next_sector(&mut self) -> Option<SectorToPlot> {
        let sector_to_plot = self
            .sectors_to_plot
            .pop_front()
            .or_else(|| self.sectors_to_replot.pop_front())?;
        self.sectors_in_flight
            .insert(sector_to_plot.sector_index, sector_to_plot.replotting);

        Some(sector_to_plot)
    }

    /// Plotting of a sector from [`Self::next_sector()`] has finished
    fn sector_plotted(&mut self, sector_index: SectorIndex) {
        let replotting = self
            .sectors_in_flight
            .remove(&sector_index)
            .expect("Only sectors from `next_sector()` are plotted; qed");

        // Only plotting changes whether a sector is plotted, so a sector that is not replotted was
        // not plotted before
        if !replotting && let Some(metrics) = self.metrics {
            metrics.move_sector(SectorState::NotPlotted, SectorState::Plotted);
        }
        // The new sector is reported once it needs replotting
        self.report(sector_index, None);

        let sectors_left = if replotting {
            &self.sectors_to_replot
        } else {
            &self.sectors_to_plot
        };
        if sectors_left.is_empty()
            && !self
                .sectors_in_flight
                .values()
                .any(|&in_flight_replotting| in_flight_replotting == replotting)
        {
            if replotting {
                info!("Replotting complete");
            } else {
                info!("Initial plotting complete");
            }
        }
    }

    /// Report the state of a sector if it changed
    fn report(&mut self, sector_index: SectorIndex, state: Option<ReportedSectorState>) {
        let Some(reported_state) = self.reported_states.get_mut(usize::from(sector_index)) else {
            return;
        };
        if *reported_state == state {
            return;
        }

        // A sector that needed replotting was replotted
        if *reported_state == Some(ReportedSectorState::NeedsReplotting)
            && let Some(metrics) = self.metrics
        {
            metrics.move_sector(SectorState::Expired, SectorState::Plotted);
        }

        *reported_state = state;
        match state {
            Some(ReportedSectorState::Valid { next_point }) => {
                self.handlers.sector_update.call_simple(&(
                    sector_index,
                    SectorUpdate::Expiration(SectorExpirationDetails::Determined {
                        expires_at: next_point.segment_index(),
                    }),
                ));
            }
            Some(ReportedSectorState::NeedsReplotting) => {
                if let Some(metrics) = self.metrics {
                    metrics.move_sector(SectorState::Plotted, SectorState::Expired);
                }
                self.handlers.sector_update.call_simple(&(
                    sector_index,
                    SectorUpdate::Expiration(SectorExpirationDetails::Expired),
                ));
            }
            None => {}
        }
    }
}

/// Starts plotting process.
///
/// Sectors are scanned at the history size of the newest super segment, after the processing
/// delay, and again whenever it changes. Sectors that are not plotted are plotted first, then
/// sectors that need replotting, at most `max_plotting_sectors_per_farm` at a time.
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
        node_client,
        replot_position_key,
        mut new_segment_index_receiver,
        sector_plotting_options,
        max_plotting_sectors_per_farm,
    } = plotting_options;

    let sector_plotting_options = &sector_plotting_options;
    let sectors_metadata = sector_plotting_options.sectors_metadata;
    let replot_schedule = &sector_plotting_options.farmer_protocol_info.replot_schedule;
    let mut plotting_state = PlottingState::new(
        replot_position_key,
        sectors_metadata.read().await.len(),
        sector_plotting_options.handlers,
        sector_plotting_options.metrics.as_ref(),
    );
    let mut sectors_being_plotted = FuturesUnordered::new();

    let history_size = HistorySize::from(*new_segment_index_receiver.borrow_and_update());
    let scan_inputs_fut =
        ScanInputs::fetch(history_size, node_client, replot_schedule, sectors_metadata).fuse();
    let mut scan_inputs_fut = pin!(scan_inputs_fut);
    // Plotting of the next sector until the plotter accepts it (backpressure)
    let mut sector_plotting_init_fut = pin!(Fuse::terminated());

    // Start plotting of the next sector whenever there is capacity, while waiting for sectors that
    // already started plotting to finish plotting and for history size changes. The loop waits
    // only in `select!` and never in its branches. A future that waits for an async lock or the
    // global mutex is the only one woken up when it becomes available, so not polling a sector
    // being plotted or the next scan at that time would block everyone else waiting for it.
    loop {
        if sector_plotting_init_fut.is_terminated()
            && plotting_state.sectors_in_flight.len() < max_plotting_sectors_per_farm.get()
            && let Some(sector_to_plot) = plotting_state.next_sector()
        {
            let sector_index = sector_to_plot.sector_index;
            sector_plotting_init_fut.set(
                plot_single_sector(sector_to_plot, sector_plotting_options)
                    .instrument(info_span!("", %sector_index))
                    .fuse(),
            );
        }

        select! {
            sector_plotting_fut = sector_plotting_init_fut => {
                sectors_being_plotted.push(sector_plotting_fut);
            }
            sector_plotting_result = sectors_being_plotted.select_next_some() => {
                let sector_index = sector_plotting_result?;
                plotting_state.sector_plotted(sector_index);
            }
            result = new_segment_index_receiver.changed().fuse() => {
                if result.is_err() {
                    // Super segment notifications ended
                    return Ok(());
                }

                let history_size =
                    HistorySize::from(*new_segment_index_receiver.borrow_and_update());
                scan_inputs_fut.set(
                    ScanInputs::fetch(history_size, node_client, replot_schedule, sectors_metadata)
                        .fuse(),
                );
            }
            scan_inputs = scan_inputs_fut => {
                let scan_inputs = scan_inputs?;
                plotting_state.scan(
                    scan_inputs.history_size,
                    scan_inputs.current_period_entropy.as_ref(),
                    scan_inputs.previous_period_entropy.as_ref(),
                    &scan_inputs.sectors_metadata,
                );
            }
        }
    }
}

/// Plot a sector, returns once the plotter accepted it.
///
/// The returned future finishes plotting and updates the metadata of the sector in memory, it
/// resolves to the sector index.
async fn plot_single_sector<'a>(
    sector_to_plot: SectorToPlot,
    sector_plotting_options: &'a SectorPlottingOptions<'a>,
) -> impl Future<Output = Result<SectorIndex, PlottingError>> + 'a {
    let SectorPlottingOptions {
        public_key,
        farm_commitments,
        farmer_protocol_info,
        pieces_in_sector,
        sectors_metadata,
        plot_file: _,
        metadata_file: _,
        plot_cache,
        handlers,
        global_mutex: _,
        plotter,
        metrics,
    } = sector_plotting_options;

    let SectorToPlot {
        sector_index,
        target,
        replotting,
        invalidated: _,
        progress,
        last_queued,
    } = sector_to_plot;
    trace!("Preparing to plot sector");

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

    // TODO: Plotters take the history size of the sector from the protocol info, which also has
    //  fields they don't use, they should take the history size and only the fields they use
    //  instead
    let farmer_protocol_info = FarmerProtocolInfo {
        history_size: target,
        ..*farmer_protocol_info
    };
    let farm_commitments_root = farm_commitments.farm_commitments_root();

    // Initiate plotting, returns once the plotter accepted the sector
    let initiate_plotting = async move || {
        let (progress_sender, progress_receiver) = mpsc::channel(10);

        plotter
            .plot_sector(
                *public_key,
                farm_commitments_root,
                sector_index,
                farmer_protocol_info,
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

        progress_receiver
    };

    let mut progress_receiver = initiate_plotting().await;

    async move {
        // Metadata of the sector before it was written, taken once, `None` inside if the sector
        // was not plotted
        let mut maybe_old_sector_metadata = None;

        let plotted_sector = loop {
            let error = match wait_for_plotted_sector(
                sector_index,
                sector_plotting_options,
                progress_receiver,
            )
            .await
            {
                Ok((plotted_sector, sector)) => {
                    // Taking the metadata of the sector excludes it from audits, piece reads and
                    // plotted sectors of the farm, and waits for those that may still use the old
                    // sector, since they hold a read lock. The sector stays without metadata across
                    // retries, it may be partially written already.
                    if maybe_old_sector_metadata.is_none() {
                        let mut sectors_metadata = sectors_metadata.write().await;
                        maybe_old_sector_metadata = Some(
                            sectors_metadata
                                .get_mut(usize::from(sector_index))
                                .expect("Every sector of the farm has an entry; qed")
                                .take(),
                        );
                        // Pieces being written into the plot cache hold a read lock too, so none of
                        // them is written into the sector after this
                        plot_cache.exclude_sector(sector_index);
                    }

                    let write_sector_fut = write_sector(
                        sector_index,
                        sector_plotting_options,
                        &plotted_sector,
                        sector,
                    );
                    match write_sector_fut.await? {
                        Ok(()) => {
                            break plotted_sector;
                        }
                        Err(error) => error,
                    }
                }
                Err(error) => error,
            };

            warn!(
                %error,
                "Failed to plot sector, retrying in {PLOTTING_RETRY_DELAY:?}"
            );
            tokio::time::sleep(PLOTTING_RETRY_DELAY).await;

            progress_receiver = initiate_plotting().await;
        };

        *sectors_metadata
            .write()
            .await
            .get_mut(usize::from(sector_index))
            .expect("Every sector of the farm has an entry; qed") =
            Some(plotted_sector.sector_metadata.clone());

        if replotting {
            debug!("Sector replotted successfully");
        } else {
            debug!("Sector plotted successfully");
        }

        let maybe_old_plotted_sector = maybe_old_sector_metadata
            .expect("Taken before the sector is written; qed")
            .map(|old_sector_metadata| {
                PlottedSector::from_sector_metadata(
                    &public_key.hash(),
                    &farm_commitments_root,
                    old_sector_metadata,
                    *pieces_in_sector,
                    &farmer_protocol_info,
                )
            });

        let time = start.elapsed();
        if let Some(metrics) = metrics {
            metrics.sector_plotting_time.observe(time.as_secs_f64());
            metrics.sector_plotted.inc();
        }
        let sector_state = SectorUpdate::Plotting(SectorPlottingDetails::Finished {
            plotted_sector,
            old_plotted_sector: maybe_old_plotted_sector,
            time,
        });
        handlers
            .sector_update
            .call_simple(&(sector_index, sector_state));

        Ok(sector_index)
    }
    .in_current_span()
}

/// Wait for the plotter to finish plotting of a sector, returns the plotted sector and the stream
/// of its bytes, all errors are recoverable
async fn wait_for_plotted_sector(
    sector_index: SectorIndex,
    sector_plotting_options: &SectorPlottingOptions<'_>,
    mut progress_receiver: mpsc::Receiver<SectorPlottingProgress>,
) -> Result<
    (
        PlottedSector,
        Pin<Box<dyn Stream<Item = Result<SharedAlignedBuffer<Align4096>, String>> + Send + Sync>>,
    ),
    PlottingError,
> {
    let handlers = sector_plotting_options.handlers;
    let metrics = sector_plotting_options.metrics.as_ref();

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
                return Err(PlottingError::LowLevel(error));
            }
        }
    }

    Err(PlottingError::LowLevel(
        "Plotting progress stream ended before plotting finished".to_string(),
    ))
}

/// Write a plotted sector and its metadata.
///
/// Outer error is used to indicate irrecoverable plotting errors, while inner result is for
/// recoverable errors.
async fn write_sector<Sector>(
    sector_index: SectorIndex,
    sector_plotting_options: &SectorPlottingOptions<'_>,
    plotted_sector: &PlottedSector,
    mut sector: Sector,
) -> Result<Result<(), PlottingError>, PlottingError>
where
    Sector: Stream<Item = Result<SharedAlignedBuffer<Align4096>, String>> + Unpin,
{
    let handlers = sector_plotting_options.handlers;
    let metrics = sector_plotting_options.metrics.as_ref();
    let sector_size = sector_size(sector_plotting_options.pieces_in_sector);

    // Take mutex briefly to make sure writing is allowed right now
    sector_plotting_options.global_mutex.lock().await;

    if let Some(metrics) = metrics {
        metrics.sector_writing.inc();
    }
    handlers.sector_update.call_simple(&(
        sector_index,
        SectorUpdate::Plotting(SectorPlottingDetails::Writing),
    ));

    let start = Instant::now();

    {
        let sector_write_base_offset = u64::from(sector_index)
            * u64::try_from(sector_size).expect("Sector size fits into `u64`; qed");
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

            total_received += usize::try_from(sector_chunk.len())
                .expect("Sector chunk size fits into `usize`; qed");

            if total_received > sector_size {
                return Ok(Err(PlottingError::LowLevel(format!(
                    "Received too many bytes {total_received} instead of expected \
                    {sector_size} bytes"
                ))));
            }

            let sector_chunk_size = u64::from(sector_chunk.len());

            trace!(sector_chunk_size, "Writing sector chunk to disk");
            let write_fut = task::spawn_blocking({
                let plot_file = StdArc::clone(&sector_plotting_options.plot_file);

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
            let metadata_file = Arc::clone(&sector_plotting_options.metadata_file);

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

    Ok(Ok(()))
}

pub(super) async fn read_new_segment_index_notifications<NC>(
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
