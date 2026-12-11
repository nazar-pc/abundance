//! Signing and verification with WOTS+ and WOTS+C using a SIMD-accelerated BLAKE3 hasher.
//!
//! The hasher in `hasher.rs` is all that is needed to use the schemes with a hash function: it
//! implements [`WotsHasher`] and [`WotsCHasher`] with keyed BLAKE3, hashing 16 chain steps at once.
//!
//! [`WotsHasher`]: ab_wots::WotsHasher
//! [`WotsCHasher`]: ab_wots::wots_plus_c::WotsCHasher

#![expect(incomplete_features, reason = "generic_const_*")]
#![feature(
    gca_const_items,
    gca_macroless_args,
    gca_min_const_items,
    generic_const_items,
    min_adt_const_params
)]

mod hasher;

use crate::hasher::Blake3Hasher;
use ab_blake3::{KEY_LEN, OUT_LEN};
use ab_wots::wots_plus::WotsPlus;
use ab_wots::wots_plus_c::{MIN_RANDOMIZER_BYTES, WotsPlusC, WotsPlusCParams};
use ab_wots::{HASH_BYTES, HashLen, Winternitz};

/// Hash output length of both schemes
const N: HashLen = HashLen::N16;
/// Winternitz parameter of both schemes
const W: Winternitz = Winternitz::W16;
/// WOTS+C parameters with as many chains as there are digits in the message digest
const PARAMS: WotsPlusCParams = WotsPlusCParams::new(N, W);

/// Hasher of both schemes, whose randomizers of WOTS+C are long enough to sign messages that
/// attackers can influence with `PARAMS`
type Hasher = Blake3Hasher<N, { MIN_RANDOMIZER_BYTES::<PARAMS> }>;

fn main() {
    // `blake3::Hasher` used by the hasher doesn't allow the compiler to prove lack of panics
    if cfg!(feature = "no-panic") {
        return;
    }

    // The public seed is a part of the public key, the secret seed must be kept secret. Both would
    // normally be random.
    let public_seed = [1; KEY_LEN];
    let secret_seed = [2; KEY_LEN];
    // Messages are hashes of what is actually signed
    let message_hash = *blake3::hash(b"Hello, world!").as_bytes();

    wots_plus(&public_seed, &secret_seed, &message_hash);
    wots_plus_c(&public_seed, &secret_seed, &message_hash);
}

fn wots_plus(
    public_seed: &[u8; KEY_LEN],
    secret_seed: &[u8; KEY_LEN],
    message_hash: &[u8; OUT_LEN],
) {
    let wots = WotsPlus::<N, W, _>::new(Hasher::new(public_seed));

    // WOTS+ signs `N` bytes, which is a truncated hash here. Two messages with the same truncated
    // hash can be found in about `2^(4 * N)` hash evaluations, so attackers must not be able to
    // influence what is signed, see the crate documentation.
    let message = message_hash
        .first_chunk::<{ HASH_BYTES::<N> }>()
        .expect("32-byte BLAKE3 hash is at least as long as any hash output length; qed");

    // Every one-time key has a different address, each key must only ever sign one message
    let key = 0;
    let public_key = wots.public_key(secret_seed, &key);
    let signature = wots.sign(secret_seed, &key, message);
    assert!(wots.verify(&public_key, &key, message, &signature));
    println!(
        "WOTS+: {} bytes signature is valid",
        signature.as_bytes().len()
    );

    // Signature of one message doesn't verify another
    let other_message = [3; HASH_BYTES::<N>];
    assert!(!wots.verify(&public_key, &key, &other_message, &signature));

    // Many signatures are verified faster together, since chain steps of all of them are hashed
    // with SIMD at once. The result is public keys that signatures are valid for, which need to be
    // compared with the expected ones.
    let keys = [1, 2, 3, 4];
    let public_keys = keys.map(|key| wots.public_key(secret_seed, &key));
    let signatures = keys.map(|key| (key, wots.sign(secret_seed, &key, message)));
    let batch = signatures
        .each_ref()
        .map(|(key, signature)| (key, message, signature));
    assert_eq!(wots.public_keys_from_signatures(&batch), public_keys);
    println!("WOTS+: batch of {} signatures is valid", batch.len());
}

fn wots_plus_c(
    public_seed: &[u8; KEY_LEN],
    secret_seed: &[u8; KEY_LEN],
    message_hash: &[u8; OUT_LEN],
) {
    let wots = WotsPlusC::<PARAMS, _>::new(Hasher::new(public_seed));

    // The same seeds are used for WOTS+ above, whose keys have the same chains for the same
    // addresses, so WOTS+C keys must use different addresses
    let key = 5;
    let public_key = wots.public_key(secret_seed, &key);
    // Signing tries randomizers until the digits of the message digest sum up to the target,
    // `max_attempts` limits how many of them are tried. Randomizers are derived from the secret
    // seed, so the full message hash can be influenced by attackers.
    let signature = wots
        .sign(secret_seed, &key, message_hash, u32::MAX)
        .expect("Valid message digest is found long before `u32::MAX` attempts; qed");
    assert!(wots.verify(&public_key, &key, message_hash, &signature));
    println!(
        "WOTS+C: {} bytes signature is valid",
        signature.as_bytes().len()
    );
}
