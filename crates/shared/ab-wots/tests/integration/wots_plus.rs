use crate::test_hasher::{TestHasher, message};
use ab_wots::wots_plus::{CHAINS, SIGNATURE_BYTES, WotsPlus, WotsPlusSignature};
use ab_wots::{HashLen, Lanes, Winternitz};

const SECRET_SEED: u64 = 1;
const KEY: u64 = 2;

fn sign_and_verify<const N: HashLen, const W: Winternitz>() {
    let hasher = TestHasher::<{ Lanes::L1 }>::new(3);
    let counters = hasher.counters();
    let wots = WotsPlus::<N, W, _>::new(hasher);
    let message = message::<N>(4);

    let public_key = wots.public_key(&SECRET_SEED, &KEY);
    let all_steps = CHAINS::<N, W> * usize::from(W.max_digit());
    assert_eq!(counters.take_hashed_steps(), all_steps);

    let signature = wots.sign(&SECRET_SEED, &KEY, &message);
    assert!(wots.verify(&public_key, &KEY, &message, &signature));
    // Signer and verifier together walk every chain from start to end exactly once
    assert_eq!(counters.take_hashed_steps(), all_steps);

    // Signing is deterministic
    assert_eq!(wots.sign(&SECRET_SEED, &KEY, &message), signature);

    let mut other_message = message;
    other_message[0] ^= 1;
    assert!(!wots.verify(&public_key, &KEY, &other_message, &signature));

    assert!(!wots.verify(&public_key, &(KEY + 1), &message, &signature));

    let other_public_seed = WotsPlus::<N, W, _>::new(TestHasher::<{ Lanes::L1 }>::new(5));
    assert!(!other_public_seed.verify(&public_key, &KEY, &message, &signature));

    let mut modified_signature = signature;
    modified_signature.chains[CHAINS::<N, W> - 1][0] ^= 1;
    assert!(!wots.verify(&public_key, &KEY, &message, &modified_signature));
}

/// FIPS 205 parameters
#[test]
fn sign_and_verify_n16_w16() {
    sign_and_verify::<{ HashLen::N16 }, { Winternitz::W16 }>();
}

/// FIPS 205 parameters
#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n24_w16() {
    sign_and_verify::<{ HashLen::N24 }, { Winternitz::W16 }>();
}

/// FIPS 205 parameters
#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n32_w16() {
    sign_and_verify::<{ HashLen::N32 }, { Winternitz::W16 }>();
}

/// Digits don't divide the message, which is padded with zero bits
#[test]
fn sign_and_verify_n16_w8() {
    sign_and_verify::<{ HashLen::N16 }, { Winternitz::W8 }>();
}

/// Digits don't divide the message, which is padded with zero bits
#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n24_w128() {
    sign_and_verify::<{ HashLen::N24 }, { Winternitz::W128 }>();
}

/// The smallest `w` with the largest number of chains
#[test]
fn sign_and_verify_n32_w2() {
    sign_and_verify::<{ HashLen::N32 }, { Winternitz::W2 }>();
}

/// The largest `w`
#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n32_w256() {
    sign_and_verify::<{ HashLen::N32 }, { Winternitz::W256 }>();
}

/// Byte views of signatures are their chains one after another
#[test]
fn signature_byte_views() {
    const N: HashLen = HashLen::N16;
    const W: Winternitz = Winternitz::W16;

    let bytes = core::array::from_fn::<_, { SIGNATURE_BYTES::<N, W> }, _>(|index| {
        u8::try_from(index % 251).unwrap()
    });
    let signature = WotsPlusSignature::<N, W>::from_bytes(&bytes);
    assert_eq!(signature.chains[0], bytes[..16]);
    assert_eq!(
        signature.chains[CHAINS::<N, W> - 1],
        bytes[bytes.len() - 16..]
    );
    assert_eq!(signature.as_bytes(), &bytes);
}

/// Hashing a signature value further increases the message digit, which must be caught by the
/// checksum
#[test]
fn increased_digit_is_rejected() {
    let wots = WotsPlus::<{ HashLen::N16 }, { Winternitz::W16 }, _>::new(
        TestHasher::<{ Lanes::L1 }>::new(3),
    );
    let mut message = [0; 16];
    message[0] = 0x10;
    let mut increased_message = message;
    increased_message[0] = 0x20;

    let public_key = wots.public_key(&SECRET_SEED, &KEY);
    let signature = wots.sign(&SECRET_SEED, &KEY, &message);
    // Value at position 2 of the first chain, which anyone can compute from the value at position
    // 1 in the signature
    let next_value = wots.sign(&SECRET_SEED, &KEY, &increased_message).chains[0];

    let mut forged_signature = signature;
    forged_signature.chains[0] = next_value;
    assert!(!wots.verify(&public_key, &KEY, &increased_message, &forged_signature));
}

fn same_results_with_lanes<const W: Winternitz, const LANES: Lanes>() {
    type Wots<const W: Winternitz, const LANES: Lanes> =
        WotsPlus<{ HashLen::N16 }, W, TestHasher<LANES>>;

    let reference = Wots::<W, _>::new(TestHasher::<{ Lanes::L1 }>::new(3));
    let hasher = TestHasher::<LANES>::new(3);
    let counters = hasher.counters();
    let wots = Wots::<W, _>::new(hasher);
    let message = message::<{ HashLen::N16 }>(4);

    let public_key = wots.public_key(&SECRET_SEED, &KEY);
    assert_eq!(public_key, reference.public_key(&SECRET_SEED, &KEY));

    let signature = wots.sign(&SECRET_SEED, &KEY, &message);
    assert_eq!(signature, reference.sign(&SECRET_SEED, &KEY, &message));

    assert_eq!(
        wots.public_key_from_signature(&KEY, &message, &signature),
        public_key
    );

    // Hashers only see positions of chain steps, also in lanes without a chain to walk
    assert!(counters.take_max_position() < W.max_digit());
}

#[test]
fn same_results_with_any_lanes() {
    same_results_with_lanes::<{ Winternitz::W4 }, { Lanes::L2 }>();
    same_results_with_lanes::<{ Winternitz::W16 }, { Lanes::L2 }>();
    same_results_with_lanes::<{ Winternitz::W4 }, { Lanes::L4 }>();
    same_results_with_lanes::<{ Winternitz::W16 }, { Lanes::L4 }>();
    same_results_with_lanes::<{ Winternitz::W4 }, { Lanes::L16 }>();
    same_results_with_lanes::<{ Winternitz::W16 }, { Lanes::L16 }>();
    // Almost as many lanes as chains with `W4`, more lanes than chains with `W16`
    same_results_with_lanes::<{ Winternitz::W4 }, { Lanes::L64 }>();
    same_results_with_lanes::<{ Winternitz::W16 }, { Lanes::L64 }>();
}

fn batch_verification_with_lanes<const LANES: Lanes>() {
    let wots =
        WotsPlus::<{ HashLen::N16 }, { Winternitz::W4 }, _>::new(TestHasher::<LANES>::new(3));
    let keys = [10, 11, 12];
    let messages = [5, 6, 7].map(message::<{ HashLen::N16 }>);
    let public_keys = keys.map(|key| wots.public_key(&SECRET_SEED, &key));
    let mut signatures =
        [0, 1, 2].map(|index| wots.sign(&SECRET_SEED, &keys[index], &messages[index]));
    signatures[1].chains[0][0] ^= 1;

    let batch = [0, 1, 2].map(|index| (&keys[index], &messages[index], &signatures[index]));
    let batch_public_keys = wots.public_keys_from_signatures(&batch);
    for (index, batch_public_key) in batch_public_keys.into_iter().enumerate() {
        assert_eq!(
            batch_public_key,
            wots.public_key_from_signature(&keys[index], &messages[index], &signatures[index])
        );
    }
    assert_eq!(batch_public_keys[0], public_keys[0]);
    assert_ne!(batch_public_keys[1], public_keys[1]);
    assert_eq!(batch_public_keys[2], public_keys[2]);
}

#[test]
fn batch_verification() {
    batch_verification_with_lanes::<{ Lanes::L1 }>();
    // Full batches of public keys to compress, followed by the rest in case of WOTS+
    batch_verification_with_lanes::<{ Lanes::L2 }>();
}
