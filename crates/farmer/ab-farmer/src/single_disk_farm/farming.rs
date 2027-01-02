//! Farming-related utilities
//!
//! These utilities do not expose the whole farming workflow, but rather small bits of it that can
//! be useful externally (for example for benchmarking purposes in CLI).

pub mod rayon_files;
// Hashing all shard membership commitment chains takes too long under Miri
#[cfg(not(miri))]
#[cfg(test)]
mod tests;

use crate::farm::{
    AuditingDetails, FarmingError, FarmingNotification, ProvingDetails, ProvingResult,
};
use crate::node_client::NodeClient;
use crate::single_disk_farm::Handlers;
use crate::single_disk_farm::metrics::SingleDiskFarmMetrics;
use ab_core_primitives::address::Address;
use ab_core_primitives::pos::PosSeed;
use ab_core_primitives::replot_schedule::ReplotPositionKey;
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::solutions::{Solution, SolutionDistance};
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::ReadAtSync;
use ab_farmer_components::auditing::{AuditingError, audit_plot_sync};
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::proving::{ProvableSolutions, ProvingError};
use ab_farmer_components::sector::SectorMetadataChecksummed;
use ab_farmer_rpc_primitives::{SlotInfo, SolutionResponse};
use ab_proof_of_space::{Table, TableGenerator};
use async_lock::{Mutex as AsyncMutex, RwLock as AsyncRwLock};
use futures::StreamExt;
use futures::channel::mpsc;
use rayon::ThreadPool;
use std::sync::Arc as StdArc;
use std::time::Instant;
use tracing::{Span, debug, info, trace, warn};
use triomphe::Arc;

/// How many non-fatal errors should happen in a row before farm is considered non-operational
const NON_FATAL_ERROR_LIMIT: usize = 10;

pub(super) async fn slot_notification_forwarder<NC>(
    node_client: &NC,
    mut slot_info_forwarder_sender: mpsc::Sender<SlotInfo>,
    metrics: Option<Arc<SingleDiskFarmMetrics>>,
) -> Result<(), FarmingError>
where
    NC: NodeClient,
{
    info!("Subscribing to slot info notifications");

    let mut slot_info_notifications = node_client
        .subscribe_slot_info()
        .await
        .map_err(|error| FarmingError::FailedToSubscribeSlotInfo { error })?;

    while let Some(slot_info) = slot_info_notifications.next().await {
        debug!(?slot_info, "New slot");

        let slot = slot_info.slot;

        // Error means farmer is still solving for previous slot, which is too late, and we need to
        // skip this slot
        if slot_info_forwarder_sender.try_send(slot_info).is_err() {
            if let Some(metrics) = &metrics {
                metrics.skipped_slots.inc();
            }
            debug!(%slot, "Slow farming, skipping slot");
        }
    }

    Err(FarmingError::SlotNotificationStreamEnded)
}

/// Plot audit options
#[derive(Debug)]
pub struct PlotAuditOptions<'a, PosTable>
where
    PosTable: Table,
{
    /// Farm commitments of the farm
    pub farm_commitments: &'a FarmCommitments,
    /// Slot info for the audit
    pub slot_info: SlotInfo,
    /// Number of pieces in each sector of the farm
    pub pieces_in_sector: u16,
    /// Metadata of all sectors, `None` for sectors that are not plotted
    pub sectors_metadata: &'a [Option<SectorMetadataChecksummed>],
    /// Erasure coding instance
    pub erasure_coding: &'a ErasureCoding,
    /// Proof of space table generator
    pub table_generator: &'a PosTable::Generator,
}

impl<PosTable> Clone for PlotAuditOptions<'_, PosTable>
where
    PosTable: Table,
{
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<PosTable> Copy for PlotAuditOptions<'_, PosTable> where PosTable: Table {}

/// Plot auditing implementation
#[derive(Debug)]
pub struct PlotAudit<Plot>(Plot)
where
    Plot: ReadAtSync;

impl<'a, Plot> PlotAudit<Plot>
where
    Plot: ReadAtSync + 'a,
{
    /// Create a new instance
    pub fn new(plot: Plot) -> Self {
        Self(plot)
    }

    /// Audit this plot.
    ///
    /// Sectors that can't be audited or whose solution candidates can't be turned into solutions
    /// are returned with an error, such that they can be replotted. An error for the whole plot is
    /// only returned if none of the sectors can be audited.
    #[expect(
        clippy::type_complexity,
        reason = "Probably not worth creating type aliases"
    )]
    pub fn audit<PosTable>(
        &'a self,
        options: PlotAuditOptions<'a, PosTable>,
    ) -> Result<
        Vec<(
            SectorIndex,
            Result<
                impl ProvableSolutions<Item = Result<Solution, ProvingError>>
                + use<'a, Plot, PosTable>
                + 'a,
                FarmingError,
            >,
        )>,
        AuditingError,
    >
    where
        PosTable: Table,
    {
        let PlotAuditOptions {
            farm_commitments,
            slot_info,
            pieces_in_sector,
            sectors_metadata,
            erasure_coding,
            table_generator,
        } = options;

        let audit_results = audit_plot_sync(
            farm_commitments,
            slot_info.shard_rotation_index,
            &slot_info.global_challenge,
            slot_info.solution_range,
            pieces_in_sector,
            &self.0,
            sectors_metadata,
        )?;

        Ok(audit_results
            .into_iter()
            .filter_map(|audit_result| {
                let sector_index = audit_result.sector_index;
                let solution_candidates = match audit_result.solution_candidates {
                    Ok(solution_candidates) => solution_candidates,
                    Err(error) => {
                        return Some((sector_index, Err(FarmingError::LowLevelAuditing(error))));
                    }
                };

                if solution_candidates.is_empty() {
                    return None;
                }

                let sector_solutions = solution_candidates
                    .into_solutions(erasure_coding, |seed: &PosSeed| {
                        table_generator.create_proofs_parallel(seed)
                    })
                    .map_err(FarmingError::LowLevelProving);

                Some((sector_index, sector_solutions))
            })
            .collect())
    }
}

pub(super) struct FarmingOptions<NC, PlotAudit> {
    pub(super) farm_commitments: StdArc<FarmCommitments>,
    // TODO: Use `reward_address` in the future
    #[expect(
        dead_code,
        reason = "Reward address was removed from `Solution` and will need to be re-introduced later"
    )]
    pub(super) reward_address: Address,
    pub(super) node_client: NC,
    pub(super) plot_audit: PlotAudit,
    pub(super) pieces_in_sector: u16,
    pub(super) sectors_metadata: StdArc<AsyncRwLock<Box<[Option<SectorMetadataChecksummed>]>>>,
    pub(super) erasure_coding: ErasureCoding,
    pub(super) handlers: Arc<Handlers>,
    pub(super) slot_info_notifications: mpsc::Receiver<SlotInfo>,
    pub(super) thread_pool: ThreadPool,
    pub(super) global_mutex: Arc<AsyncMutex<()>>,
    pub(super) metrics: Option<Arc<SingleDiskFarmMetrics>>,
}

/// Starts farming process.
///
/// NOTE: Returned future is async, but does blocking operations and should be running in dedicated
/// thread.
pub(super) async fn farming<'a, PosTable, NC, Plot>(
    farming_options: FarmingOptions<NC, PlotAudit<Plot>>,
) -> Result<(), FarmingError>
where
    PosTable: Table,
    NC: NodeClient,
    Plot: ReadAtSync + 'a,
{
    let FarmingOptions {
        farm_commitments,
        // TODO: Use `reward_address` in the future
        reward_address: _,
        node_client,
        plot_audit,
        pieces_in_sector,
        sectors_metadata,
        erasure_coding,
        handlers,
        mut slot_info_notifications,
        thread_pool,
        global_mutex,
        metrics,
    } = farming_options;

    let farmer_app_info = node_client
        .farmer_app_info()
        .await
        .map_err(|error| FarmingError::FailedToGetFarmerInfo { error })?;

    let farming_timeout = farmer_app_info.farming_timeout;

    // TODO: Reuse global table generator (this comment is in many files)
    let table_generator = PosTable::generator();
    let span = Span::current();
    let farm_commitments_root = farm_commitments.farm_commitments_root();
    let replot_position_key = ReplotPositionKey::derive(&farm_commitments_root);

    let mut non_fatal_errors = 0;

    while let Some(slot_info) = slot_info_notifications.next().await {
        let slot = slot_info.slot;

        // Take mutex briefly to make sure farming is allowed right now
        global_mutex.lock().await;

        let mut problematic_sectors = Vec::new();
        let result = try {
            let start = Instant::now();
            // The read guard is held until proving ends, so taking the metadata of a sector before
            // it is written waits for audits and proving that may still read it
            let sectors_metadata = sectors_metadata.read().await;
            let sectors_count = u16::try_from(sectors_metadata.iter().flatten().count())
                .expect("There is metadata of at most `u16::MAX` sectors; qed");

            debug!(%slot, sector_count = %sectors_count, "Reading sectors");

            let audit_results = thread_pool
                .install(|| {
                    let _span_guard = span.enter();

                    plot_audit.audit(PlotAuditOptions::<PosTable> {
                        farm_commitments: &farm_commitments,
                        slot_info,
                        pieces_in_sector,
                        sectors_metadata: &sectors_metadata,
                        erasure_coding: &erasure_coding,
                        table_generator: &table_generator,
                    })
                })
                .map_err(FarmingError::LowLevelAuditing)?;

            let mut sectors_solutions = Vec::with_capacity(audit_results.len());
            for (sector_index, maybe_sector_solutions) in audit_results {
                let error = match maybe_sector_solutions {
                    Ok(sector_solutions) => {
                        sectors_solutions.push((sector_index, sector_solutions));
                        continue;
                    }
                    Err(error) => error,
                };

                // Only this sector is affected, replotting overwrites data that can't be read or is
                // corrupted
                warn!(
                    %slot,
                    %sector_index,
                    %error,
                    "Failed to audit, scheduling sector for replotting"
                );
                if let Some(sector_metadata) = sectors_metadata
                    .get(usize::from(sector_index))
                    .and_then(Option::as_ref)
                {
                    problematic_sectors.push((sector_index, sector_metadata.history_size));
                }
                if let Some(metrics) = &metrics {
                    metrics.note_farming_error(&error);
                }
                handlers
                    .farming_notification
                    .call_simple(&FarmingNotification::NonFatalError(StdArc::new(error)));
            }

            // Sectors due for replotting are no longer valid, their solutions would be rejected
            sectors_solutions.retain(|(sector_index, _sector_solutions)| {
                sectors_metadata
                    .get(usize::from(*sector_index))
                    .and_then(Option::as_ref)
                    .is_some_and(|sector_metadata| {
                        replot_position_key
                            .check_sector(
                                *sector_index,
                                sector_metadata.history_size,
                                slot_info.history_size,
                            )
                            .is_ok()
                    })
            });

            sectors_solutions.sort_by(|a, b| {
                let a_solution_distance =
                    a.1.best_solution_distance()
                        .unwrap_or(SolutionDistance::MAX);
                let b_solution_distance =
                    b.1.best_solution_distance()
                        .unwrap_or(SolutionDistance::MAX);

                a_solution_distance.cmp(&b_solution_distance)
            });

            {
                let time = start.elapsed();
                if let Some(metrics) = &metrics {
                    metrics.auditing_time.observe(time.as_secs_f64());
                }
                handlers
                    .farming_notification
                    .call_simple(&FarmingNotification::Auditing(AuditingDetails {
                        sectors_count,
                        time,
                    }));
            }

            // Take mutex and hold until proving end to make sure nothing else major happens at the
            // same time
            let _proving_guard = global_mutex.lock().await;

            'solutions_processing: for (sector_index, mut sector_solutions) in sectors_solutions {
                let mut start = Instant::now();
                while let Some(maybe_solution) = thread_pool.install(|| {
                    let _span_guard = span.enter();

                    sector_solutions.next()
                }) {
                    let solution = match maybe_solution {
                        Ok(solution) => solution,
                        Err(error) => {
                            if let Some(metrics) = &metrics {
                                metrics
                                    .observe_proving_time(&start.elapsed(), ProvingResult::Failed);
                            }
                            warn!(
                                %slot,
                                %sector_index,
                                %error,
                                "Failed to prove, scheduling sector for replotting"
                            );
                            // `PlotAudit` is a public trait, so a sector it returns may not be
                            // plotted
                            if let Some(sector_metadata) = sectors_metadata
                                .get(usize::from(sector_index))
                                .and_then(Option::as_ref)
                            {
                                problematic_sectors
                                    .push((sector_index, sector_metadata.history_size));
                            }
                            // Do not error completely as disk corruption or other reasons why
                            // proving might fail
                            start = Instant::now();
                            continue;
                        }
                    };

                    debug!(%slot, %sector_index, "Solution found");
                    trace!(?solution, "Solution found");

                    {
                        let time = start.elapsed();
                        if time >= farming_timeout {
                            if let Some(metrics) = &metrics {
                                metrics.observe_proving_time(&time, ProvingResult::Timeout);
                            }
                            handlers.farming_notification.call_simple(
                                &FarmingNotification::Proving(ProvingDetails {
                                    result: ProvingResult::Timeout,
                                    time,
                                }),
                            );
                            warn!(
                                %slot,
                                %sector_index,
                                "Proving for solution skipped due to farming time limit",
                            );

                            break 'solutions_processing;
                        }
                    }

                    let response = SolutionResponse {
                        slot_number: slot,
                        farm_commitments_root,
                        solution,
                    };

                    handlers.solution.call_simple(&response);

                    if let Err(error) = node_client.submit_solution_response(response).await {
                        let time = start.elapsed();
                        if let Some(metrics) = &metrics {
                            metrics.observe_proving_time(&time, ProvingResult::Rejected);
                        }
                        handlers
                            .farming_notification
                            .call_simple(&FarmingNotification::Proving(ProvingDetails {
                                result: ProvingResult::Rejected,
                                time,
                            }));
                        warn!(
                            %slot,
                            %sector_index,
                            %error,
                            "Failed to send solution to node, skipping further proving for this slot",
                        );
                        break 'solutions_processing;
                    }

                    let time = start.elapsed();
                    if let Some(metrics) = &metrics {
                        metrics.observe_proving_time(&time, ProvingResult::Success);
                    }
                    handlers
                        .farming_notification
                        .call_simple(&FarmingNotification::Proving(ProvingDetails {
                            result: ProvingResult::Success,
                            time,
                        }));
                    start = Instant::now();
                }
            }
        };

        if let Err(error) = result {
            if error.is_fatal() {
                return Err(error);
            }

            non_fatal_errors += 1;

            if non_fatal_errors >= NON_FATAL_ERROR_LIMIT {
                return Err(error);
            }

            warn!(
                %error,
                "Non-fatal farming error"
            );

            if let Some(metrics) = &metrics {
                metrics.note_farming_error(&error);
            }
            handlers
                .farming_notification
                .call_simple(&FarmingNotification::NonFatalError(StdArc::new(error)));
        } else {
            non_fatal_errors = 0;
        }

        // Failed proving doesn't fail farming of the slot, so this runs regardless of the result
        if !problematic_sectors.is_empty() {
            let mut sectors_metadata = sectors_metadata.write().await;
            for (sector_index, history_size) in problematic_sectors {
                // Invalidate metadata, so the sector is replotted. The sector may have been
                // replotted since it failed proving, but then at a different history size, since a
                // sector that is plotted and not invalidated is only replotted when it is not at
                // its latest replot point.
                if let Some(Some(sector_metadata)) =
                    sectors_metadata.get_mut(usize::from(sector_index))
                    && sector_metadata.history_size == history_size
                {
                    sector_metadata.invalidate();
                }
            }
        }
    }

    Ok(())
}
