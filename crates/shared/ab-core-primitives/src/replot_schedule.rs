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
//! At genesis history size is 1, but replot points of period 0 are 1, 2 or 3, so most sector
//! indices would have nothing to plot. To allow plotting from genesis, a sector of any index can
//! also be plotted at history size 1. It stays valid until history reaches the first replot point
//! of its index above 1, plus the grace.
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
use crate::solutions::ShardCommitmentHash;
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
    pub fn derive(farm_commitments_root: &ShardCommitmentHash) -> Self {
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
}
