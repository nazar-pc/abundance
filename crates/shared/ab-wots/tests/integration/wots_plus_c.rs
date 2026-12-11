use crate::test_hasher::{TestHasher, message};
use ab_wots::wots_plus_c::{
    CHAINS, SIGNATURE_BYTES, WotsPlusC, WotsPlusCParams, WotsPlusCSignature,
};
use ab_wots::{HashLen, Lanes, Winternitz};

const SECRET_SEED: u64 = 1;
const KEY: u64 = 2;

fn sign_and_verify<const PARAMS: WotsPlusCParams>() {
    let hasher = TestHasher::<{ Lanes::L1 }>::new(3);
    let counters = hasher.counters();
    let wots = WotsPlusC::<PARAMS, _>::new(hasher);
    let message = message::<{ HashLen::N32 }>(4);
    let max_sum = CHAINS::<PARAMS> * usize::from(PARAMS.w.max_digit());

    let public_key = wots.public_key(&SECRET_SEED, &KEY);
    assert_eq!(counters.take_hashed_steps(), max_sum);

    let signature = wots.sign(&SECRET_SEED, &KEY, &message, u32::MAX).unwrap();
    assert_eq!(counters.take_hashed_steps(), usize::from(PARAMS.target_sum));

    assert!(wots.verify(&public_key, &KEY, &message, &signature));
    // Verification cost is constant
    assert_eq!(
        counters.take_hashed_steps(),
        max_sum - usize::from(PARAMS.target_sum)
    );

    // Signing is deterministic
    assert_eq!(
        wots.sign(&SECRET_SEED, &KEY, &message, u32::MAX).unwrap(),
        signature
    );

    let mut other_message = message;
    other_message[0] ^= 1;
    assert!(!wots.verify(&public_key, &KEY, &other_message, &signature));

    assert!(!wots.verify(&public_key, &(KEY + 1), &message, &signature));

    let other_public_seed = WotsPlusC::<PARAMS, _>::new(TestHasher::<{ Lanes::L1 }>::new(5));
    assert!(!other_public_seed.verify(&public_key, &KEY, &message, &signature));

    let mut modified_signature = signature;
    modified_signature.randomizer[0] ^= 1;
    assert!(!wots.verify(&public_key, &KEY, &message, &modified_signature));

    let mut modified_signature = signature;
    modified_signature.chains[CHAINS::<PARAMS> - 1][0] ^= 1;
    assert!(!wots.verify(&public_key, &KEY, &message, &modified_signature));
}

#[test]
fn sign_and_verify_n16_w16() {
    sign_and_verify::<{ WotsPlusCParams::new(HashLen::N16, Winternitz::W16) }>();
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n24_w16() {
    sign_and_verify::<{ WotsPlusCParams::new(HashLen::N24, Winternitz::W16) }>();
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n32_w16() {
    sign_and_verify::<{ WotsPlusCParams::new(HashLen::N32, Winternitz::W16) }>();
}

/// The smallest `w` with the largest number of chains
#[test]
fn sign_and_verify_n16_w2() {
    sign_and_verify::<{ WotsPlusCParams::new(HashLen::N16, Winternitz::W2) }>();
}

/// The largest `w`
#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_n16_w256() {
    sign_and_verify::<{ WotsPlusCParams::new(HashLen::N16, Winternitz::W256) }>();
}

#[test]
fn sign_and_verify_larger_target_sum() {
    sign_and_verify::<
        {
            WotsPlusCParams::new(HashLen::N16, Winternitz::W16)
                .with_target_sum(266)
                .unwrap()
        },
    >();
}

/// 42 digits of 3 bits leave 2 bits of the message digest, which are zero bits by default
#[test]
fn sign_and_verify_zero_bits() {
    sign_and_verify::<{ WotsPlusCParams::new(HashLen::N16, Winternitz::W8) }>();
    // Only one of them is checked
    sign_and_verify::<
        {
            WotsPlusCParams::new(HashLen::N16, Winternitz::W8)
                .with_zero_bits(1)
                .unwrap()
        },
    >();
}

/// Like SPHINCS+C with `w = 128` and `w = 64`
#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sign_and_verify_zero_bits_sphincs_c() {
    sign_and_verify::<
        {
            WotsPlusCParams::new(HashLen::N16, Winternitz::W128)
                .with_zero_bits(2)
                .unwrap()
        },
    >();
    sign_and_verify::<
        {
            WotsPlusCParams::new(HashLen::N32, Winternitz::W64)
                .with_zero_bits(2)
                .unwrap()
        },
    >();
}

#[test]
fn sign_and_verify_zero_digits() {
    sign_and_verify::<
        {
            WotsPlusCParams::new(HashLen::N16, Winternitz::W16)
                .with_zero_digits(1)
                .expect("Fewer zero digits than chains; qed")
        },
    >();
}

/// Byte views of signatures are the randomizer followed by chains one after another
#[test]
fn signature_byte_views() {
    const PARAMS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W16);

    let bytes = core::array::from_fn::<_, { SIGNATURE_BYTES::<PARAMS, 4> }, _>(|index| {
        u8::try_from(index % 251).unwrap()
    });
    let signature = WotsPlusCSignature::<PARAMS, 4>::from_bytes(&bytes);
    assert_eq!(signature.randomizer, bytes[..4]);
    assert_eq!(signature.chains[0], bytes[4..20]);
    assert_eq!(
        signature.chains[CHAINS::<PARAMS> - 1],
        bytes[bytes.len() - 16..]
    );
    assert_eq!(signature.as_bytes(), &bytes);
}

/// Randomizers that the hasher rejects are skipped by the signer and invalidate signatures
#[test]
fn rejected_randomizers() {
    const PARAMS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W4);
    let message = message::<{ HashLen::N32 }>(4);

    let wots = WotsPlusC::<PARAMS, _>::new(TestHasher::<{ Lanes::L1 }>::new(3));
    let public_key = wots.public_key(&SECRET_SEED, &KEY);
    let signature = wots.sign(&SECRET_SEED, &KEY, &message, u32::MAX).unwrap();

    let rejecting =
        WotsPlusC::<PARAMS, _>::new(TestHasher::<{ Lanes::L1 }>::new(3).rejecting_randomizers());
    assert!(rejecting.sign(&SECRET_SEED, &KEY, &message, 1000).is_none());
    assert_eq!(rejecting.public_key(&SECRET_SEED, &KEY), public_key);
    assert!(!rejecting.verify(&public_key, &KEY, &message, &signature));
    assert_eq!(
        rejecting.public_keys_from_signatures(&[(&KEY, &message, &signature)]),
        [None]
    );
}

fn same_results_with_lanes<const LANES: Lanes>() {
    const PARAMS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W4);
    let message = message::<{ HashLen::N32 }>(4);

    let reference = WotsPlusC::<PARAMS, _>::new(TestHasher::<{ Lanes::L1 }>::new(3));
    let hasher = TestHasher::<LANES>::new(3);
    let counters = hasher.counters();
    let wots = WotsPlusC::<PARAMS, _>::new(hasher);

    let public_key = wots.public_key(&SECRET_SEED, &KEY);
    assert_eq!(public_key, reference.public_key(&SECRET_SEED, &KEY));

    // The first valid attempt is used regardless of how many attempts are hashed at once
    let signature = wots.sign(&SECRET_SEED, &KEY, &message, u32::MAX).unwrap();
    assert_eq!(
        signature,
        reference
            .sign(&SECRET_SEED, &KEY, &message, u32::MAX)
            .unwrap()
    );

    assert_eq!(
        wots.public_key_from_signature(&KEY, &message, &signature),
        Some(public_key)
    );

    // Hashers only see positions of chain steps, also in lanes without a chain to walk
    assert!(counters.take_max_position() < PARAMS.w.max_digit());
}

#[test]
fn same_results_with_any_lanes() {
    same_results_with_lanes::<{ Lanes::L2 }>();
    same_results_with_lanes::<{ Lanes::L4 }>();
    same_results_with_lanes::<{ Lanes::L16 }>();
    same_results_with_lanes::<{ Lanes::L64 }>();
}

fn max_attempts_with_lanes<const LANES: Lanes>() {
    const PARAMS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W4);
    let message = message::<{ HashLen::N32 }>(4);

    let hasher = TestHasher::<{ Lanes::L1 }>::new(3);
    let counters = hasher.counters();
    let reference = WotsPlusC::<PARAMS, _>::new(hasher);
    reference
        .sign(&SECRET_SEED, &KEY, &message, u32::MAX)
        .unwrap();
    let attempts = u32::try_from(counters.take_hashed_digests()).unwrap();
    // Not a coincidence of the first attempt
    assert!(attempts > 1);

    let wots = WotsPlusC::<PARAMS, _>::new(TestHasher::<LANES>::new(3));
    assert!(
        wots.sign(&SECRET_SEED, &KEY, &message, attempts - 1)
            .is_none()
    );
    assert!(wots.sign(&SECRET_SEED, &KEY, &message, attempts).is_some());
    assert!(wots.sign(&SECRET_SEED, &KEY, &message, 0).is_none());
}

#[test]
fn max_attempts() {
    max_attempts_with_lanes::<{ Lanes::L1 }>();
    max_attempts_with_lanes::<{ Lanes::L16 }>();
}

fn batch_verification_with_lanes<const LANES: Lanes>() {
    const PARAMS: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W4);
    let wots = WotsPlusC::<PARAMS, _>::new(TestHasher::<LANES>::new(3));
    let keys = [10, 11, 12, 13];
    let messages = [5, 6, 7, 8].map(message::<{ HashLen::N32 }>);
    let public_keys = keys.map(|key| wots.public_key(&SECRET_SEED, &key));
    let mut signatures = [0, 1, 2, 3].map(|index| {
        wots.sign(&SECRET_SEED, &keys[index], &messages[index], u32::MAX)
            .unwrap()
    });
    // Invalid chain value
    signatures[1].chains[0][0] ^= 1;
    // Invalid message digest
    signatures[2].randomizer[0] ^= 1;

    let batch = [0, 1, 2, 3].map(|index| (&keys[index], &messages[index], &signatures[index]));
    let batch_public_keys = wots.public_keys_from_signatures(&batch);
    for (index, batch_public_key) in batch_public_keys.into_iter().enumerate() {
        assert_eq!(
            batch_public_key,
            wots.public_key_from_signature(&keys[index], &messages[index], &signatures[index])
        );
    }
    assert_eq!(batch_public_keys[0], Some(public_keys[0]));
    assert_ne!(batch_public_keys[1], Some(public_keys[1]));
    assert_eq!(batch_public_keys[2], None);
    assert_eq!(batch_public_keys[3], Some(public_keys[3]));
}

#[test]
fn batch_verification() {
    batch_verification_with_lanes::<{ Lanes::L1 }>();
    // Full batches of public keys to compress, followed by the rest in case of WOTS+
    batch_verification_with_lanes::<{ Lanes::L2 }>();
}
