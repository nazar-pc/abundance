use super::{U512, binomial, digit_combinations};
use crate::Winternitz;

/// Number below `2^256` with limbs in little-endian order
const fn number(limbs: [u64; 4]) -> U512 {
    let [limb0, limb1, limb2, limb3] = limbs;
    U512([
        u128::from(limb0),
        u128::from(limb1),
        u128::from(limb2),
        u128::from(limb3),
        0,
        0,
        0,
        0,
    ])
}

#[test]
fn small_combinations() {
    // 0 + 0 + 3, 0 + 1 + 2, ... in any order
    const SUM_OF_THREE: U512 = digit_combinations(3, Winternitz::W4, 3);
    // Any first digit determines the second one
    const SUM_OF_TWO: U512 = digit_combinations(2, Winternitz::W16, 15);
    // Digits can't exceed 3, so 3 + 3 + 0 in any order and 3 + 2 + 1 in any order
    const LARGE_SUM: U512 = digit_combinations(3, Winternitz::W4, 6);
    const ONE_DIGIT: U512 = digit_combinations(1, Winternitz::W256, 7);
    const TOO_LARGE: U512 = digit_combinations(1, Winternitz::W256, 256);
    const NO_DIGITS: U512 = digit_combinations(0, Winternitz::W16, 0);

    assert_eq!(SUM_OF_THREE, number([10, 0, 0, 0]));
    assert_eq!(SUM_OF_TWO, number([16, 0, 0, 0]));
    assert_eq!(LARGE_SUM, number([10, 0, 0, 0]));
    assert_eq!(ONE_DIGIT, U512::ONE);
    assert_eq!(TOO_LARGE, U512::ZERO);
    assert_eq!(NO_DIGITS, U512::ONE);
}

/// Combinations at the average sum of the largest numbers of digits of some digit sizes, which are
/// close to `2^256` (values are from an independent implementation with arbitrary precision
/// integers)
#[test]
fn large_combinations() {
    // `n = 32`, `w = 16`
    const W16: U512 = digit_combinations(64, Winternitz::W16, 480);
    // `n = 32`, `w = 256`, the largest sums
    const W256: U512 = digit_combinations(32, Winternitz::W256, 4080);
    // `n = 32`, `w = 2`, the largest number of digits
    const W2: U512 = digit_combinations(256, Winternitz::W2, 128);

    assert_eq!(
        W16,
        number([
            0x61de_f594_dfe3_f1f0,
            0x5e3a_9540_beb6_5fce,
            0x3bec_9d9d_964b_b85b,
            0x02c3_480f_5f1f_cb6b,
        ])
    );
    assert_eq!(W16.ilog2(), Some(249));
    assert_eq!(
        W256,
        number([
            0xc050_752e_e83b_df00,
            0xd53c_335e_a274_6de4,
            0x566a_e5db_b2b3_1fb4,
            0x003e_3f6b_802e_da87,
        ])
    );
    assert_eq!(
        W2,
        number([
            0x6cf9_34cd_4db4_4246,
            0x5bab_b467_a7f9_32c1,
            0x509f_3eae_73a3_d415,
            0x0cc0_f1f7_e43c_a8f5,
        ])
    );
}

#[test]
fn binomials() {
    const SMALL: U512 = binomial(10, 3);
    const EMPTY: U512 = binomial(3, 4);
    // Crosses a limb, `2^64 + ...`
    const LARGE: U512 = binomial(68, 34);

    assert_eq!(SMALL, number([120, 0, 0, 0]));
    assert_eq!(EMPTY, U512::ZERO);
    assert_eq!(LARGE, number([0x8add_8278_972b_c6e4, 0x1, 0, 0]));
}

#[test]
fn ilog2() {
    assert_eq!(U512::ZERO.ilog2(), None);
    assert_eq!(U512::ONE.ilog2(), Some(0));
    assert_eq!(number([u64::MAX, 1, 0, 0]).ilog2(), Some(64));
    assert_eq!(number([0, 0, 0, 1 << 63]).ilog2(), Some(255));
}
