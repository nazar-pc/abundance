//! Different ways to store which `r`s are present in a bucket, such that all targets of another `r`
//! can be checked quickly on a particular platform

#[cfg(any(target_arch = "x86_64", test))]
use crate::chiapos::constants::{PARAM_B, PARAM_C};
use crate::chiapos::constants::{PARAM_BC, PARAM_M};
use crate::chiapos::table::left_targets::LeftTargets;
use crate::chiapos::table::types::R;
#[cfg(any(target_arch = "x86_64", test))]
use cast_as::CastFrom;
#[cfg(any(target_arch = "x86_64", test))]
use core::simd::prelude::*;

const {
    // There is one bit for each `m` in the output of [`Presence::matching_ms()`]
    assert!(PARAM_M == u64::BITS.strict_cast::<u16>());
}

/// A set of `r`s present in a bucket
pub(in super::super) trait Presence {
    /// Nothing is present
    const EMPTY: Self;

    /// Add `r` and return whether it was already present before that.
    ///
    /// # Safety
    /// `r` must be in the range `0..PARAM_BC`
    unsafe fn add(&mut self, r: R) -> bool;

    /// Must be called after the last call to [`Self::add()`] and before the first call to
    /// [`Self::matching_ms()`]
    fn finish(&mut self);

    /// Bit `m` is set if the target of `r` with this `m` is present.
    ///
    /// Almost all targets are missing and those that are not are impossible to predict, so
    /// implementations have no branches here.
    ///
    /// # Safety
    /// `r` must be in the range `0..PARAM_BC`
    unsafe fn matching_ms(&self, left_targets: &LeftTargets, r: R) -> u64;
}

/// Works well everywhere: `1` for each `r` that is present, `0` for the rest
pub(in super::super) struct PresenceBytes([u8; const { usize::from(PARAM_BC) }]);

impl Presence for PresenceBytes {
    const EMPTY: Self = Self([0; _]);

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    unsafe fn add(&mut self, r: R) -> bool {
        // SAFETY: Guaranteed by function contract
        let presence = unsafe { self.0.get_unchecked_mut(usize::from(r)) };
        let was_present = *presence == 1;
        *presence = 1;

        was_present
    }

    #[inline(always)]
    fn finish(&mut self) {
        // Nothing to do here
    }

    /// A single chain of dependent operations is intentional, otherwise the compiler vectorizes it
    /// by moving targets out of SIMD registers and bytes into them one by one, which is slower
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    unsafe fn matching_ms(&self, left_targets: &LeftTargets, r: R) -> u64 {
        let mut ms = 0;

        for r_target in left_targets.calculate(r).into_iter().rev() {
            // SAFETY: Targets are always limited to `PARAM_BC`
            let presence = *unsafe { self.0.get_unchecked(usize::from(r_target)) };
            ms = (ms << 1) | u64::from(presence);
        }

        ms
    }
}

#[cfg(any(target_arch = "x86_64", test))]
const SIMD_FACTOR: usize = 8;
/// The first [`PARAM_M`] rows are repeated at the end
#[cfg(any(target_arch = "x86_64", test))]
const NUM_ROWS: usize = usize::from(PARAM_B) + usize::from(PARAM_M);

/// Needs SIMD with a different shift for each element to be fast: a row of [`PARAM_C`] bits for
/// each `r / PARAM_C`.
///
/// Targets of the same `r` are in adjacent rows (one for each `m`), so all of them can be loaded
/// without calculating targets and looking them up one by one. Rows are split into lower and higher
/// bits.
#[cfg(any(target_arch = "x86_64", test))]
pub(in super::super) struct PresenceRows([[u64; NUM_ROWS]; 2]);

#[cfg(any(target_arch = "x86_64", test))]
impl Presence for PresenceRows {
    const EMPTY: Self = Self([[0; _]; _]);

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    unsafe fn add(&mut self, r: R) -> bool {
        const BITS: u16 = u64::BITS.strict_cast::<u16>();

        let r = u16::from(r);
        let row_index = usize::from(r / PARAM_C);
        let bit_index = r % PARAM_C;

        // SAFETY: Guaranteed by function contract, the remainder is within two words
        let word = unsafe {
            self.0
                .get_unchecked_mut(usize::from(bit_index / BITS))
                .get_unchecked_mut(row_index)
        };
        let bit = 1 << (bit_index % BITS);
        let was_present = *word & bit != 0;
        *word |= bit;

        was_present
    }

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn finish(&mut self) {
        for words in &mut self.0 {
            words.copy_within(..usize::from(PARAM_M), usize::from(PARAM_B));
        }
    }

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    unsafe fn matching_ms(&self, left_targets: &LeftTargets, r: R) -> u64 {
        let first_row_index = usize::from(u16::from(r) / PARAM_C);
        // SAFETY: Guaranteed by function contract, there are [`PARAM_M`] more rows after `PARAM_B`
        let [low_words, high_words] = self.0.each_ref().map(|words| unsafe {
            words
                .get_unchecked(first_row_index..)
                .get_unchecked(..usize::from(PARAM_M))
        });

        let mut ms = 0;
        for (((bit_indices, low_words), high_words), index) in left_targets
            .calculate_d::<SIMD_FACTOR>(r)
            .zip(low_words.as_chunks::<SIMD_FACTOR>().0)
            .zip(high_words.as_chunks::<SIMD_FACTOR>().0)
            .zip(0_u32..)
        {
            let bit_indices = bit_indices.cast::<u64>();
            let words = bit_indices
                .simd_lt(Simd::splat(u64::from(u64::BITS)))
                .select(Simd::from_array(*low_words), Simd::from_array(*high_words));
            let bits =
                (words >> (bit_indices % Simd::splat(u64::from(u64::BITS)))) & Simd::splat(1);

            ms |= bits.simd_ne(Simd::splat(0)).to_bitmask()
                << (index * const { u64::cast_from(SIMD_FACTOR).strict_cast::<u32>() });
        }

        ms
    }
}
