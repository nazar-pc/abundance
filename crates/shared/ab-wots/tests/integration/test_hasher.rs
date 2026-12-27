//! Fast hasher that tests use instead of a cryptographic hash function

use ab_wots::wots_plus_c::WotsCHasher;
use ab_wots::{ChainStep, HASH_BYTES, HashLen, Lanes, WotsHasher};
use cast_as::CastFrom;
use core::cell::Cell;
use core::gca;
use std::rc::Rc;

/// Size of WOTS+C randomizers of [`TestHasher`] in bytes
pub(crate) const RANDOMIZER_BYTES: usize = 4;

/// Numbers of hashed chain steps and message digests of a [`TestHasher`], and the largest position
/// of hashed chain steps
#[derive(Debug, Default)]
pub(crate) struct Counters {
    hashed_steps: Cell<usize>,
    max_position: Cell<u8>,
    hashed_digests: Cell<usize>,
}

impl Counters {
    /// Number of chain steps hashed since the last call
    pub(crate) fn take_hashed_steps(&self) -> usize {
        self.hashed_steps.take()
    }

    /// The largest position of chain steps hashed since the last call
    pub(crate) fn take_max_position(&self) -> u8 {
        self.max_position.take()
    }

    /// Number of message digests hashed since the last call
    pub(crate) fn take_hashed_digests(&self) -> usize {
        self.hashed_digests.take()
    }
}

/// Hasher with `LANES` lanes, whose batch methods have default implementations, that counts hashed
/// chain steps and message digests in [`Counters`].
///
/// Randomizers of WOTS+C are derived from the secret seed.
#[derive(Debug)]
pub(crate) struct TestHasher<const LANES: Lanes> {
    public_seed: u64,
    reject_randomizers: bool,
    counters: Rc<Counters>,
}

impl<const N: HashLen, const LANES: Lanes> WotsHasher<N> for TestHasher<LANES> {
    const LANES: Lanes = LANES;

    type KeyAddress = u64;
    type SecretSeed = u64;

    fn chain_secrets<const CHAINS: usize>(
        &self,
        secret_seed: &u64,
        key: &u64,
    ) -> [[u8; HASH_BYTES::<N>]; CHAINS] {
        core::array::from_fn(|chain| {
            hash::<N>(
                &[
                    0,
                    self.public_seed,
                    *secret_seed,
                    *key,
                    u64::cast_from(chain),
                ],
                &[],
            )
        })
    }

    fn chain_step(&self, step: &ChainStep<'_, u64, N>) -> [u8; HASH_BYTES::<N>] {
        self.counters
            .hashed_steps
            .set(self.counters.hashed_steps.get() + 1);
        self.counters.max_position.set(
            self.counters
                .max_position
                .get()
                .max(u8::from(step.position)),
        );

        hash::<N>(
            &[
                self.public_seed,
                *step.key,
                // Domain separator, chain index and position packed into a single word
                1 | (u64::from(u16::from(step.chain)) << 8)
                    | (u64::from(u8::from(step.position)) << 24),
            ],
            &step.value,
        )
    }

    fn compress_public_key<const CHAINS: usize>(
        &self,
        key: &u64,
        chain_ends: &[[u8; HASH_BYTES::<N>]; CHAINS],
    ) -> [u8; HASH_BYTES::<N>] {
        hash::<N>(&[2, self.public_seed, *key], chain_ends.as_flattened())
    }
}

impl<const N: HashLen, const LANES: Lanes> WotsCHasher<N> for TestHasher<LANES> {
    const RANDOMIZER_BYTES: usize = gca!(RANDOMIZER_BYTES);

    type Message = [u8; 32];

    fn randomizer(
        &self,
        secret_seed: &u64,
        key: &u64,
        message: &[u8; 32],
        attempt: u32,
    ) -> [u8; RANDOMIZER_BYTES] {
        let randomizer = hash::<{ HashLen::N16 }>(
            &[4, self.public_seed, *secret_seed, *key, u64::from(attempt)],
            message,
        );
        *randomizer.first_chunk().unwrap()
    }

    fn message_digest(
        &self,
        key: &u64,
        randomizer: &[u8; RANDOMIZER_BYTES],
        message: &[u8; 32],
    ) -> Option<[u8; HASH_BYTES::<N>]> {
        self.counters
            .hashed_digests
            .set(self.counters.hashed_digests.get() + 1);
        if self.reject_randomizers {
            return None;
        }

        Some(hash::<N>(
            &[
                5,
                self.public_seed,
                *key,
                u64::from(u32::from_le_bytes(*randomizer)),
            ],
            message,
        ))
    }
}

impl<const LANES: Lanes> TestHasher<LANES> {
    pub(crate) fn new(public_seed: u64) -> Self {
        Self {
            public_seed,
            reject_randomizers: false,
            counters: Rc::default(),
        }
    }

    /// Same hasher, but rejecting all randomizers of WOTS+C
    pub(crate) fn rejecting_randomizers(self) -> Self {
        Self {
            reject_randomizers: true,
            ..self
        }
    }

    /// Counters of this hasher, which can be read after it is moved into a scheme
    pub(crate) fn counters(&self) -> Rc<Counters> {
        Rc::clone(&self.counters)
    }
}

/// Finalizer of SplitMix64
fn mix(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Mixes words followed by bytes (whose length must be a multiple of 8) into a 64-bit state, such
/// that any change of the input or its order changes the output, and expands the state into `N`
/// bytes
fn hash<const N: HashLen>(words: &[u64], bytes: &[u8]) -> [u8; HASH_BYTES::<N>] {
    let (byte_words, remainder) = bytes.as_chunks::<8>();
    assert!(remainder.is_empty());

    let mut state = 0x9e37_79b9_7f4a_7c15;
    for &word in words {
        state = mix(state ^ word);
    }
    for word in byte_words {
        state = mix(state ^ u64::from_le_bytes(*word));
    }

    let mut output = [0; HASH_BYTES::<N>];
    for (index, chunk) in (0..).zip(output.as_chunks_mut::<8>().0) {
        *chunk = mix(state ^ index).to_le_bytes();
    }
    output
}

/// Message of `N` bytes derived from `seed`
pub(crate) fn message<const N: HashLen>(seed: u64) -> [u8; HASH_BYTES::<N>] {
    hash::<N>(&[3, seed], &[])
}
