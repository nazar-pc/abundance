use crate::block::BlockNumber;
use crate::replot_schedule::position::ReplotPosition;
use crate::replot_schedule::{
    ReplotPeriodEntropy, ReplotPeriodIndex, ReplotPositionKey, ReplotSchedule, ReplotScheduleError,
    SectorValidityError,
};
use crate::sectors::SectorIndex;
use crate::segments::{HistorySize, SegmentIndex};
use crate::solutions::ShardCommitmentHash;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use core::iter;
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

/// Entropy of the period with `period_index` in validity tests
fn period_entropy(period_index: ReplotPeriodIndex) -> ReplotPeriodEntropy {
    ReplotPeriodEntropy::new([u8::from(period_index); _])
}

/// Entropy of the period of `history_size` and, if it has started at `current_history_size`,
/// entropy of the period after it
fn period_entropies(
    history_size: HistorySize,
    current_history_size: HistorySize,
) -> (ReplotPeriodEntropy, Option<ReplotPeriodEntropy>) {
    let period_index = ReplotPeriodIndex::from_history_size(history_size);
    let next_period_entropy = period_index
        .checked_next()
        .filter(|next_period_index| next_period_index.has_started(current_history_size))
        .map(period_entropy);

    (period_entropy(period_index), next_period_entropy)
}

/// Replot point of `sector_index` in the period with `index` and [`period_entropy()`]
fn replot_point(
    replot_position_key: &ReplotPositionKey,
    sector_index: SectorIndex,
    index: u8,
) -> HistorySize {
    let period_index = period_index(index);
    replot_position_key.replot_point(sector_index, period_index, &period_entropy(period_index))
}

/// [`ReplotPositionKey::next_replot_point()`] with the entropies of [`period_entropies()`]
fn next_replot_point(
    replot_position_key: &ReplotPositionKey,
    sector_index: SectorIndex,
    history_size: HistorySize,
    current_history_size: HistorySize,
) -> Result<Option<HistorySize>, SectorValidityError> {
    let (period_entropy, next_period_entropy) =
        period_entropies(history_size, current_history_size);
    replot_position_key.next_replot_point(
        sector_index,
        history_size,
        current_history_size,
        Some(&period_entropy),
        next_period_entropy.as_ref(),
    )
}

/// [`ReplotPositionKey::check_sector()`] with the entropies of [`period_entropies()`]
fn check(
    replot_position_key: &ReplotPositionKey,
    replot_schedule: &ReplotSchedule,
    sector_index: SectorIndex,
    history_size: HistorySize,
    current_history_size: HistorySize,
    block_number: BlockNumber,
    replot_point_block_number: Option<BlockNumber>,
) -> Result<(), SectorValidityError> {
    let (period_entropy, next_period_entropy) =
        period_entropies(history_size, current_history_size);
    replot_position_key.check_sector(
        replot_schedule,
        sector_index,
        history_size,
        current_history_size,
        block_number,
        Some(&period_entropy),
        next_period_entropy.as_ref(),
        replot_point_block_number,
    )
}

/// [`ReplotPositionKey::latest_replot_point()`] with the entropies of [`period_entropy()`]
fn latest_replot_point(
    replot_position_key: &ReplotPositionKey,
    sector_index: SectorIndex,
    current_history_size: HistorySize,
) -> Option<HistorySize> {
    let current_period_index = ReplotPeriodIndex::from_history_size(current_history_size);
    replot_position_key.latest_replot_point(
        sector_index,
        current_history_size,
        Some(&period_entropy(current_period_index)),
        current_period_index
            .checked_previous()
            .map(period_entropy)
            .as_ref(),
    )
}

/// The first sector index for which `predicate` is true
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

#[test]
fn period_has_started() {
    for (index, history_size_value, expected) in [
        (0, 1, true),
        (1, 3, false),
        (1, 4, true),
        (2, 15, false),
        (2, 16, true),
        (2, 1000, true),
        (31, 4u64.pow(31) - 1, false),
        (31, 4u64.pow(31), true),
    ] {
        assert_eq!(
            period_index(index).has_started(history_size(history_size_value)),
            expected,
            "Period index {index}, history size {history_size_value}"
        );
    }
}

#[test]
fn genesis_history_size() {
    let replot_schedule = replot_schedule(10);
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    let reached_block = BlockNumber::from(100);
    let last_grace_block = reached_block + replot_schedule.grace_blocks;
    let first_period_entropy = period_entropy(period_index(0));

    // At current history size 1 no entropy is needed
    assert_eq!(
        replot_position_key.next_replot_point(
            SectorIndex::ZERO,
            HistorySize::ONE,
            HistorySize::ONE,
            None,
            None
        ),
        Ok(None)
    );
    assert_eq!(
        replot_position_key.check_sector(
            &replot_schedule,
            SectorIndex::ZERO,
            HistorySize::ONE,
            HistorySize::ONE,
            BlockNumber::ONE,
            None,
            None,
            None,
        ),
        Ok(())
    );

    // If the replot point in period 0 is above 1, it is the next point, the sector stays valid
    // until it is reached, plus the grace, and the entropy of period 1 is never needed
    let sector_index = find_sector_index(|sector_index| {
        replot_point(&replot_position_key, sector_index, 0) == history_size(3)
    });
    for current_history_size in [2, 3, 4] {
        assert_eq!(
            replot_position_key.next_replot_point(
                sector_index,
                HistorySize::ONE,
                history_size(current_history_size),
                Some(&first_period_entropy),
                None
            ),
            Ok(Some(history_size(3))),
            "Current history size {current_history_size}"
        );
    }
    assert_eq!(
        check(
            &replot_position_key,
            &replot_schedule,
            sector_index,
            HistorySize::ONE,
            history_size(2),
            BlockNumber::MAX,
            None
        ),
        Ok(())
    );
    for current_history_size in [3, 4] {
        for (block_number, expected) in [
            (last_grace_block, Ok(())),
            (
                last_grace_block + BlockNumber::ONE,
                Err(SectorValidityError::GraceEnded {
                    last_grace_block,
                    block_number: last_grace_block + BlockNumber::ONE,
                }),
            ),
        ] {
            assert_eq!(
                check(
                    &replot_position_key,
                    &replot_schedule,
                    sector_index,
                    HistorySize::ONE,
                    history_size(current_history_size),
                    block_number,
                    Some(reached_block),
                ),
                expected,
                "Current history size {current_history_size}, block number {block_number}"
            );
        }
    }
    // The entropy of period 0 is needed to know the next point
    assert_eq!(
        replot_position_key.next_replot_point(
            sector_index,
            HistorySize::ONE,
            history_size(2),
            None,
            None
        ),
        Err(SectorValidityError::MissingPeriodEntropy {
            period_index: period_index(0)
        })
    );

    // Otherwise the sector is at its replot point in period 0 and the next point is the one in
    // period 1, whose entropy is needed once period 1 has started
    let sector_index = find_sector_index(|sector_index| {
        replot_point(&replot_position_key, sector_index, 0) == HistorySize::ONE
            && replot_point(&replot_position_key, sector_index, 1) > history_size(4)
    });
    assert_eq!(
        next_replot_point(
            &replot_position_key,
            sector_index,
            HistorySize::ONE,
            history_size(3)
        ),
        Ok(None)
    );
    assert_eq!(
        next_replot_point(
            &replot_position_key,
            sector_index,
            HistorySize::ONE,
            history_size(4)
        ),
        Ok(Some(replot_point(&replot_position_key, sector_index, 1)))
    );
    assert_eq!(
        replot_position_key.next_replot_point(
            sector_index,
            HistorySize::ONE,
            history_size(4),
            Some(&first_period_entropy),
            None
        ),
        Err(SectorValidityError::MissingPeriodEntropy {
            period_index: period_index(1)
        })
    );
}

#[test]
fn own_replot_point() {
    let replot_schedule = replot_schedule(10);
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    // A point strictly inside period 3, so that its neighbors are in the same period
    let sector_index = find_sector_index(|sector_index| {
        let point = replot_point(&replot_position_key, sector_index, 3);
        point > history_size(64) && point < history_size(255)
    });
    let point = replot_point(&replot_position_key, sector_index, 3)
        .as_non_zero_u64()
        .get();
    let current_history_size = history_size(point + 1);

    for (history_size_value, expected) in [
        (point, Ok(())),
        (
            point - 1,
            Err(SectorValidityError::NotAtReplotPoint {
                history_size: history_size(point - 1),
            }),
        ),
        (
            point + 1,
            Err(SectorValidityError::NotAtReplotPoint {
                history_size: history_size(point + 1),
            }),
        ),
        // A history size above the current one is rejected before anything else
        (
            point + 2,
            Err(SectorValidityError::FutureHistorySize {
                history_size: history_size(point + 2),
                current_history_size,
            }),
        ),
    ] {
        assert_eq!(
            check(
                &replot_position_key,
                &replot_schedule,
                sector_index,
                history_size(history_size_value),
                current_history_size,
                BlockNumber::ONE,
                None,
            ),
            expected,
            "History size {history_size_value}"
        );
    }
}

#[test]
fn grace() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);
    // Points strictly inside periods 3, 4 and 5
    let sector_index = find_sector_index(|sector_index| {
        [(3, 64, 255), (4, 256, 1023), (5, 1024, 4095)]
            .into_iter()
            .all(|(index, period_start, period_end)| {
                let point = replot_point(&replot_position_key, sector_index, index);
                point > history_size(period_start) && point < history_size(period_end)
            })
    });
    let [point, next_point, later_point] =
        [3, 4, 5].map(|index| replot_point(&replot_position_key, sector_index, index));
    // Number of the block that includes the super segment in which history reached the next point
    let reached_block = BlockNumber::from(100);
    let first_block = reached_block + BlockNumber::ONE;

    assert_eq!(
        next_replot_point(&replot_position_key, sector_index, point, later_point),
        Ok(Some(next_point))
    );

    for grace_blocks in [1, 10] {
        let replot_schedule = replot_schedule(grace_blocks);
        let last_grace_block = reached_block + BlockNumber::from(grace_blocks);

        // Before the next point the block number is ignored
        let before_next_point = history_size(next_point.as_non_zero_u64().get() - 1);
        assert_eq!(
            check(
                &replot_position_key,
                &replot_schedule,
                sector_index,
                point,
                before_next_point,
                BlockNumber::MAX,
                Some(reached_block),
            ),
            Ok(()),
            "Grace blocks {grace_blocks}"
        );

        // Valid from the first block that sees the next point reached to the last block of the
        // grace, invalid after it, regardless of how many further replot points history reached
        for current_history_size in [next_point, later_point, history_size(5000)] {
            for (block_number, expected) in [
                (first_block, Ok(())),
                (last_grace_block, Ok(())),
                (
                    last_grace_block + BlockNumber::ONE,
                    Err(SectorValidityError::GraceEnded {
                        last_grace_block,
                        block_number: last_grace_block + BlockNumber::ONE,
                    }),
                ),
            ] {
                assert_eq!(
                    check(
                        &replot_position_key,
                        &replot_schedule,
                        sector_index,
                        point,
                        current_history_size,
                        block_number,
                        Some(reached_block),
                    ),
                    expected,
                    "Grace blocks {grace_blocks}, current history size {current_history_size}, \
                    block number {block_number}"
                );
            }
        }
    }

    let replot_schedule = replot_schedule(10);
    let [period_entropy, next_period_entropy] =
        [3, 4].map(|index| period_entropy(period_index(index)));

    // The grace has no end if its last block would be beyond any block number
    assert_eq!(
        check(
            &replot_position_key,
            &replot_schedule,
            sector_index,
            point,
            next_point,
            BlockNumber::MAX,
            Some(BlockNumber::MAX - BlockNumber::ONE)
        ),
        Ok(())
    );

    assert_eq!(
        check(
            &replot_position_key,
            &replot_schedule,
            sector_index,
            point,
            next_point,
            first_block,
            None
        ),
        Err(SectorValidityError::MissingReplotPointBlockNumber { next_point })
    );

    // The entropy of the next period is ignored before that period has started and needed after
    for maybe_next_period_entropy in [Some(&next_period_entropy), None] {
        assert_eq!(
            replot_position_key.check_sector(
                &replot_schedule,
                sector_index,
                point,
                history_size(255),
                first_block,
                Some(&period_entropy),
                maybe_next_period_entropy,
                None,
            ),
            Ok(())
        );
    }
    assert_eq!(
        replot_position_key.check_sector(
            &replot_schedule,
            sector_index,
            point,
            history_size(256),
            first_block,
            Some(&period_entropy),
            None,
            None,
        ),
        Err(SectorValidityError::MissingPeriodEntropy {
            period_index: period_index(4)
        })
    );
    assert_eq!(
        replot_position_key.check_sector(
            &replot_schedule,
            sector_index,
            point,
            next_point,
            first_block,
            None,
            Some(&next_period_entropy),
            Some(reached_block),
        ),
        Err(SectorValidityError::MissingPeriodEntropy {
            period_index: period_index(3)
        })
    );
}

#[test]
fn latest_replot_points() {
    let replot_schedule = replot_schedule(10);
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);

    // No entropy is needed at current history size 1
    assert_eq!(
        replot_position_key.latest_replot_point(SectorIndex::ZERO, HistorySize::ONE, None, None),
        Some(HistorySize::ONE)
    );

    let current_history_size = history_size(100);
    for (description, sector_index, expected) in [
        (
            "Period 0",
            find_sector_index(|sector_index| {
                replot_point(&replot_position_key, sector_index, 0) == history_size(3)
            }),
            None,
        ),
        (
            "Current period",
            find_sector_index(|sector_index| {
                replot_point(&replot_position_key, sector_index, 3) <= current_history_size
            }),
            Some(3),
        ),
        (
            "Previous period",
            find_sector_index(|sector_index| {
                replot_point(&replot_position_key, sector_index, 3) > current_history_size
            }),
            Some(2),
        ),
    ] {
        let current_history_size = if expected.is_none() {
            history_size(2)
        } else {
            current_history_size
        };
        let expected_point = expected.map_or(HistorySize::ONE, |index| {
            replot_point(&replot_position_key, sector_index, index)
        });
        let point =
            latest_replot_point(&replot_position_key, sector_index, current_history_size).unwrap();
        assert_eq!(point, expected_point, "{description}");

        // It is a valid sector whose next point hasn't been reached, so no block number is needed
        assert_eq!(
            check(
                &replot_position_key,
                &replot_schedule,
                sector_index,
                point,
                current_history_size,
                BlockNumber::MAX,
                None,
            ),
            Ok(()),
            "{description}"
        );

        // A missing entropy
        assert_eq!(
            replot_position_key.latest_replot_point(sector_index, current_history_size, None, None),
            None,
            "{description}"
        );
    }
}

/// History hasn't reached the next replot point of a valid sector exactly when the sector is at the
/// latest replot point of its index
#[test]
#[cfg_attr(miri, ignore = "Hashes many replot points, which is slow under Miri")]
fn latest_replot_point_is_the_only_one_before_next() {
    let replot_position_key = ReplotPositionKey::derive(&FARM_COMMITMENTS_ROOT);

    for sector_index in (0..8).map(SectorIndex::from) {
        for current_history_size in (1..=300).map(history_size) {
            let latest_point =
                latest_replot_point(&replot_position_key, sector_index, current_history_size)
                    .unwrap();

            for history_size in (1..=current_history_size.as_non_zero_u64().get()).map(history_size)
            {
                let before_next_point = next_replot_point(
                    &replot_position_key,
                    sector_index,
                    history_size,
                    current_history_size,
                )
                .is_ok_and(|next_point| {
                    next_point.is_none_or(|next_point| next_point > current_history_size)
                });
                assert_eq!(
                    before_next_point,
                    history_size == latest_point,
                    "Sector index {sector_index}, history size {history_size}, current history \
                    size {current_history_size}"
                );
            }
        }
    }
}

/// The sector at the latest replot point of a sector index is always valid, a sector at an older
/// replot point is valid exactly in the blocks of the grace after history reached the replot point
/// after it, and no other sector is valid, also when the grace lasts beyond the next super segment,
/// while history grows in random jumps
#[test]
#[cfg_attr(miri, ignore = "Hashes many replot points, which is slow under Miri")]
fn sector_validity_over_time() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());

    for grace_blocks in [1, 10] {
        let replot_schedule = replot_schedule(grace_blocks);
        let grace_blocks = replot_schedule.grace_blocks;

        for _ in 0..4 {
            let mut farm_commitments_root = [0; ShardCommitmentHash::SIZE];
            rng.fill_bytes(&mut farm_commitments_root);
            let replot_position_key =
                ReplotPositionKey::derive(&ShardCommitmentHash::new(farm_commitments_root));

            // History size after each super segment and the number of the block that includes that
            // super segment, until history reaches period 7. That block still sees the previous
            // history size, blocks after it up to and including the block that includes the next
            // super segment see this one.
            let mut timeline = vec![(HistorySize::ONE, BlockNumber::ONE)];
            while timeline.last().unwrap().0 < history_size(4u64.pow(7)) {
                let (current_history_size, block_number) = *timeline.last().unwrap();
                let jump = 1 + rng.next_u64() % 300;
                let blocks = 1 + rng.next_u64() % 20;
                timeline.push((
                    history_size(current_history_size.as_non_zero_u64().get() + jump),
                    block_number + BlockNumber::from(blocks),
                ));
            }
            let reached_block = |point: HistorySize| {
                timeline
                    .iter()
                    .find(|(current_history_size, _)| *current_history_size >= point)
                    .map(|(_, block_number)| *block_number)
            };

            for sector_index in iter::repeat_with(|| {
                SectorIndex::from(u16::try_from(rng.next_u32() >> 16).unwrap())
            })
            .take(8)
            {
                // History size 1 and the replot points of periods 0 to 6, each with the replot
                // point after it, which is beyond history for the last one
                let mut points = vec![HistorySize::ONE];
                for index in 0..=6 {
                    let point = replot_point(&replot_position_key, sector_index, index);
                    if point > *points.last().unwrap() {
                        points.push(point);
                    }
                }
                let points_with_successors = points
                    .iter()
                    .copied()
                    .zip(points.iter().copied().skip(1).map(Some).chain([None]))
                    .collect::<Vec<_>>();

                // Every window is a history size and the blocks that see it, history sizes stay
                // below period 7
                for window in timeline.windows(2) {
                    let [
                        (current_history_size, included_block),
                        (_, next_included_block),
                    ] = window
                    else {
                        unreachable!();
                    };
                    // Points at or below the current history size and the last block of the grace
                    // after history reached the point after each of them, `None` for the latest
                    // one
                    let reached_points = points_with_successors
                        .iter()
                        .filter(|(point, _)| point <= current_history_size)
                        .map(|&(point, successor)| {
                            let last_grace_block = successor
                                .filter(|successor| successor <= current_history_size)
                                .map(|successor| reached_block(successor).unwrap() + grace_blocks);
                            (point, last_grace_block)
                        })
                        .collect::<Vec<_>>();
                    let latest_point = reached_points.last().unwrap().0;

                    // The first and the last block that see this history size, and both sides of
                    // the end of every grace that is among them
                    let mut block_numbers = vec![*included_block + BlockNumber::ONE];
                    for (_, last_grace_block) in &reached_points {
                        if let Some(last_grace_block) = *last_grace_block {
                            block_numbers
                                .extend([last_grace_block, last_grace_block + BlockNumber::ONE]);
                        }
                    }
                    block_numbers.push(*next_included_block);

                    for block_number in block_numbers {
                        if block_number <= *included_block || block_number > *next_included_block {
                            continue;
                        }

                        let valid_points = reached_points
                            .iter()
                            .map(|&(point, _)| point)
                            .filter(|&point| {
                                let replot_point_block_number = next_replot_point(
                                    &replot_position_key,
                                    sector_index,
                                    point,
                                    *current_history_size,
                                )
                                .unwrap()
                                .filter(|next_point| next_point <= current_history_size)
                                .and_then(reached_block);
                                check(
                                    &replot_position_key,
                                    &replot_schedule,
                                    sector_index,
                                    point,
                                    *current_history_size,
                                    block_number,
                                    replot_point_block_number,
                                )
                                .is_ok()
                            })
                            .collect::<Vec<_>>();
                        let expected_valid_points = reached_points
                            .iter()
                            .filter(|(_, last_grace_block)| {
                                last_grace_block
                                    .is_none_or(|last_grace_block| block_number <= last_grace_block)
                            })
                            .map(|&(point, _)| point)
                            .collect::<Vec<_>>();

                        let description = format!(
                            "Grace blocks {grace_blocks}, sector index {sector_index}, current \
                            history size {current_history_size}, block number {block_number}: \
                            {valid_points:?}"
                        );
                        assert_eq!(valid_points, expected_valid_points, "{description}");
                        assert_eq!(valid_points.last(), Some(&latest_point), "{description}");
                        assert_eq!(
                            latest_replot_point(
                                &replot_position_key,
                                sector_index,
                                *current_history_size
                            ),
                            Some(latest_point),
                            "{description}"
                        );
                    }
                }
            }
        }
    }
}
