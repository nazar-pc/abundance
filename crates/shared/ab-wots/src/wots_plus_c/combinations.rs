//! Exact number of combinations of digits with a given sum, computed with integer arithmetic in
//! `const` context

#[cfg(test)]
mod tests;

use crate::Winternitz;

/// Number of 64-bit limbs of [`U512`]
const LIMBS: usize = 8;
/// Mask of the value of a limb
const LIMB_MASK: u128 = u128::from(u64::MAX);

/// Unsigned 512-bit integer, large enough for intermediate values of the number of combinations of
/// digits of message digests of at most 256 bits, which are below `2^384`.
///
/// Limbs are 64-bit values in little-endian order, stored in `u128` such that products and carries
/// of limbs don't need conversions.
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
pub(super) struct U512([u128; LIMBS]);

impl U512 {
    const ZERO: Self = Self([0; LIMBS]);
    const ONE: Self = Self([1, 0, 0, 0, 0, 0, 0, 0]);

    /// `self + other`, which must not overflow
    const fn add(self, other: Self) -> Self {
        let mut result = self.0;
        let mut result_limbs = result.as_mut_slice();
        let mut other_limbs = other.0.as_slice();
        let mut carry = 0;
        while let Some((limb, result_rest)) = result_limbs.split_first_mut()
            && let Some((&other_limb, other_rest)) = other_limbs.split_first()
        {
            let sum = *limb + other_limb + carry;
            *limb = sum & LIMB_MASK;
            carry = sum >> u64::BITS;
            result_limbs = result_rest;
            other_limbs = other_rest;
        }
        assert!(carry == 0, "Intermediate values are below `2^384`; qed");

        Self(result)
    }

    /// `self - other`, which must not underflow
    const fn sub(self, other: Self) -> Self {
        let mut result = self.0;
        let mut result_limbs = result.as_mut_slice();
        let mut other_limbs = other.0.as_slice();
        let mut borrow = 0;
        while let Some((limb, result_rest)) = result_limbs.split_first_mut()
            && let Some((&other_limb, other_rest)) = other_limbs.split_first()
        {
            // Adding `2^64` keeps the difference non-negative, the bit is gone unless borrowed
            let difference = (1 << u64::BITS) + *limb - other_limb - borrow;
            *limb = difference & LIMB_MASK;
            borrow = 1 - (difference >> u64::BITS);
            result_limbs = result_rest;
            other_limbs = other_rest;
        }
        assert!(
            borrow == 0,
            "Terms subtracted from the sum don't exceed terms added to it; qed"
        );

        Self(result)
    }

    /// `self * factor`, which must not overflow
    const fn mul(self, factor: u64) -> Self {
        let mut result = self.0;
        let mut limbs = result.as_mut_slice();
        let mut carry = 0;
        while let Some((limb, rest)) = limbs.split_first_mut() {
            let product = *limb * u128::from(factor) + carry;
            *limb = product & LIMB_MASK;
            carry = product >> u64::BITS;
            limbs = rest;
        }
        assert!(carry == 0, "Intermediate values are below `2^384`; qed");

        Self(result)
    }

    /// `self / divisor`, which must be exact
    const fn div_exact(self, divisor: u64) -> Self {
        let divisor = u128::from(divisor);
        let mut result = self.0;
        let mut limbs = result.as_mut_slice();
        let mut remainder = 0;
        while let Some((limb, rest)) = limbs.split_last_mut() {
            let dividend = (remainder << u64::BITS) | *limb;
            *limb = dividend / divisor;
            remainder = dividend % divisor;
            limbs = rest;
        }
        assert!(
            remainder == 0,
            "Only divides products of consecutive integers by one of their factors; qed"
        );

        Self(result)
    }

    /// Base 2 logarithm rounded down, `None` for zero
    pub(super) const fn ilog2(self) -> Option<u32> {
        let mut result = None;
        let mut limb_offset = 0;
        let mut limbs = self.0.as_slice();
        while let Some((&limb, rest)) = limbs.split_first() {
            if limb != 0 {
                result = Some(limb_offset + limb.ilog2());
            }
            limb_offset += u64::BITS;
            limbs = rest;
        }
        result
    }
}

/// Binomial coefficient `n` choose `k`
const fn binomial(n: u64, k: u64) -> U512 {
    let Some(complement) = n.checked_sub(k) else {
        return U512::ZERO;
    };
    let k = if k < complement { k } else { complement };

    // After `i` steps it is `n - k + i` choose `i`, so every division is exact
    let mut result = U512::ONE;
    let mut i = 1;
    while i <= k {
        result = result.mul(n - k + i).div_exact(i);
        i += 1;
    }
    result
}

/// Number of combinations of `digits` digits of [`Winternitz`] parameter `w` whose sum is `sum`.
///
/// Counts combinations of `digits` non-negative digits with sum `sum` (`sum + digits - 1` choose
/// `digits - 1`), minus those where at least one digit exceeds the largest digit, which is
/// inclusion-exclusion over the number `j` of such digits. The term of `j` is `digits choose j`
/// times `sum - j * w + digits - 1 choose digits - 1`, added for even `j` and subtracted for odd
/// `j`. Every term is computed from the previous one with exact multiplications and divisions by
/// small integers.
pub(super) const fn digit_combinations(digits: u16, w: Winternitz, sum: u16) -> U512 {
    let max_digit = u64::from(w.max_digit());
    let w = u64::from(u16::from(w));
    let digits = u64::from(digits);
    let sum = u64::from(sum);

    let max_sum = digits * max_digit;
    let Some(complement_sum) = max_sum.checked_sub(sum) else {
        return U512::ZERO;
    };
    // Replacing every digit `d` with `max_digit - d` maps combinations with sum `sum` to those with
    // `max_sum - sum` and back, so the smaller sum takes fewer steps
    let sum = if sum < complement_sum {
        sum
    } else {
        complement_sum
    };
    let Some(choose) = digits.checked_sub(1) else {
        // No digits, whose sum is 0
        return U512::ONE;
    };

    let mut positive = U512::ZERO;
    let mut negative = U512::ZERO;
    // The term with `j = 0`
    let mut top = sum + choose;
    let mut term = binomial(top, choose);
    let mut j = 0;
    loop {
        if j % 2 == 0 {
            positive = positive.add(term);
        } else {
            negative = negative.add(term);
        }

        // Further terms are zero once `j * w` exceeds the sum
        let Some(next_top) = top.checked_sub(w) else {
            break;
        };
        if next_top < choose {
            break;
        }
        // `top choose choose` to `top - 1 choose choose` until `next_top choose choose`, multiplied
        // by `digits choose j`, which stays an integer at every step
        while top > next_top {
            term = term.mul(top - choose).div_exact(top);
            top -= 1;
        }
        // `digits choose j` to `digits choose j + 1`
        term = term.mul(digits - j).div_exact(j + 1);
        j += 1;
    }

    positive.sub(negative)
}
