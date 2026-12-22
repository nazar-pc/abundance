use crate::replot_schedule::position::ReplotPosition;
use crate::replot_schedule::{ReplotPeriodIndex, ReplotPositionKey, SectorValidityError};
use crate::sectors::SectorIndex;
use crate::segments::HistorySize;
use crate::solutions::FarmCommitmentsRoot;
use core::num::NonZeroU64;

const FARM_COMMITMENTS_ROOT: FarmCommitmentsRoot = FarmCommitmentsRoot::new([1; _]);

fn history_size(history_size: u64) -> HistorySize {
    HistorySize::new(NonZeroU64::new(history_size).unwrap())
}

/// Index of the period that starts at `4^index`
fn period_index(index: u8) -> ReplotPeriodIndex {
    ReplotPeriodIndex::from_history_size(history_size(4u64.pow(u32::from(index))))
}

fn replot_point(
    replot_position_key: &ReplotPositionKey,
    sector_index: SectorIndex,
    index: u8,
) -> HistorySize {
    replot_position_key.replot_point(sector_index, period_index(index))
}

/// The first sector index for which `predicate` holds
fn find_sector_index<Predicate>(predicate: Predicate) -> SectorIndex
where
    Predicate: Fn(SectorIndex) -> bool,
{
    (0..=u16::MAX)
        .map(SectorIndex::from)
        .find(|&sector_index| predicate(sector_index))
        .unwrap()
}

#[test]
fn period_indices() {
    for (history_size_value, index) in [
        (1, 0),
        (3, 0),
        (4, 1),
        (15, 1),
        (16, 2),
        (63, 2),
        (64, 3),
        (4u64.pow(31) - 1, 30),
        (4u64.pow(31), 31),
        (u64::MAX, 31),
    ] {
        assert_eq!(
            u8::from(ReplotPeriodIndex::from_history_size(history_size(
                history_size_value
            ))),
            index,
            "History size {history_size_value}"
        );
    }

    assert_eq!(u8::from(ReplotPeriodIndex::LAST), 31);
    assert_eq!(
        period_index(30).checked_next(),
        Some(ReplotPeriodIndex::LAST)
    );
    assert_eq!(ReplotPeriodIndex::LAST.checked_next(), None);
    assert_eq!(period_index(0).checked_previous(), None);
    assert_eq!(period_index(2).checked_previous(), Some(period_index(1)));
}

#[test]
fn replot_position_key() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    let key =
        ab_blake3::const_derive_key(ReplotPositionKey::CONTEXT, FARM_COMMITMENTS_ROOT.as_bytes());

    let sector_index = SectorIndex::from(0x0102);
    let period_index = period_index(5);

    // Independent computation of the position
    let input = [0x02, 0x01, 5];
    let hash = ab_blake3::const_keyed_hash(&key, &input);
    let position = ReplotPosition::from_bytes(hash[..4].try_into().unwrap());

    let replot_point = replot_position_key.replot_point(sector_index, period_index);
    assert_eq!(replot_point, position.replot_point(period_index));
    // Known answer
    assert_eq!(replot_point, history_size(2490));
    assert_eq!(
        ReplotPeriodIndex::from_history_size(replot_point),
        period_index
    );

    // Every input changes the point
    for (description, other_replot_point) in [
        (
            "Farm commitments root",
            ReplotPositionKey::derive(&FarmCommitmentsRoot::new([3; _]))
                .replot_point(sector_index, period_index),
        ),
        (
            "Sector index",
            replot_position_key.replot_point(SectorIndex::from(0x0103), period_index),
        ),
    ] {
        assert_ne!(other_replot_point, replot_point, "{description}");
    }
    // The period index changes the position, not only the period
    assert_ne!(
        replot_position_key.position(sector_index, period_index.checked_previous().unwrap()),
        position,
        "Period index"
    );
}

#[test]
fn genesis_history_size() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);

    // At current history size 1 every sector index is valid at history size 1
    for sector_index in (0..16).map(SectorIndex::from) {
        assert_eq!(
            replot_position_key.check_sector(sector_index, HistorySize::ONE, HistorySize::ONE),
            Ok(()),
            "Sector index {sector_index}"
        );
    }

    // If the replot point in period 0 is above 1, history size 1 stays valid until it is reached
    let sector_index = find_sector_index(|sector_index| {
        replot_point(&replot_position_key, sector_index, 0) == history_size(3)
    });
    assert_eq!(
        replot_position_key.check_sector(sector_index, HistorySize::ONE, history_size(2)),
        Ok(())
    );
    assert_eq!(
        replot_position_key.check_sector(sector_index, HistorySize::ONE, history_size(3)),
        Err(SectorValidityError {
            history_size: HistorySize::ONE,
            latest_replot_point: history_size(3),
        })
    );
}

#[test]
fn own_replot_point() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    // A point strictly inside period 3, so that its neighbors are in the same period
    let sector_index = find_sector_index(|sector_index| {
        let point = replot_point(&replot_position_key, sector_index, 3);
        point > history_size(64) && point < history_size(255)
    });
    let point = replot_point(&replot_position_key, sector_index, 3);
    let point_value = point.as_non_zero_u64().get();
    let current_history_size = history_size(point_value + 1);

    for history_size_value in [
        point_value - 1,
        point_value,
        point_value + 1,
        point_value + 2,
    ] {
        let expected = if history_size_value == point_value {
            Ok(())
        } else {
            Err(SectorValidityError {
                history_size: history_size(history_size_value),
                latest_replot_point: point,
            })
        };
        assert_eq!(
            replot_position_key.check_sector(
                sector_index,
                history_size(history_size_value),
                current_history_size,
            ),
            expected,
            "History size {history_size_value}"
        );
    }
}

#[test]
fn latest_replot_points() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    let current_history_size = history_size(100);

    for (description, sector_index, current_history_size, expected) in [
        (
            "Period 0",
            find_sector_index(|sector_index| {
                replot_point(&replot_position_key, sector_index, 0) == history_size(3)
            }),
            history_size(2),
            None,
        ),
        (
            "Current period",
            find_sector_index(|sector_index| {
                replot_point(&replot_position_key, sector_index, 3) <= current_history_size
            }),
            current_history_size,
            Some(3),
        ),
        (
            "Previous period",
            find_sector_index(|sector_index| {
                replot_point(&replot_position_key, sector_index, 3) > current_history_size
            }),
            current_history_size,
            Some(2),
        ),
    ] {
        let expected_point = expected.map_or(HistorySize::ONE, |index| {
            replot_point(&replot_position_key, sector_index, index)
        });
        assert_eq!(
            replot_position_key.latest_replot_point(sector_index, current_history_size),
            expected_point,
            "{description}"
        );
    }
}

#[test]
fn last_period() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    let sector_index = find_sector_index(|sector_index| {
        replot_point(&replot_position_key, sector_index, 31) > history_size(4u64.pow(31))
    });
    let previous_point = replot_point(&replot_position_key, sector_index, 30);
    let last_point = replot_point(&replot_position_key, sector_index, 31);

    // Before history reaches the point in the last period
    assert_eq!(
        replot_position_key.latest_replot_point(sector_index, history_size(4u64.pow(31))),
        previous_point
    );
    assert_eq!(
        replot_position_key.next_replot_point(sector_index, history_size(4u64.pow(31))),
        Some(last_point)
    );

    // There is no point after the one in the last period
    for current_history_size in [last_point, history_size(u64::MAX)] {
        assert_eq!(
            replot_position_key.latest_replot_point(sector_index, current_history_size),
            last_point
        );
        assert_eq!(
            replot_position_key.next_replot_point(sector_index, current_history_size),
            None
        );
    }
}

/// Exactly one history size is valid for a sector index at any current history size: history size
/// 1 or the largest replot point that history has reached, until history reaches the smallest
/// replot point above it
#[test]
#[cfg_attr(miri, ignore = "Hashes many replot points, which is slow under Miri")]
fn one_valid_history_size() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);

    for sector_index in (0..8).map(SectorIndex::from) {
        let points = (0..=4)
            .map(|index| replot_point(&replot_position_key, sector_index, index))
            .collect::<Vec<_>>();

        for current_history_size in (1..4u64.pow(4)).map(history_size) {
            let expected_point = points
                .iter()
                .copied()
                .filter(|&point| point <= current_history_size)
                .max()
                .unwrap_or(HistorySize::ONE);
            let expected_next_point = points
                .iter()
                .copied()
                .filter(|&point| point > current_history_size)
                .min();
            assert_eq!(
                replot_position_key.next_replot_point(sector_index, current_history_size),
                expected_next_point,
                "Sector index {sector_index}, current history size {current_history_size}"
            );

            for history_size in
                (1..=current_history_size.as_non_zero_u64().get() + 1).map(history_size)
            {
                assert_eq!(
                    replot_position_key
                        .check_sector(sector_index, history_size, current_history_size)
                        .is_ok(),
                    history_size == expected_point,
                    "Sector index {sector_index}, history size {history_size}, current history \
                    size {current_history_size}"
                );
            }
        }
    }
}
