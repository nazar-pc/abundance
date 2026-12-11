use super::{MIN_RANDOMIZER_BITS, MIN_RANDOMIZER_BYTES, WotsPlusCParams, digits};
use crate::{HashLen, Winternitz};

const N16_W16: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W16);

#[test]
fn default_params() {
    assert_eq!(N16_W16.n, HashLen::N16);
    assert_eq!(N16_W16.w, Winternitz::W16);
    assert_eq!(N16_W16.chains, 32);
    assert_eq!(N16_W16.target_sum, 240);
    assert_eq!(N16_W16.zero_bits, 0);

    // Bits after the last digit are zero bits by default
    let params = WotsPlusCParams::new(HashLen::N16, Winternitz::W128);
    assert_eq!(params.chains, 18);
    assert_eq!(params.target_sum, 1143);
    assert_eq!(params.zero_bits, 2);

    // The largest sum of digits is odd, the average is rounded up like in SPHINCS+C
    let params = WotsPlusCParams::new(HashLen::N24, Winternitz::W128);
    assert_eq!(params.chains, 27);
    assert_eq!(params.target_sum, 1715);

    // The largest sum of digits of all parameters
    let params = WotsPlusCParams::new(HashLen::N32, Winternitz::W256);
    assert_eq!(params.chains, 32);
    assert_eq!(params.target_sum, 4080);
}

#[test]
fn target_sum() {
    let params = N16_W16.with_target_sum(10).unwrap();
    assert_eq!(params.chains, 32);
    assert_eq!(params.target_sum, 10);
    assert_eq!(params.zero_bits, 0);

    assert!(N16_W16.with_target_sum(0).is_some());
    assert!(N16_W16.with_target_sum(32 * 15).is_some());
    assert!(N16_W16.with_target_sum(32 * 15 + 1).is_none());
    assert!(N16_W16.with_target_sum(u16::MAX).is_none());
}

#[test]
fn zero_bits() {
    // 18 digits of 7 bits leave 2 bits of the message digest, which are zero bits by default
    let params = WotsPlusCParams::new(HashLen::N16, Winternitz::W128);
    assert_eq!(params.with_zero_bits(2), Some(params));
    let with_zero_bits = params.with_zero_bits(1).unwrap();
    assert_eq!(with_zero_bits.chains, 18);
    assert_eq!(with_zero_bits.target_sum, 1143);
    assert_eq!(with_zero_bits.zero_bits, 1);

    assert!(params.with_zero_bits(3).is_none());
    assert!(params.with_zero_bits(u8::MAX).is_none());
    assert!(N16_W16.with_zero_bits(1).is_none());
    assert_eq!(N16_W16.with_zero_bits(0), Some(N16_W16));

    // Replaces the number set by a previous call
    assert_eq!(with_zero_bits.with_zero_bits(0).unwrap().zero_bits, 0);
    assert_eq!(with_zero_bits.with_zero_bits(2), Some(params));
}

#[test]
fn zero_digits() {
    let params = N16_W16.with_zero_digits(2).unwrap();
    assert_eq!(params.chains, 30);
    assert_eq!(params.target_sum, 225);
    assert_eq!(params.zero_bits, 8);
    // Bits of removed digits remain zero bits, there are no bits after the last digit
    assert_eq!(params.with_zero_bits(0), Some(params));
    assert!(params.with_zero_bits(1).is_none());

    // Zero digits add to zero bits after the last digit
    let params = WotsPlusCParams::new(HashLen::N32, Winternitz::W64)
        .with_zero_digits(1)
        .unwrap();
    assert_eq!(params.chains, 41);
    assert_eq!(params.zero_bits, 10);
    let params = WotsPlusCParams::new(HashLen::N32, Winternitz::W64)
        .with_zero_bits(2)
        .unwrap()
        .with_zero_digits(1)
        .unwrap();
    assert_eq!(params.chains, 41);
    assert_eq!(params.zero_bits, 8);

    // Zero bits after the last digit and bits of removed digits are independent of the order of
    // calls
    let params = WotsPlusCParams::new(HashLen::N16, Winternitz::W128);
    let zero_digits_first = params
        .with_zero_digits(2)
        .unwrap()
        .with_zero_bits(2)
        .unwrap();
    assert_eq!(zero_digits_first.chains, 16);
    assert_eq!(zero_digits_first.zero_bits, 16);
    assert_eq!(
        Some(zero_digits_first),
        params.with_zero_bits(2).unwrap().with_zero_digits(2)
    );
    assert_eq!(
        params
            .with_zero_digits(2)
            .unwrap()
            .with_zero_bits(0)
            .unwrap()
            .zero_bits,
        14
    );
    assert!(
        params
            .with_zero_digits(2)
            .unwrap()
            .with_zero_bits(3)
            .is_none()
    );

    // The target sum is replaced with the average of the remaining chains
    let params = N16_W16
        .with_target_sum(10)
        .unwrap()
        .with_zero_digits(1)
        .unwrap();
    assert_eq!(params.target_sum, 233);

    // The largest number of zero bits of all parameters
    let params = WotsPlusCParams::new(HashLen::N32, Winternitz::W2)
        .with_zero_digits(255)
        .unwrap();
    assert_eq!(params.chains, 1);
    assert_eq!(params.target_sum, 1);
    assert_eq!(params.zero_bits, 255);

    assert!(N16_W16.with_zero_digits(0).is_some());
    assert!(N16_W16.with_zero_digits(31).is_some());
    assert!(N16_W16.with_zero_digits(32).is_none());
    assert!(N16_W16.with_zero_digits(u16::MAX).is_none());
}

#[test]
fn digits_from_least_significant_bits() {
    const PARAMS: WotsPlusCParams = N16_W16.with_target_sum(10).unwrap();

    let mut digest = [0; 16];
    digest[0] = 0x21;
    digest[1] = 0x43;
    let values = digits::<PARAMS>(&digest).unwrap().map(u8::from);
    assert_eq!(values[..4], [1, 2, 3, 4]);
    assert_eq!(values[4..], [0; 28]);

    // Sum of digits is not the target sum
    digest[2] = 1;
    assert!(digits::<PARAMS>(&digest).is_none());
}

#[test]
fn digits_not_dividing_digest() {
    // 18 digits of 7 bits take 126 bits, the last 2 bits must be zero
    const PARAMS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W128)
        .with_target_sum(18 * 127)
        .unwrap()
        .with_zero_bits(2)
        .unwrap();

    let mut digest = [0xff; 16];
    digest[15] = 0b0011_1111;
    assert_eq!(digits::<PARAMS>(&digest).unwrap().map(u8::from), [127; 18]);

    digest[15] = 0b0111_1111;
    assert!(digits::<PARAMS>(&digest).is_none());
    digest[15] = 0b1011_1111;
    assert!(digits::<PARAMS>(&digest).is_none());
}

#[test]
fn zero_digits_spanning_bytes() {
    // The last 3 digits of 4 bits are zero
    const PARAMS: WotsPlusCParams = N16_W16
        .with_zero_digits(3)
        .unwrap()
        .with_target_sum(29 * 15)
        .unwrap();

    let mut digest = [0xff; 16];
    digest[14] = 0x0f;
    digest[15] = 0x00;
    assert_eq!(digits::<PARAMS>(&digest).unwrap().map(u8::from), [15; 29]);

    digest[15] = 0x01;
    assert!(digits::<PARAMS>(&digest).is_none());
    digest[15] = 0x00;
    digest[14] = 0x1f;
    assert!(digits::<PARAMS>(&digest).is_none());
}

/// Values are from an independent implementation with arbitrary precision integers
#[test]
fn min_randomizer_bits() {
    const N24_W16: WotsPlusCParams = WotsPlusCParams::new(HashLen::N24, Winternitz::W16);
    const N32_W16: WotsPlusCParams = WotsPlusCParams::new(HashLen::N32, Winternitz::W16);
    const N16_W128: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W128);
    const N32_W128: WotsPlusCParams = WotsPlusCParams::new(HashLen::N32, Winternitz::W128);
    const N16_W16_ZERO_DIGITS: WotsPlusCParams = N16_W16.with_zero_digits(2).unwrap();
    const N32_W2_ZERO_DIGITS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N32, Winternitz::W2)
        .with_zero_digits(255)
        .unwrap();

    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W16>, 68);
    assert_eq!(MIN_RANDOMIZER_BYTES::<N16_W16>, 9);
    assert_eq!(MIN_RANDOMIZER_BITS::<N24_W16>, 100);
    assert_eq!(MIN_RANDOMIZER_BYTES::<N24_W16>, 13);
    assert_eq!(MIN_RANDOMIZER_BITS::<N32_W16>, 132);
    assert_eq!(MIN_RANDOMIZER_BYTES::<N32_W16>, 17);
    // Like SPHINCS+C-128s, more signing attempts
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W128>, 70);
    // The largest of all parameters without zero digits
    assert_eq!(MIN_RANDOMIZER_BITS::<N32_W128>, 135);
    assert_eq!(MIN_RANDOMIZER_BYTES::<N32_W128>, 17);
    // Zero digits make valid digests rarer
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W16_ZERO_DIGITS>, 71);
    // A single valid digest, the randomizer must be as long as the digest
    assert_eq!(MIN_RANDOMIZER_BITS::<N32_W2_ZERO_DIGITS>, 256);
    assert_eq!(MIN_RANDOMIZER_BYTES::<N32_W2_ZERO_DIGITS>, 32);
}

/// Target sums other than the average make valid digests rarer, values are from an independent
/// implementation with arbitrary precision integers
#[test]
fn min_randomizer_bits_target_sums() {
    const N16_W16_SUM_0: WotsPlusCParams = N16_W16.with_target_sum(0).unwrap();
    const N16_W16_SUM_10: WotsPlusCParams = N16_W16.with_target_sum(10).unwrap();
    const N16_W16_SUM_470: WotsPlusCParams = N16_W16.with_target_sum(470).unwrap();
    const N16_W16_SUM_480: WotsPlusCParams = N16_W16.with_target_sum(480).unwrap();
    const N32_W256_SUM_100: WotsPlusCParams = WotsPlusCParams::new(HashLen::N32, Winternitz::W256)
        .with_target_sum(100)
        .unwrap();
    const N16_W2_SUM_1: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W2)
        .with_target_sum(1)
        .unwrap();
    const N24_W128_SUM_3000: WotsPlusCParams = WotsPlusCParams::new(HashLen::N24, Winternitz::W128)
        .with_target_sum(3000)
        .unwrap();

    // A single valid digest
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W16_SUM_0>, 128);
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W16_SUM_480>, 128);
    // Sums at the same distance from both ends have the same number of combinations
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W16_SUM_10>, 113);
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W16_SUM_470>, 113);
    assert_eq!(MIN_RANDOMIZER_BITS::<N32_W256_SUM_100>, 207);
    assert_eq!(MIN_RANDOMIZER_BITS::<N16_W2_SUM_1>, 125);
    assert_eq!(MIN_RANDOMIZER_BITS::<N24_W128_SUM_3000>, 122);
}

/// SPHINCS+C-192s and SPHINCS+C-256s only require 2 of the bits after the last digit to be zero,
/// the others can be anything
#[cfg(feature = "shake")]
#[test]
fn sphincs_c_partial_zero_bits() {
    use crate::shake::{SPHINCS_C_128S, SPHINCS_C_192S, SPHINCS_C_256S};

    assert_eq!(SPHINCS_C_128S.zero_bits, 2);
    assert_eq!(SPHINCS_C_192S.zero_bits, 2);
    assert_eq!(SPHINCS_C_256S.zero_bits, 2);

    // 13 digits of 127 and a digit of 64 sum up to the target sum 1715, 3 bits follow 27 digits of
    // 7 bits
    let mut digest = [0; 24];
    for bit in (0..13 * 7).chain([13 * 7 + 6, 27 * 7]) {
        digest[bit / 8] |= 1 << (bit % 8);
    }
    assert!(digits::<SPHINCS_C_192S>(&digest).is_some());
    assert!(digits::<{ WotsPlusCParams::new(HashLen::N24, Winternitz::W128) }>(&digest).is_none());
    digest[23] |= 1 << 6;
    assert!(digits::<SPHINCS_C_192S>(&digest).is_none());

    // 21 digits of 63 sum up to the target sum 1323, 4 bits follow 42 digits of 6 bits
    let mut digest = [0; 32];
    for bit in (0..21 * 6).chain([42 * 6, 42 * 6 + 1]) {
        digest[bit / 8] |= 1 << (bit % 8);
    }
    assert!(digits::<SPHINCS_C_256S>(&digest).is_some());
    assert!(digits::<{ WotsPlusCParams::new(HashLen::N32, Winternitz::W64) }>(&digest).is_none());
    digest[31] |= 1 << 6;
    assert!(digits::<SPHINCS_C_256S>(&digest).is_none());
}
