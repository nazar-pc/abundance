use crate::block::BlockNumber;
use crate::replot_schedule::position::ReplotPosition;
use crate::replot_schedule::{
    ReplotPeriodEntropy, ReplotPeriodIndex, ReplotPositionKey, ReplotSchedule, ReplotScheduleError,
};
use crate::sectors::SectorIndex;
use crate::segments::{HistorySize, SegmentIndex};
use crate::solutions::ShardCommitmentHash;
use core::num::NonZeroU64;

const FARM_COMMITMENTS_ROOT: ShardCommitmentHash = ShardCommitmentHash::new([1; _]);
const PERIOD_ENTROPY: ReplotPeriodEntropy = ReplotPeriodEntropy::new([2; _]);

fn history_size(history_size: u64) -> HistorySize {
    HistorySize::new(NonZeroU64::new(history_size).unwrap())
}

fn replot_schedule(grace_blocks: u64) -> ReplotSchedule {
    ReplotSchedule::new(history_size(64), BlockNumber::from(grace_blocks)).unwrap()
}

/// Index of the period that starts at history size `4^index`
fn period_index(index: u8) -> ReplotPeriodIndex {
    ReplotPeriodIndex::from_history_size(history_size(4u64.pow(u32::from(index))))
}

#[test]
fn replot_schedule_new() {
    for grace_blocks in [1, 360] {
        let replot_schedule = replot_schedule(grace_blocks);
        assert_eq!(replot_schedule.entropy_lookback, history_size(64));
        assert_eq!(
            replot_schedule.grace_blocks,
            BlockNumber::from(grace_blocks)
        );
    }

    assert_eq!(
        ReplotSchedule::new(history_size(64), BlockNumber::ZERO),
        Err(ReplotScheduleError::ZeroGraceBlocks)
    );
}

#[cfg(feature = "scale-codec")]
#[test]
fn replot_schedule_scale_codec() {
    use parity_scale_codec::{Decode, Encode, MaxEncodedLen};

    let replot_schedule = replot_schedule(10);
    let encoded = replot_schedule.encode();
    assert_eq!(encoded.len(), ReplotSchedule::max_encoded_len());
    assert_eq!(
        ReplotSchedule::decode(&mut encoded.as_slice()),
        Ok(replot_schedule)
    );

    // Zero grace is rejected
    let encoded = (history_size(64), BlockNumber::ZERO).encode();
    ReplotSchedule::decode(&mut encoded.as_slice()).unwrap_err();
}

#[cfg(feature = "serde")]
#[test]
fn replot_schedule_serde() {
    let replot_schedule = replot_schedule(10);
    let json = serde_json::to_string(&replot_schedule).unwrap();
    assert_eq!(
        serde_json::from_str::<ReplotSchedule>(&json).unwrap(),
        replot_schedule
    );

    // History sizes are serialized as segment indices, so this is a lookback of 64
    assert_eq!(
        serde_json::from_str::<ReplotSchedule>(r#"{"entropyLookback":63,"graceBlocks":10}"#)
            .unwrap(),
        replot_schedule
    );

    // Zero grace is rejected
    serde_json::from_str::<ReplotSchedule>(r#"{"entropyLookback":63,"graceBlocks":0}"#)
        .unwrap_err();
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
fn entropy_segment_index() {
    let replot_schedule = replot_schedule(10);

    // Periods 0 to 3 start at history sizes 1 to 64, at most the lookback plus one
    for (index, segment_index) in [
        (0, 0),
        (1, 0),
        (2, 0),
        (3, 0),
        (4, 191),
        (31, 4u64.pow(31) - 65),
    ] {
        assert_eq!(
            replot_schedule.entropy_segment_index(period_index(index)),
            SegmentIndex::from(segment_index),
            "Period index {index}"
        );
    }

    // A smaller lookback
    let replot_schedule = ReplotSchedule::new(history_size(4), BlockNumber::from(10)).unwrap();
    for (index, segment_index) in [(1, 0), (2, 11), (3, 59)] {
        assert_eq!(
            replot_schedule.entropy_segment_index(period_index(index)),
            SegmentIndex::from(segment_index),
            "Period index {index}"
        );
    }
}

#[test]
fn replot_position_key() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    let key =
        ab_blake3::const_derive_key(ReplotPositionKey::CONTEXT, FARM_COMMITMENTS_ROOT.as_bytes());

    let sector_index = SectorIndex::from(0x0102);
    let period_index = period_index(5);

    // Independent computation of the position
    let mut input = [0; 35];
    input[..2].copy_from_slice(&[0x02, 0x01]);
    input[2] = 5;
    input[3..].copy_from_slice(PERIOD_ENTROPY.as_bytes());
    let hash = ab_blake3::const_keyed_hash(&key, &input);
    let position = ReplotPosition::from_bytes(hash[..4].try_into().unwrap());

    let replot_point =
        replot_position_key.replot_point(sector_index, period_index, &PERIOD_ENTROPY);
    assert_eq!(replot_point, position.replot_point(period_index));
    // Known answer
    assert_eq!(replot_point, history_size(1404));
    assert_eq!(
        ReplotPeriodIndex::from_history_size(replot_point),
        period_index
    );

    // Every input changes the point
    for (description, other_replot_point) in [
        (
            "Farm commitments root",
            ReplotPositionKey::derive(&ShardCommitmentHash::new([3; _])).replot_point(
                sector_index,
                period_index,
                &PERIOD_ENTROPY,
            ),
        ),
        (
            "Sector index",
            replot_position_key.replot_point(
                SectorIndex::from(0x0103),
                period_index,
                &PERIOD_ENTROPY,
            ),
        ),
        (
            "Period entropy",
            replot_position_key.replot_point(
                sector_index,
                period_index,
                &ReplotPeriodEntropy::new([4; _]),
            ),
        ),
    ] {
        assert_ne!(other_replot_point, replot_point, "{description}");
    }
    // The period index changes the position, not only the period, since several periods at the
    // beginning of history share one entropy
    assert_ne!(
        replot_position_key.position(
            sector_index,
            period_index.checked_previous().unwrap(),
            &PERIOD_ENTROPY
        ),
        position,
        "Period index"
    );
}
