//! Replot schedule of sectors.
//!
//! History is divided into global replot periods that grow by a factor of 4: the period with
//! `period_index` covers history sizes from `4^period_index` up to but not including
//! `4^(period_index + 1)`. Every sector index of a farm gets a pseudorandom position in every
//! period, a fraction in `[0, 1)`, and its replot point in the period is the history size
//! `4^(period_index + fraction)`, rounded down, so replot points of many sectors are spread evenly
//! over the period on a logarithmic scale. A sector is only valid if it was plotted at the replot
//! point of its index in the period of its history size. Once history reaches the next replot point
//! of the index, the sector stays valid for [`ReplotSchedule::grace_blocks`] beacon chain blocks,
//! in which it has to be replotted.
//!
//! At genesis history size is 1, but replot points of period 0 are 1, 2 or 3, so half of sector
//! indices would have nothing to plot. To allow plotting from genesis, a sector of any index can
//! also be plotted at history size 1. It stays valid until history reaches the first replot point
//! of its index above 1, plus the grace.
//!
//! The grace ends validity regardless of periods, so a sector index usually has at most two valid
//! sectors, the one at its latest replot point and, within the grace, the one at the replot point
//! before it. More than two are valid only if history crosses two or more replot points of the
//! index within one grace window and someone plotted the points in between, while an honest farmer
//! only plots the latest point. In late history that requires a point at the very end of one
//! period and the next one at the very start of the following period, both within one grace
//! window, which is negligible. In the earliest history periods are only a few to a few hundred
//! segments long, so history can cross replot points of an index in several consecutive periods
//! within one grace window. If all of them were plotted, the index has one more valid sector than
//! the number of points crossed until that grace window ends. How many points history crosses
//! depends on how fast it grows, which consensus doesn't limit.
//!
//! Positions are derived from the farm commitments root, the sector index, the period index and
//! the entropy of the period, which is the root of the super segment that includes
//! [`ReplotSchedule::entropy_segment_index()`], shortly before the period starts. They are keyed
//! hashes with a [`ReplotPositionKey`], which is derived from the farm commitments root the same
//! way as other keys derived from public values, so that the farmer hashes the remaining input of
//! every sector index, a single block, with one compression. The period index is part of the input
//! because several periods at the beginning of history share one entropy.
//!
//! A position is 32 bits, so a period has `2^32` possible replot points of each sector index. Once
//! history is past about 3 billion segments, neighbouring possible points are more than one
//! segment apart, so some history sizes can't be a replot point of any sector index and replots
//! happen at fewer distinct history sizes. Nothing becomes invalid or ambiguous, and history that
//! long is far beyond any realistic chain.

mod position;
#[cfg(test)]
mod tests;

use crate::block::BlockNumber;
use crate::replot_schedule::position::ReplotPosition;
use crate::sectors::SectorIndex;
use crate::segments::{HistorySize, SegmentIndex, SuperSegmentRoot};
use crate::solutions::FarmCommitmentsRoot;
use ab_blake3::{KEY_LEN, single_block_derive_key, single_block_keyed_hash};
use derive_more::Display;
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, Input, MaxEncodedLen, Output};
#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Error for [`ReplotSchedule::new()`]
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum ReplotScheduleError {
    /// Grace is zero blocks
    #[error("Grace must be at least one block")]
    ZeroGraceBlocks,
}

/// Index of a replot period: the period with `period_index` covers history sizes from
/// `4^period_index` up to but not including `4^(period_index + 1)`.
///
/// `u8` is enough: history size is a `u64`, so the last period that can start is 31, beginning at
/// history size `4^31 = 2^62`. Replot points of period 32 and later would not fit into `u64` and
/// are never reached.
#[derive(Debug, Display, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct ReplotPeriodIndex(u8);

impl From<ReplotPeriodIndex> for u8 {
    #[inline(always)]
    fn from(value: ReplotPeriodIndex) -> Self {
        value.0
    }
}

impl ReplotPeriodIndex {
    /// Index of the last period that can start, the one that contains the largest history size
    pub const LAST: Self = Self(31);

    /// Index of the period that contains `history_size`.
    ///
    /// This is the `period_index` for which `history_size` is at least `4^period_index` and below
    /// `4^(period_index + 1)`.
    #[inline]
    pub fn from_history_size(history_size: HistorySize) -> Self {
        Self(
            u8::try_from(history_size.as_non_zero_u64().ilog2() / 2)
                .expect("At most 31 for 64-bit history sizes; qed"),
        )
    }

    /// Index of the period after this one, `None` after [`Self::LAST`]
    #[inline(always)]
    pub const fn checked_next(self) -> Option<Self> {
        if let Some(index) = self.0.checked_add(1)
            && index <= Self::LAST.0
        {
            Some(Self(index))
        } else {
            None
        }
    }

    /// Index of the period before this one, `None` for period 0
    #[inline(always)]
    pub const fn checked_previous(self) -> Option<Self> {
        self.0.checked_sub(1).map(Self)
    }

    /// Whether this period has started at `history_size`, that is whether `history_size` is at
    /// least `4^period_index` for this `period_index`
    #[inline]
    pub fn has_started(self, history_size: HistorySize) -> bool {
        self <= Self::from_history_size(history_size)
    }
}

/// Entropy of a replot period.
///
/// The root of the super segment that includes [`ReplotSchedule::entropy_segment_index()`] of the
/// period.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
pub struct ReplotPeriodEntropy([u8; ReplotPeriodEntropy::SIZE]);

impl From<SuperSegmentRoot> for ReplotPeriodEntropy {
    #[inline(always)]
    fn from(value: SuperSegmentRoot) -> Self {
        Self(*value)
    }
}

impl ReplotPeriodEntropy {
    /// Size in bytes
    pub const SIZE: usize = SuperSegmentRoot::SIZE;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// Fields of [`ReplotSchedule`] in serialized form
#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplotScheduleFields {
    entropy_lookback: HistorySize,
    grace_blocks: BlockNumber,
}

/// Constants of the replot schedule.
///
/// The constructor checks them, and so do SCALE decoding and deserialization, so an instance always
/// holds a valid schedule.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct ReplotSchedule {
    /// Number of archived segments before the start of a replot period from which its entropy is
    /// taken.
    ///
    /// A replot period's entropy is the root of the super segment that includes the segment with
    /// index `period_start - 1 - entropy_lookback`, where `period_start` is the first history size
    /// of the period, so it is known at least `entropy_lookback` segments before the period
    /// starts. Periods that start too early for that use segment 0 instead, see
    /// [`ReplotSchedule::entropy_segment_index()`].
    pub mut(self) entropy_lookback: HistorySize,
    /// Number of beacon chain blocks, starting when history reaches the new replot point of a
    /// sector index, during which the sector plotted at its previous replot point remains valid.
    ///
    /// The grace doesn't start with a period: each sector index has its own replot point inside
    /// the period.
    ///
    /// A solution in the block with `block_number` is verified against the history size of the
    /// super segments included in blocks before it. If the super segment included in the block
    /// with `replot_point_block_number` is the one in which history reaches the next replot point,
    /// that block still sees the old history size and the block after it is the first block that
    /// sees the point reached. The sector then stays valid in blocks
    /// `replot_point_block_number + 1` to `replot_point_block_number + grace_blocks` inclusive. At
    /// least one.
    // TODO: A non-zero block number type would make the check in the constructor and the
    //  hand-written codecs unnecessary
    pub mut(self) grace_blocks: BlockNumber,
}

#[cfg(feature = "scale-codec")]
impl Encode for ReplotSchedule {
    #[inline]
    fn size_hint(&self) -> usize {
        self.entropy_lookback.size_hint() + self.grace_blocks.size_hint()
    }

    #[inline]
    fn encode_to<O>(&self, dest: &mut O)
    where
        O: Output + ?Sized,
    {
        self.entropy_lookback.encode_to(dest);
        self.grace_blocks.encode_to(dest);
    }
}

#[cfg(feature = "scale-codec")]
impl Decode for ReplotSchedule {
    fn decode<I>(input: &mut I) -> Result<Self, parity_scale_codec::Error>
    where
        I: Input,
    {
        let entropy_lookback = Decode::decode(input)
            .map_err(|error| error.chain("Could not decode `ReplotSchedule::entropy_lookback`"))?;
        let grace_blocks = Decode::decode(input)
            .map_err(|error| error.chain("Could not decode `ReplotSchedule::grace_blocks`"))?;

        Self::new(entropy_lookback, grace_blocks)
            .map_err(|_error| "Invalid `ReplotSchedule`".into())
    }
}

#[cfg(feature = "scale-codec")]
impl MaxEncodedLen for ReplotSchedule {
    #[inline]
    fn max_encoded_len() -> usize {
        HistorySize::max_encoded_len() + BlockNumber::max_encoded_len()
    }
}

#[cfg(feature = "serde")]
impl Serialize for ReplotSchedule {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        ReplotScheduleFields {
            entropy_lookback: self.entropy_lookback,
            grace_blocks: self.grace_blocks,
        }
        .serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ReplotSchedule {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let ReplotScheduleFields {
            entropy_lookback,
            grace_blocks,
        } = ReplotScheduleFields::deserialize(deserializer)?;

        Self::new(entropy_lookback, grace_blocks).map_err(serde::de::Error::custom)
    }
}

impl ReplotSchedule {
    /// Create a new instance, see the fields for the constraints
    #[inline]
    pub const fn new(
        entropy_lookback: HistorySize,
        grace_blocks: BlockNumber,
    ) -> Result<Self, ReplotScheduleError> {
        if u64::from(grace_blocks) == 0 {
            return Err(ReplotScheduleError::ZeroGraceBlocks);
        }

        Ok(Self {
            entropy_lookback,
            grace_blocks,
        })
    }

    /// Index of the segment whose super segment root is the entropy of the period with
    /// `period_index`.
    ///
    /// It is `period_start - 1 - entropy_lookback`, where `period_start` is `4^period_index`, the
    /// first history size of the period, clamped to segment 0. Periods that start at history size
    /// `entropy_lookback + 1` or earlier therefore all use the root of the super segment that
    /// includes segment 0.
    #[inline]
    pub fn entropy_segment_index(&self, period_index: ReplotPeriodIndex) -> SegmentIndex {
        let period_start = 4u64
            .checked_pow(u32::from(u8::from(period_index)))
            .expect("Period index is at most 31, so 4^period_index is at most 2^62; qed");
        // Clamped to segment 0 for periods that start too early
        let segment_index = period_start
            .saturating_sub(self.entropy_lookback.as_non_zero_u64().get())
            .saturating_sub(1);

        SegmentIndex::from(segment_index)
    }
}

/// Error for [`ReplotPositionKey::check_sector()`] and
/// [`ReplotPositionKey::next_replot_point()`]
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum SectorValidityError {
    /// History size of the sector is above the current history size
    #[error(
        "History size {} is above current history size {}",
        history_size.as_non_zero_u64(),
        current_history_size.as_non_zero_u64()
    )]
    FutureHistorySize {
        /// History size of the sector
        history_size: HistorySize,
        /// Current history size
        current_history_size: HistorySize,
    },
    /// Entropy of a period that is needed is missing
    #[error("Entropy of replot period {period_index} is missing")]
    MissingPeriodEntropy {
        /// Index of the period whose entropy is missing
        period_index: ReplotPeriodIndex,
    },
    /// History size of the sector is not the replot point of its index in its period
    #[error(
        "History size {} is not a replot point of the sector index",
        history_size.as_non_zero_u64()
    )]
    NotAtReplotPoint {
        /// History size of the sector
        history_size: HistorySize,
    },
    /// History reached the next replot point of the sector index, but the number of the block that
    /// includes the super segment in which history reached it is missing
    #[error(
        "Number of the block that includes the super segment in which history reached next replot \
        point {} is missing",
        next_point.as_non_zero_u64()
    )]
    MissingReplotPointBlockNumber {
        /// Next replot point
        next_point: HistorySize,
    },
    /// Grace after history reached the next replot point of the sector index ended
    #[error("Grace ended with block {last_grace_block}, block number is {block_number}")]
    GraceEnded {
        /// Number of the last block of the grace
        last_grace_block: BlockNumber,
        /// Block number
        block_number: BlockNumber,
    },
}

/// Key of the hash of replot point positions of a farm.
///
/// Derived from the farm commitments root, so it is computed once per farm and every position is
/// then a single compression.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct ReplotPositionKey([u8; KEY_LEN]);

impl ReplotPositionKey {
    /// Context of the key derivation
    const CONTEXT: &'static str = "abundance 2026-12-15 replot position";

    /// Derive the key of the farm with `farm_commitments_root`
    #[inline]
    pub fn derive(farm_commitments_root: &FarmCommitmentsRoot) -> Self {
        Self(
            single_block_derive_key(Self::CONTEXT, farm_commitments_root.as_bytes())
                .expect("Context and key material fit into a single block each; qed"),
        )
    }

    /// Position of `sector_index` in the period with `period_index` and `period_entropy`.
    ///
    /// The keyed hash of the sector index, the period index and the period entropy, of which the
    /// first 4 bytes are the position as a little-endian number.
    #[inline]
    fn position(
        &self,
        sector_index: SectorIndex,
        period_index: ReplotPeriodIndex,
        period_entropy: &ReplotPeriodEntropy,
    ) -> ReplotPosition {
        let mut input = [0; SectorIndex::SIZE + size_of::<u8>() + ReplotPeriodEntropy::SIZE];
        input[..SectorIndex::SIZE].copy_from_slice(&sector_index.to_bytes());
        input[SectorIndex::SIZE] = u8::from(period_index);
        input[SectorIndex::SIZE + size_of::<u8>()..].copy_from_slice(period_entropy.as_bytes());

        let hash = single_block_keyed_hash(&self.0, &input)
            .expect("Less than a single block worth of bytes; qed");

        ReplotPosition::from_bytes(
            *hash
                .first_chunk::<{ ReplotPosition::SIZE }>()
                .expect("Shorter than the BLAKE3 output; qed"),
        )
    }

    /// Replot point of `sector_index` in the period with `period_index` and `period_entropy`
    #[inline]
    pub fn replot_point(
        &self,
        sector_index: SectorIndex,
        period_index: ReplotPeriodIndex,
        period_entropy: &ReplotPeriodEntropy,
    ) -> HistorySize {
        self.position(sector_index, period_index, period_entropy)
            .replot_point(period_index)
    }

    /// Next replot point of the sector with `sector_index` plotted at `history_size`.
    ///
    /// `history_size` must be the replot point of the index in its period or 1, see the module
    /// docs. The next replot point of a sector at its replot point is the replot point of the index
    /// in the next period, `None` if there is no next period. The next replot point of a sector at
    /// history size 1 whose replot point in period 0 is 2 or 3 is that point.
    ///
    /// `period_entropy` is the entropy of the period of `history_size`. `next_period_entropy` is
    /// the entropy of the period after it, needed only once that period has started at
    /// `current_history_size`, before that the next replot point is `None`, it isn't reached yet.
    /// At current history size 1 no entropy is needed and the next replot point is `None`, since
    /// replot points after history size 1 are above 1.
    ///
    /// Returns an error if `history_size` is above `current_history_size`, if it isn't a replot
    /// point of the index or 1, or if a needed entropy is missing.
    #[inline]
    pub fn next_replot_point(
        &self,
        sector_index: SectorIndex,
        history_size: HistorySize,
        current_history_size: HistorySize,
        period_entropy: Option<&ReplotPeriodEntropy>,
        next_period_entropy: Option<&ReplotPeriodEntropy>,
    ) -> Result<Option<HistorySize>, SectorValidityError> {
        if history_size > current_history_size {
            return Err(SectorValidityError::FutureHistorySize {
                history_size,
                current_history_size,
            });
        }

        if current_history_size == HistorySize::ONE {
            return Ok(None);
        }

        let period_index = ReplotPeriodIndex::from_history_size(history_size);
        let period_entropy =
            period_entropy.ok_or(SectorValidityError::MissingPeriodEntropy { period_index })?;
        let point = self.replot_point(sector_index, period_index, period_entropy);
        if point != history_size {
            return if history_size == HistorySize::ONE {
                // The replot point of the index in period 0 is 2 or 3
                Ok(Some(point))
            } else {
                Err(SectorValidityError::NotAtReplotPoint { history_size })
            };
        }

        let Some(next_period_index) = period_index.checked_next() else {
            return Ok(None);
        };
        if !next_period_index.has_started(current_history_size) {
            return Ok(None);
        }
        let next_period_entropy =
            next_period_entropy.ok_or(SectorValidityError::MissingPeriodEntropy {
                period_index: next_period_index,
            })?;

        Ok(Some(self.replot_point(
            sector_index,
            next_period_index,
            next_period_entropy,
        )))
    }

    /// Check validity of the sector with `sector_index` plotted at `history_size` in the beacon
    /// chain block with `block_number` and `current_history_size`.
    ///
    /// The sector must be at a replot point, see [`Self::next_replot_point()`] for that, for the
    /// errors and for `period_entropy` and `next_period_entropy`. Once history reaches its next
    /// replot point, it stays valid for the grace regardless of periods, also if history reaches
    /// further replot points of the index meanwhile, see the module docs.
    ///
    /// `replot_point_block_number` is the `target_beacon_chain_block_number` of the super segment
    /// that includes the segment before the next replot point, the super segment in which history
    /// reached it, see [`ReplotSchedule::grace_blocks`]. The grace covers the blocks after it up to
    /// and including `replot_point_block_number + grace_blocks`, without an end if that overflows.
    /// It is only needed once the next replot point is at or below `current_history_size` and
    /// ignored otherwise.
    #[expect(clippy::too_many_arguments, reason = "Inputs of the validity rule")]
    #[inline]
    pub fn check_sector(
        &self,
        replot_schedule: &ReplotSchedule,
        sector_index: SectorIndex,
        history_size: HistorySize,
        current_history_size: HistorySize,
        block_number: BlockNumber,
        period_entropy: Option<&ReplotPeriodEntropy>,
        next_period_entropy: Option<&ReplotPeriodEntropy>,
        replot_point_block_number: Option<BlockNumber>,
    ) -> Result<(), SectorValidityError> {
        let next_point = self.next_replot_point(
            sector_index,
            history_size,
            current_history_size,
            period_entropy,
            next_period_entropy,
        )?;

        if let Some(next_point) = next_point
            && current_history_size >= next_point
        {
            let replot_point_block_number = replot_point_block_number
                .ok_or(SectorValidityError::MissingReplotPointBlockNumber { next_point })?;
            if let Some(last_grace_block) =
                replot_point_block_number.checked_add(replot_schedule.grace_blocks)
                && block_number > last_grace_block
            {
                return Err(SectorValidityError::GraceEnded {
                    last_grace_block,
                    block_number,
                });
            }
        }

        Ok(())
    }

    /// The latest replot point of `sector_index` at or below `current_history_size`.
    ///
    /// This is the history size a sector is plotted at, whether the index is new, due for
    /// replotting or missed its grace. A sector at this history size is valid, and its next replot
    /// point is above `current_history_size`, while a sector at any other history size is not
    /// valid or history reached its next replot point. It is the replot point in the period of
    /// `current_history_size` if that is not above `current_history_size`, otherwise the one in
    /// the previous period with `previous_period_entropy`, or history size 1 in period 0.
    ///
    /// Returns `None` if a needed entropy is missing. At current history size 1 no entropy is
    /// needed.
    #[inline]
    pub fn latest_replot_point(
        &self,
        sector_index: SectorIndex,
        current_history_size: HistorySize,
        current_period_entropy: Option<&ReplotPeriodEntropy>,
        previous_period_entropy: Option<&ReplotPeriodEntropy>,
    ) -> Option<HistorySize> {
        if current_history_size == HistorySize::ONE {
            return Some(HistorySize::ONE);
        }

        let current_period_index = ReplotPeriodIndex::from_history_size(current_history_size);
        let point = self.replot_point(sector_index, current_period_index, current_period_entropy?);
        if point <= current_history_size {
            return Some(point);
        }

        let Some(previous_period_index) = current_period_index.checked_previous() else {
            return Some(HistorySize::ONE);
        };

        Some(self.replot_point(
            sector_index,
            previous_period_index,
            previous_period_entropy?,
        ))
    }
}
