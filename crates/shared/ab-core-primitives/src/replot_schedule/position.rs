//! Replot points from positions in fixed-point arithmetic.
//!
//! A position is a 32-bit number that stands for the fraction `position / 2^32` in `[0, 1)`. The
//! replot point of a position in the period with `period_index` is the history size
//! `4^(period_index + fraction)`, rounded down. Since
//! `4^(period_index + fraction) = 4^fraction * 4^period_index` and `4^fraction` is in `[1, 4)`, the
//! point is at least `4^period_index` and below `4^(period_index + 1)`, inside the period.
//!
//! `4^fraction` is computed as a fixed-point number with [`FRACTIONAL_BITS`] (62) fractional bits,
//! the mantissa: an integer in `[2^62, 2^64)` that stands for `mantissa / 2^62`. Bit `bit` of the
//! position, counted from the least significant one, stands for `2^(bit - 32)` of the fraction, so
//! `4^fraction` is the product of `4^(2^(bit - 32))` over the bits that are set. These 32 factors
//! are fixed-point numbers with 62 fractional bits as well, computed at compile time from their
//! definition, see [`FOUR_TO_THE_INVERSE_POWERS_OF_TWO`]. The product is taken in a fixed order
//! with a floor after each step, see [`four_to_the_fraction()`], so the result only depends on
//! integer operations and is exactly reproducible.
//!
//! Multiplying the mantissa by `4^period_index = 2^(2 * period_index)` and dividing by `2^62` is a
//! shift right by `62 - 2 * period_index` bits, which takes the floor. The period index is at most
//! 31, so the shift is never negative, and for period 31 the point is the mantissa itself, which
//! still fits into `u64`.
//!
//! Factors and products are only ever rounded down, so the mantissa is never above the exact
//! `4^fraction`, and its relative error is at most `2^-55`, which the tests check against a
//! reference computed with 256 fractional bits.

#[cfg(test)]
mod tests;

use crate::replot_schedule::ReplotPeriodIndex;
use crate::segments::HistorySize;
use core::num::NonZeroU64;

/// Number of fractional bits of fixed-point numbers.
///
/// This is the largest precision at which values in `[1, 4)` fit into `u64` and a product of two
/// of them fits into `u128`.
const FRACTIONAL_BITS: u32 = 62;
/// Number of bits of a position
const POSITION_BITS: usize = 32;
/// Fixed-point factors `4^(2^-(index + 1))` with [`FRACTIONAL_BITS`] fractional bits.
///
/// The first one is `4^(1/2) = 2`, that is `2 * 2^62`, and every next one is the integer square
/// root of the previous one shifted left by 62 bits, the floor of the square root of the previous
/// factor in fixed point.
const FOUR_TO_THE_INVERSE_POWERS_OF_TWO: [u64; POSITION_BITS] = const {
    let mut factors = [0; POSITION_BITS];
    factors[0] = 2 << FRACTIONAL_BITS;

    let mut index = 1;
    while index < POSITION_BITS {
        let root = (u128::from(factors[index - 1]) << FRACTIONAL_BITS).isqrt();
        factors[index] = match u64::try_from(root) {
            Ok(root) => root,
            Err(_) => panic!("Square root of a number below 2^126 is below 2^63; qed"),
        };
        index += 1;
    }

    factors
};

// The product of all factors bounds the product of any subset of them taken in the same order with
// a floor after each step, because each factor is at least 1 and floors are monotonic, so this
// proves that every mantissa computed from them fits into `u64`
const {
    assert!(FOUR_TO_THE_INVERSE_POWERS_OF_TWO[0] == 2 << FRACTIONAL_BITS);

    let mut product = 1u128 << FRACTIONAL_BITS;
    let mut index = 0;
    while index < POSITION_BITS {
        let factor = FOUR_TO_THE_INVERSE_POWERS_OF_TWO[index];
        assert!(factor > 1 << FRACTIONAL_BITS, "Every factor is above 1");
        if index > 0 {
            assert!(
                factor < FOUR_TO_THE_INVERSE_POWERS_OF_TWO[index - 1],
                "Factors are strictly decreasing"
            );
        }
        product = (product * u128::from(factor)) >> FRACTIONAL_BITS;
        index += 1;
    }
    assert!(
        product < 1 << u64::BITS,
        "Product of all factors is below 4"
    );
}

/// `4^fraction` for `fraction = position / 2^32`, a fixed-point number in `[1, 4)` with
/// [`FRACTIONAL_BITS`] (62) fractional bits.
///
/// Bit `bit` of `position` stands for `2^(bit - 32)` of the fraction, so `4^fraction` is the
/// product of the factors `4^(2^(bit - 32))` of the bits that are set, which are
/// [`FOUR_TO_THE_INVERSE_POWERS_OF_TWO`] in order from the most significant bit.
///
/// The product starts at 1, that is `2^62`, and takes the factors of the bits that are set from
/// the most significant bit to the least significant one. Every step multiplies the product by the
/// factor as 128-bit integers and shifts the result right by 62 bits, which takes the floor. The
/// fixed order and the floor after each step make the result exactly reproducible, and its
/// relative error is at most `2^-55`.
#[inline]
fn four_to_the_fraction(position: u32) -> u64 {
    let mut mantissa = 1u64 << FRACTIONAL_BITS;
    for (factor, bit) in FOUR_TO_THE_INVERSE_POWERS_OF_TWO
        .into_iter()
        .zip((0..POSITION_BITS).rev())
    {
        if position & (1 << bit) != 0 {
            let product = u128::from(mantissa)
                .checked_mul(u128::from(factor))
                .expect("Product of two `u64` values fits into `u128`; qed");
            mantissa = u64::try_from(product >> FRACTIONAL_BITS)
                .expect("Product of factors is below 4, asserted at compile time; qed");
        }
    }

    mantissa
}

/// Position of a sector index in a replot period, see the module docs
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(super) struct ReplotPosition(u32);

impl ReplotPosition {
    /// Size in bytes
    pub(super) const SIZE: usize = size_of::<u32>();

    /// Create a position from its little-endian bytes
    #[inline(always)]
    pub(super) const fn from_bytes(bytes: [u8; Self::SIZE]) -> Self {
        Self(u32::from_le_bytes(bytes))
    }

    /// Replot point of this position in the period with `period_index`,
    /// `4^(period_index + fraction)`, rounded down
    #[inline]
    pub(super) fn replot_point(self, period_index: ReplotPeriodIndex) -> HistorySize {
        let mantissa = four_to_the_fraction(self.0);
        let shift = u32::from(u8::from(period_index))
            .checked_mul(2)
            .and_then(|period_bits| FRACTIONAL_BITS.checked_sub(period_bits))
            .expect("Period index is at most 31, there are 62 fractional bits; qed");
        // The mantissa multiplied by `4^period_index`, rounded down
        let point = mantissa >> shift;
        let point = HistorySize::new(
            NonZeroU64::new(point)
                .expect("Mantissa is at least 2^62, so the point is at least 4^period_index; qed"),
        );
        debug_assert_eq!(
            ReplotPeriodIndex::from_history_size(point),
            period_index,
            "Replot point is inside its period"
        );

        point
    }
}
