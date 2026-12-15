use crate::replot_schedule::ReplotPeriodIndex;
use crate::replot_schedule::position::{
    FOUR_TO_THE_INVERSE_POWERS_OF_TWO, FRACTIONAL_BITS, POSITION_BITS, ReplotPosition,
    four_to_the_fraction,
};
use crate::segments::HistorySize;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use core::iter;
use core::num::NonZeroU64;
use num_bigint::BigUint;

/// Fractional bits of the high-precision reference
const REFERENCE_FRACTIONAL_BITS: u32 = 256;

fn history_size(history_size: u64) -> HistorySize {
    HistorySize::new(NonZeroU64::new(history_size).unwrap())
}

/// Index of the period that starts at history size `4^index`
fn period_index(index: u8) -> ReplotPeriodIndex {
    ReplotPeriodIndex::from_history_size(history_size(4u64.pow(u32::from(index))))
}

/// Factors `4^(2^-(index + 1))` with `fractional_bits` fractional bits, computed with big integers
fn reference_factors(fractional_bits: u32) -> Vec<BigUint> {
    let mut factors = vec![BigUint::from(2u8) << fractional_bits];
    while factors.len() < POSITION_BITS {
        let factor = (factors.last().unwrap() << fractional_bits).sqrt();
        factors.push(factor);
    }
    factors
}

/// Product of `factors` of the bits of `position` that are set, from the most significant one,
/// floored after each step
fn reference_mantissa(factors: &[BigUint], fractional_bits: u32, position: u32) -> BigUint {
    let mut mantissa = BigUint::from(1u8) << fractional_bits;
    for (factor, bit) in factors.iter().zip((0..POSITION_BITS).rev()) {
        if position & (1 << bit) != 0 {
            mantissa = (mantissa * factor) >> fractional_bits;
        }
    }
    mantissa
}

/// Positions with special bit patterns
fn special_positions() -> [u32; 6] {
    [0, 1 << 31, 1, u32::MAX, 0x1234_5678, 0x9abc_def0]
}

#[test]
fn factors() {
    assert_eq!(FOUR_TO_THE_INVERSE_POWERS_OF_TWO[0], 1 << 63);

    // Every next factor is exactly the integer square root of the previous one, shifted
    for (previous_factor, factor) in FOUR_TO_THE_INVERSE_POWERS_OF_TWO
        .iter()
        .zip(&FOUR_TO_THE_INVERSE_POWERS_OF_TWO[1..])
    {
        let shifted = BigUint::from(*previous_factor) << FRACTIONAL_BITS;
        let factor = BigUint::from(*factor);
        assert_eq!(factor, shifted.sqrt());
        assert!(&factor * &factor <= shifted);
        assert!((&factor + 1u8) * (&factor + 1u8) > shifted);
    }
}

#[test]
fn mantissa_exact() {
    let factors = reference_factors(FRACTIONAL_BITS);

    for position in special_positions() {
        assert_eq!(
            BigUint::from(four_to_the_fraction(position)),
            reference_mantissa(&factors, FRACTIONAL_BITS, position),
            "Position {position:#x}"
        );
    }

    assert_eq!(four_to_the_fraction(0), 1 << FRACTIONAL_BITS);
    assert_eq!(four_to_the_fraction(1 << 31), 2 << FRACTIONAL_BITS);
}

#[test]
#[cfg_attr(miri, ignore = "Big integer arithmetic is slow under Miri")]
fn mantissa_precision() {
    let reference_factors = reference_factors(REFERENCE_FRACTIONAL_BITS);
    let mut rng = ChaCha8Rng::from_seed(Default::default());

    for position in special_positions()
        .into_iter()
        .chain(iter::repeat_with(|| rng.next_u32()).take(2000))
    {
        let mantissa = BigUint::from(four_to_the_fraction(position))
            << (REFERENCE_FRACTIONAL_BITS - FRACTIONAL_BITS);
        let reference = reference_mantissa(&reference_factors, REFERENCE_FRACTIONAL_BITS, position);

        // Never above the reference and at most 2^7 units below it, the reference being at least
        // 1, a relative error of at most 2^-55
        assert!(mantissa <= reference, "Position {position:#x}");
        assert!(
            reference - mantissa
                <= BigUint::from(1u8 << 7) << (REFERENCE_FRACTIONAL_BITS - FRACTIONAL_BITS),
            "Position {position:#x}"
        );
    }
}

#[test]
fn replot_point() {
    for index in [0u8, 1, 2, 3, 10, 31] {
        let period_start = 4u64.pow(u32::from(index));
        let period_index = period_index(index);
        let expected = [
            (0, period_start),
            (1 << 31, 2 * period_start),
            (
                u32::MAX,
                if period_index == ReplotPeriodIndex::LAST {
                    // Unlike in the smaller periods checked here, the largest position is more than
                    // one history size below the end of the last period
                    18_446_744_067_755_462_558
                } else {
                    4 * period_start - 1
                },
            ),
        ];
        for (position, point) in expected {
            let replot_point =
                ReplotPosition::from_bytes(position.to_le_bytes()).replot_point(period_index);
            assert_eq!(
                replot_point,
                history_size(point),
                "Period index {period_index}, position {position:#x}"
            );
            assert_eq!(
                ReplotPeriodIndex::from_history_size(replot_point),
                period_index,
                "Period index {period_index}, position {position:#x}"
            );
        }
    }
}
