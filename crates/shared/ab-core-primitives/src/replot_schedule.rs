//! Replot schedule of sectors.
//!
//! History is divided into global replot periods that grow by a factor of 4: the period with
//! `period_index` covers history sizes from `4^period_index` up to but not including
//! `4^(period_index + 1)`. Every sector index of a farm gets a pseudorandom position in every
//! period, a fraction in `[0, 1)`, and its replot point in the period is the history size
//! `4^(period_index + fraction)`, rounded down, so replot points of many sectors are spread evenly
//! over the period on a logarithmic scale.
//!
//! A sector is valid only while it is at the latest replot point of its index at or below the
//! current history size, see [`ReplotPositionKey::latest_replot_point()`]. Once history reaches
//! the next replot point of the index, the sector is no longer valid and has to be replotted at
//! that point. So a farm has at most one valid sector per sector index.
//!
//! At genesis history size is 1, but replot points of period 0 are 1, 2 or 3, so half of sector
//! indices would have nothing to plot. To allow plotting from genesis, the latest replot point of
//! an index is history size 1 until history reaches the first replot point of the index above 1.
//!
//! Positions are derived from the farm commitments root, the sector index and the period index.
//! They are keyed hashes with a [`ReplotPositionKey`], which is derived from the farm commitments
//! root the same way as other keys derived from public values, so that the farmer hashes the
//! remaining input of every sector index, a single block, with one compression.
//!
//! A position is 32 bits, so a period has `2^32` possible replot points of each sector index. Once
//! history is past about 3 billion segments, neighbouring possible points are more than one
//! segment apart, so some history sizes can't be a replot point of any sector index and replots
//! happen at fewer distinct history sizes. Nothing becomes invalid or ambiguous, and history that
//! long is far beyond any realistic chain.

mod position;
#[cfg(test)]
mod tests;

use crate::replot_schedule::position::ReplotPosition;
use crate::sectors::SectorIndex;
use crate::segments::HistorySize;
use crate::solutions::FarmCommitmentsRoot;
use ab_blake3::{KEY_LEN, single_block_derive_key, single_block_keyed_hash};
use derive_more::Display;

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

/// Error for [`ReplotPositionKey::check_sector()`]
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
#[error(
    "History size {} is not the latest replot point {} of the sector index",
    history_size.as_non_zero_u64(),
    latest_replot_point.as_non_zero_u64()
)]
pub struct SectorValidityError {
    /// History size of the sector
    pub history_size: HistorySize,
    /// Latest replot point of the sector index at or below the current history size
    pub latest_replot_point: HistorySize,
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

    /// Position of `sector_index` in the period with `period_index`.
    ///
    /// The keyed hash of the sector index and the period index, of which the first 4 bytes are the
    /// position as a little-endian number.
    #[inline]
    fn position(
        &self,
        sector_index: SectorIndex,
        period_index: ReplotPeriodIndex,
    ) -> ReplotPosition {
        let mut input = [0; SectorIndex::SIZE + size_of::<u8>()];
        input[..SectorIndex::SIZE].copy_from_slice(&sector_index.to_bytes());
        input[SectorIndex::SIZE] = u8::from(period_index);

        let hash = single_block_keyed_hash(&self.0, &input)
            .expect("Less than a single block worth of bytes; qed");

        ReplotPosition::from_bytes(
            *hash
                .first_chunk::<{ ReplotPosition::SIZE }>()
                .expect("Shorter than the BLAKE3 output; qed"),
        )
    }

    /// Replot point of `sector_index` in the period with `period_index`
    #[inline]
    pub fn replot_point(
        &self,
        sector_index: SectorIndex,
        period_index: ReplotPeriodIndex,
    ) -> HistorySize {
        self.position(sector_index, period_index)
            .replot_point(period_index)
    }

    /// The latest replot point of `sector_index` at or below `current_history_size`.
    ///
    /// This is the only history size at which a sector of the index is valid, and the history
    /// size it is plotted at, whether the index is new or its sector is due for replotting. It is
    /// the replot point in the period of `current_history_size` if that is not above
    /// `current_history_size`, otherwise the one in the previous period, or history size 1 in
    /// period 0.
    #[inline]
    pub fn latest_replot_point(
        &self,
        sector_index: SectorIndex,
        current_history_size: HistorySize,
    ) -> HistorySize {
        let current_period_index = ReplotPeriodIndex::from_history_size(current_history_size);
        let point = self.replot_point(sector_index, current_period_index);
        if point <= current_history_size {
            return point;
        }

        match current_period_index.checked_previous() {
            Some(previous_period_index) => self.replot_point(sector_index, previous_period_index),
            None => HistorySize::ONE,
        }
    }

    /// The next replot point of `sector_index` above `current_history_size`, at which a sector at
    /// [`Self::latest_replot_point()`] stops being valid.
    ///
    /// It is the replot point in the period of `current_history_size` if that is above
    /// `current_history_size`, otherwise the one in the next period, `None` if there is no next
    /// period.
    #[inline]
    pub fn next_replot_point(
        &self,
        sector_index: SectorIndex,
        current_history_size: HistorySize,
    ) -> Option<HistorySize> {
        let current_period_index = ReplotPeriodIndex::from_history_size(current_history_size);
        let point = self.replot_point(sector_index, current_period_index);
        if point > current_history_size {
            return Some(point);
        }

        current_period_index
            .checked_next()
            .map(|next_period_index| self.replot_point(sector_index, next_period_index))
    }

    /// Check validity of the sector with `sector_index` plotted at `history_size` at
    /// `current_history_size`.
    ///
    /// The sector is valid if `history_size` is [`Self::latest_replot_point()`] of the index.
    #[inline]
    pub fn check_sector(
        &self,
        sector_index: SectorIndex,
        history_size: HistorySize,
        current_history_size: HistorySize,
    ) -> Result<(), SectorValidityError> {
        let latest_replot_point = self.latest_replot_point(sector_index, current_history_size);
        if history_size != latest_replot_point {
            return Err(SectorValidityError {
                history_size,
                latest_replot_point,
            });
        }

        Ok(())
    }
}
