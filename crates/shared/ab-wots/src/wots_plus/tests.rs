use super::{CHAINS, CHECKSUM_CHAINS, MESSAGE_CHAINS, digits};
use crate::{ChainPosition, HASH_BYTES, HashLen, Winternitz};

fn digit_values<const W: Winternitz>(
    message: &[u8; HASH_BYTES::<{ HashLen::N16 }>],
) -> [u8; CHAINS::<{ HashLen::N16 }, W>] {
    digits::<{ HashLen::N16 }, W>(message).map(u8::from)
}

#[test]
fn chain_counts() {
    // FIPS 205 parameters
    assert_eq!(MESSAGE_CHAINS::<{ HashLen::N16 }, { Winternitz::W16 }>, 32);
    assert_eq!(CHECKSUM_CHAINS::<{ HashLen::N16 }, { Winternitz::W16 }>, 3);
    assert_eq!(MESSAGE_CHAINS::<{ HashLen::N24 }, { Winternitz::W16 }>, 48);
    assert_eq!(CHECKSUM_CHAINS::<{ HashLen::N24 }, { Winternitz::W16 }>, 3);
    assert_eq!(MESSAGE_CHAINS::<{ HashLen::N32 }, { Winternitz::W16 }>, 64);
    assert_eq!(CHECKSUM_CHAINS::<{ HashLen::N32 }, { Winternitz::W16 }>, 3);

    // The largest checksum `128` is exactly a power of `w`
    assert_eq!(MESSAGE_CHAINS::<{ HashLen::N16 }, { Winternitz::W2 }>, 128);
    assert_eq!(CHECKSUM_CHAINS::<{ HashLen::N16 }, { Winternitz::W2 }>, 8);
    // The largest number of chains
    assert_eq!(CHAINS::<{ HashLen::N32 }, { Winternitz::W2 }>, 265);
    // Digits don't divide the message length
    assert_eq!(MESSAGE_CHAINS::<{ HashLen::N16 }, { Winternitz::W8 }>, 43);
    assert_eq!(CHECKSUM_CHAINS::<{ HashLen::N16 }, { Winternitz::W8 }>, 3);
    assert_eq!(MESSAGE_CHAINS::<{ HashLen::N16 }, { Winternitz::W256 }>, 16);
    assert_eq!(CHECKSUM_CHAINS::<{ HashLen::N16 }, { Winternitz::W256 }>, 2);
}

#[test]
fn message_and_checksum_digits() {
    let mut message = [0; 16];
    message[0] = 0x12;
    message[1] = 0x3f;
    let digits = digit_values::<{ Winternitz::W16 }>(&message);
    // Most significant bits first
    assert_eq!(digits[..4], [1, 2, 3, 15]);
    assert_eq!(digits[4..32], [0; 28]);
    // `32 * 15 - 1 - 2 - 3 - 15 = 459 = 0x1cb`
    assert_eq!(digits[32..], [1, 12, 11]);

    // The largest checksum
    assert_eq!(
        digit_values::<{ Winternitz::W16 }>(&[0; 16])[32..],
        [1, 14, 0]
    );
    assert_eq!(
        digit_values::<{ Winternitz::W2 }>(&[0; 16])[128..],
        [1, 0, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        digit_values::<{ Winternitz::W256 }>(&[0; 16])[16..],
        [15, 240]
    );

    // The smallest checksum
    let digits = digit_values::<{ Winternitz::W16 }>(&[0xff; 16]);
    assert_eq!(digits[..32], [15; 32]);
    assert_eq!(digits[32..], [0; 3]);
}

#[test]
fn padded_message_digits() {
    // 43 digits of 3 bits cover 129 bits, the last digit has a zero bit of padding
    let digits = digit_values::<{ Winternitz::W8 }>(&[0xff; 16]);
    assert_eq!(digits[..42], [7; 42]);
    assert_eq!(digits[42], 6);
    assert_eq!(digits[43..], [0, 0, 1]);

    let mut message = [0; 16];
    message[0] = 0b1010_0000;
    let digits = digit_values::<{ Winternitz::W8 }>(&message);
    assert_eq!(digits[..3], [0b101, 0, 0]);
}

#[test]
fn positions_are_digits() {
    assert_eq!(
        digits::<{ HashLen::N16 }, { Winternitz::W256 }>(&[7; 16])[0],
        ChainPosition::from_digit(7)
    );
}
