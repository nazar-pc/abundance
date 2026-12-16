use crate::farm::{SectorExpirationDetails, SectorUpdate};
use crate::single_disk_farm::Handlers;
use crate::single_disk_farm::plotting::{PlottingState, SectorToPlot};
use ab_core_primitives::pieces::Record;
use ab_core_primitives::replot_schedule::{ReplotPeriodEntropy, ReplotPositionKey};
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::solutions::ShardCommitmentHash;
use ab_farmer_components::sector::{SectorMetadata, SectorMetadataChecksummed};
use event_listener_primitives::HandlerId;
use parking_lot::Mutex;
use std::num::NonZeroU64;
use std::sync::Arc;

/// History size in period 4, where the latest replot point of every sector index is in period 3
/// or 4, far above 1
const HISTORY_SIZE: u64 = 1000;

fn history_size(value: u64) -> HistorySize {
    HistorySize::new(NonZeroU64::new(value).unwrap())
}

fn replot_position_key() -> ReplotPositionKey {
    ReplotPositionKey::derive(&ShardCommitmentHash::new([1; ShardCommitmentHash::SIZE]))
}

fn current_period_entropy() -> ReplotPeriodEntropy {
    ReplotPeriodEntropy::new([4; ReplotPeriodEntropy::SIZE])
}

fn previous_period_entropy() -> ReplotPeriodEntropy {
    ReplotPeriodEntropy::new([3; ReplotPeriodEntropy::SIZE])
}

/// The latest replot point of `sector_index` at [`HISTORY_SIZE`]
fn target(sector_index: u16) -> HistorySize {
    replot_position_key()
        .latest_replot_point(
            SectorIndex::from(sector_index),
            history_size(HISTORY_SIZE),
            Some(&current_period_entropy()),
            Some(&previous_period_entropy()),
        )
        .unwrap()
}

fn plotted_sector(sector_index: u16, history_size: HistorySize) -> SectorMetadataChecksummed {
    SectorMetadataChecksummed::from(SectorMetadata {
        sector_index: SectorIndex::from(sector_index),
        pieces_in_sector: 1,
        s_bucket_sizes: Box::new([1; Record::NUM_S_BUCKETS]),
        history_size,
    })
}

/// Sectors at every kind of state:
/// * 0: plotted at the latest replot point
/// * 1 and 3: not plotted
/// * 2 and 5: plotted at history size 1, need replotting
/// * 4: plotted at a history size above [`HISTORY_SIZE`]
fn sectors_metadata() -> Vec<Option<SectorMetadataChecksummed>> {
    vec![
        Some(plotted_sector(0, target(0))),
        None,
        Some(plotted_sector(2, HistorySize::ONE)),
        None,
        Some(plotted_sector(4, history_size(HISTORY_SIZE + 1))),
        Some(plotted_sector(5, HistorySize::ONE)),
    ]
}

/// Collect indices of sectors that are reported as needing replotting
fn on_expired(handlers: &Handlers) -> (HandlerId, Arc<Mutex<Vec<SectorIndex>>>) {
    let expired = Arc::<Mutex<Vec<_>>>::default();
    let handler_id = handlers.sector_update.add(Arc::new({
        let expired = Arc::clone(&expired);

        move |(sector_index, sector_update)| {
            if let SectorUpdate::Expiration(SectorExpirationDetails::Expired) = sector_update {
                expired.lock().push(*sector_index);
            }
        }
    }));

    (handler_id, expired)
}

fn scan(
    plotting_state: &mut PlottingState<'_>,
    sectors_metadata: &[Option<SectorMetadataChecksummed>],
) {
    plotting_state.scan(
        history_size(HISTORY_SIZE),
        Some(&current_period_entropy()),
        Some(&previous_period_entropy()),
        sectors_metadata,
    );
}

/// Sectors that need replotting in the order they are replotted, invalidated sectors first
fn sectors_to_replot_with_invalidated(
    invalidated_sector_indices: &[u16],
    sector_indices: &[u16],
) -> Vec<SectorToPlot> {
    let mut sectors = invalidated_sector_indices
        .iter()
        .map(|&sector_index| (true, sector_index))
        .chain(
            sector_indices
                .iter()
                .map(|&sector_index| (false, sector_index)),
        )
        .collect::<Vec<_>>();
    sectors.sort_by_key(|&(invalidated, sector_index)| {
        (!invalidated, target(sector_index), sector_index)
    });
    let count = u16::try_from(sectors.len()).unwrap();

    sectors
        .into_iter()
        .zip(0_u16..)
        .map(|((invalidated, sector_index), position)| SectorToPlot {
            sector_index: SectorIndex::from(sector_index),
            target: target(sector_index),
            replotting: true,
            invalidated,
            progress: f32::from(position) / f32::from(count) * 100.0,
            last_queued: position + 1 == count,
        })
        .collect()
}

/// Sectors that need replotting in the order they are replotted
fn sectors_to_replot(sector_indices: &[u16]) -> Vec<SectorToPlot> {
    sectors_to_replot_with_invalidated(&[], sector_indices)
}

#[test]
fn scan_sectors() {
    let handlers = Handlers::default();
    let (_handler_id, expired) = on_expired(&handlers);
    let mut plotting_state = PlottingState::new(replot_position_key(), 6, &handlers, None);

    scan(&mut plotting_state, &sectors_metadata());

    assert_eq!(
        Vec::from(plotting_state.sectors_to_plot.clone()),
        vec![
            SectorToPlot {
                sector_index: SectorIndex::from(1),
                target: target(1),
                replotting: false,
                invalidated: false,
                progress: 1.0 / 6.0 * 100.0,
                last_queued: false,
            },
            SectorToPlot {
                sector_index: SectorIndex::from(3),
                target: target(3),
                replotting: false,
                invalidated: false,
                progress: 3.0 / 6.0 * 100.0,
                last_queued: true,
            },
        ]
    );
    assert_eq!(
        Vec::from(plotting_state.sectors_to_replot.clone()),
        sectors_to_replot(&[2, 5])
    );
    // Sectors that are not plotted are not reported as needing replotting
    assert_eq!(
        *expired.lock(),
        vec![SectorIndex::from(2), SectorIndex::from(5)]
    );
}

#[test]
fn next_sector() {
    let handlers = Handlers::default();
    let mut plotting_state = PlottingState::new(replot_position_key(), 6, &handlers, None);

    scan(&mut plotting_state, &sectors_metadata());

    let mut sector_indices = Vec::new();
    while let Some(sector_to_plot) = plotting_state.next_sector() {
        sector_indices.push(sector_to_plot.sector_index);
    }

    // Sectors that are not plotted first, then sectors that need replotting
    let mut expected_sector_indices = vec![SectorIndex::from(1), SectorIndex::from(3)];
    expected_sector_indices.extend(
        sectors_to_replot(&[2, 5])
            .into_iter()
            .map(|sector_to_plot| sector_to_plot.sector_index),
    );
    assert_eq!(sector_indices, expected_sector_indices);
    assert_eq!(plotting_state.sectors_in_flight.len(), 4);
}

#[test]
fn scan_skips_sectors_being_plotted() {
    let handlers = Handlers::default();
    let mut plotting_state = PlottingState::new(replot_position_key(), 6, &handlers, None);
    let sectors_metadata = sectors_metadata();

    scan(&mut plotting_state, &sectors_metadata);
    let first_sector_to_replot = sectors_to_replot(&[2, 5])[0].sector_index;
    while let Some(sector_to_plot) = plotting_state.next_sector() {
        if sector_to_plot.sector_index == first_sector_to_replot {
            break;
        }
    }

    // A new scan starts new lists without sectors that are being plotted
    scan(&mut plotting_state, &sectors_metadata);
    assert!(plotting_state.sectors_to_plot.is_empty());
    let second_sector_to_replot = sectors_to_replot(&[2, 5])[1].sector_index;
    assert_eq!(
        Vec::from(plotting_state.sectors_to_replot.clone()),
        sectors_to_replot(&[u16::from(second_sector_to_replot)])
    );
}

#[test]
fn scan_replots_invalidated_sectors() {
    let handlers = Handlers::default();
    let (_handler_id, expired) = on_expired(&handlers);
    let mut plotting_state = PlottingState::new(replot_position_key(), 6, &handlers, None);
    let mut sectors_metadata = sectors_metadata();

    // A sector at the latest replot point and a sector plotted with a node that was ahead are
    // replotted at the latest replot point once they are invalidated, before sectors that are due
    sectors_metadata[0].as_mut().unwrap().invalidate();
    sectors_metadata[4].as_mut().unwrap().invalidate();
    scan(&mut plotting_state, &sectors_metadata);

    assert_eq!(
        Vec::from(plotting_state.sectors_to_replot.clone()),
        sectors_to_replot_with_invalidated(&[0, 4], &[2, 5])
    );
    assert_eq!(
        *expired.lock(),
        vec![
            SectorIndex::from(0),
            SectorIndex::from(2),
            SectorIndex::from(4),
            SectorIndex::from(5)
        ]
    );
}

#[test]
fn scan_reports_once() {
    let handlers = Handlers::default();
    let (_handler_id, expired) = on_expired(&handlers);
    let mut plotting_state = PlottingState::new(replot_position_key(), 6, &handlers, None);
    let mut sectors_metadata = sectors_metadata();

    scan(&mut plotting_state, &sectors_metadata);
    scan(&mut plotting_state, &sectors_metadata);
    assert_eq!(
        *expired.lock(),
        vec![SectorIndex::from(2), SectorIndex::from(5)]
    );

    while let Some(sector_to_plot) = plotting_state.next_sector() {
        if sector_to_plot.sector_index == SectorIndex::from(2) {
            break;
        }
    }
    plotting_state.sector_plotted(SectorIndex::from(2));
    expired.lock().clear();

    // A sector that needs replotting once it is plotted is reported again
    sectors_metadata[2] = Some(plotted_sector(2, history_size(2)));
    scan(&mut plotting_state, &sectors_metadata);
    assert_eq!(*expired.lock(), vec![SectorIndex::from(2)]);
}

#[test]
fn scan_without_period_entropy() {
    let handlers = Handlers::default();
    let (_handler_id, expired) = on_expired(&handlers);
    let mut plotting_state = PlottingState::new(replot_position_key(), 6, &handlers, None);

    plotting_state.scan(
        history_size(HISTORY_SIZE),
        None,
        Some(&previous_period_entropy()),
        &sectors_metadata(),
    );

    // Nothing is plotted until the entropy is known
    assert!(plotting_state.sectors_to_plot.is_empty());
    assert!(plotting_state.sectors_to_replot.is_empty());
    assert!(expired.lock().is_empty());
}

#[test]
fn scan_at_history_size_one() {
    let handlers = Handlers::default();
    let (_handler_id, expired) = on_expired(&handlers);
    let mut plotting_state = PlottingState::new(replot_position_key(), 2, &handlers, None);

    // No entropy is needed at history size 1
    plotting_state.scan(
        HistorySize::ONE,
        None,
        None,
        &[Some(plotted_sector(0, HistorySize::ONE)), None],
    );

    assert_eq!(
        Vec::from(plotting_state.sectors_to_plot.clone()),
        vec![SectorToPlot {
            sector_index: SectorIndex::from(1),
            target: HistorySize::ONE,
            replotting: false,
            invalidated: false,
            progress: 50.0,
            last_queued: true,
        }]
    );
    assert!(plotting_state.sectors_to_replot.is_empty());
    assert!(expired.lock().is_empty());

    // An invalidated sector is replotted at history size 1 too
    let mut invalidated_sector = plotted_sector(0, HistorySize::ONE);
    invalidated_sector.invalidate();
    plotting_state.scan(
        HistorySize::ONE,
        None,
        None,
        &[Some(invalidated_sector), None],
    );

    assert_eq!(
        Vec::from(plotting_state.sectors_to_replot.clone()),
        vec![SectorToPlot {
            sector_index: SectorIndex::from(0),
            target: HistorySize::ONE,
            replotting: true,
            invalidated: true,
            progress: 0.0,
            last_queued: true,
        }]
    );
    assert_eq!(*expired.lock(), vec![SectorIndex::from(0)]);
}
