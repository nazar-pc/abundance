//! WOTS+ of FIPS 205 (SLH-DSA) and WOTS+C of SPHINCS+C with SHAKE.
//!
//! [`ShakeHasher`] implements `PRF`, `F` and `T_len` of FIPS 205 section 11.1 with SHAKE256.
//! Public keys and signatures of [`WotsPlus`](crate::wots_plus::WotsPlus) with
//! [`Winternitz::W16`] are those of WOTS+ in SLH-DSA.
//!
//! It also implements the message digest of WOTS+C in SPHINCS+C: SHAKE256 of the public seed, the
//! address of the key with type `SPX_ADDR_TYPE_COMPRESS_WOTS` and the counter in place of the chain
//! index, and the message, which is `n` bytes. Randomizers are counters, starting at 1 for attempt
//! 0, and the counter 0 is rejected like in SPHINCS+C (where it marks a failed signing attempt).
//! Public keys and signatures of [`WotsPlusC`](crate::wots_plus_c::WotsPlusC) with
//! [`SPHINCS_C_128S`] and other parameters below are those of WOTS+C in SPHINCS+C with the
//! "simple" tweakable hash, except that the counter is the first field of
//! [`WotsPlusCSignature`](crate::wots_plus_c::WotsPlusCSignature), while SPHINCS+C stores it after
//! the authentication path.
//!
//! Counters are predictable, so WOTS+C with this hasher is only suitable for messages that
//! attackers can't influence, like roots of trees in SPHINCS+C, see the
//! [WOTS+C documentation](crate::wots_plus_c#security).

use crate::fips205::{ADDRESS_BYTES, AddressType, KeyAddress};
use crate::wots_plus_c::{WotsCHasher, WotsPlusCParams};
use crate::{ChainStep, HASH_BYTES, HashLen, Winternitz, WotsHasher};
use core::gca;
use shake::{ExtendableOutput, Shake256, Update};

/// Size of the counter of WOTS+C in SPHINCS+C in bytes
const COUNTER_BYTES: usize = 4;

/// WOTS+C parameters of SPHINCS+C-128s, whose 2 bits after the last digit are zero bits
pub const SPHINCS_C_128S: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W128);
/// WOTS+C parameters of SPHINCS+C-128f
pub const SPHINCS_C_128F: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W16);
/// WOTS+C parameters of SPHINCS+C-192s, which only requires 2 of the 3 bits after the last digit
/// to be zero
pub const SPHINCS_C_192S: WotsPlusCParams = WotsPlusCParams::new(HashLen::N24, Winternitz::W128)
    .with_zero_bits(2)
    .expect("Digits leave 3 bits of the message digest; qed");
/// WOTS+C parameters of SPHINCS+C-192f
pub const SPHINCS_C_192F: WotsPlusCParams = WotsPlusCParams::new(HashLen::N24, Winternitz::W16);
/// WOTS+C parameters of SPHINCS+C-256s, which only requires 2 of the 4 bits after the last digit
/// to be zero
pub const SPHINCS_C_256S: WotsPlusCParams = WotsPlusCParams::new(HashLen::N32, Winternitz::W64)
    .with_zero_bits(2)
    .expect("Digits leave 4 bits of the message digest; qed");
/// WOTS+C parameters of SPHINCS+C-256f
pub const SPHINCS_C_256F: WotsPlusCParams = WotsPlusCParams::new(HashLen::N32, Winternitz::W16);

/// `PRF`, `F` and `T_len` of FIPS 205 and the message digest of WOTS+C in SPHINCS+C with SHAKE for
/// the public seed it was created with
#[derive(Debug, Clone)]
pub struct ShakeHasher<const N: HashLen> {
    public_seed: [u8; HASH_BYTES::<N>],
}

impl<const N: HashLen> WotsHasher<N> for ShakeHasher<N> {
    type KeyAddress = KeyAddress;
    type SecretSeed = [u8; HASH_BYTES::<N>];

    #[inline]
    fn chain_secrets<const CHAINS: usize>(
        &self,
        secret_seed: &Self::SecretSeed,
        key: &KeyAddress,
    ) -> [[u8; HASH_BYTES::<N>]; CHAINS] {
        let mut secrets = [[0; HASH_BYTES::<N>]; CHAINS];
        for (chain, secret) in (0..).zip(&mut secrets) {
            *secret = self.hash(&key.full(AddressType::ChainSecret, chain, 0), secret_seed);
        }
        secrets
    }

    #[inline]
    fn chain_step(&self, step: &ChainStep<'_, KeyAddress, N>) -> [u8; HASH_BYTES::<N>] {
        let address = step.key.full(
            AddressType::ChainStep,
            u32::from(u16::from(step.chain)),
            u32::from(u8::from(step.position)),
        );
        self.hash(&address, &step.value)
    }

    #[inline]
    fn compress_public_key<const CHAINS: usize>(
        &self,
        key: &KeyAddress,
        chain_ends: &[[u8; HASH_BYTES::<N>]; CHAINS],
    ) -> [u8; HASH_BYTES::<N>] {
        self.hash(
            &key.full(AddressType::PublicKey, 0, 0),
            chain_ends.as_flattened(),
        )
    }
}

impl<const N: HashLen> WotsCHasher<N> for ShakeHasher<N> {
    const RANDOMIZER_BYTES: usize = gca!(COUNTER_BYTES);

    type Message = [u8; HASH_BYTES::<N>];

    /// Counter `attempt + 1`, `u32::MAX` wraps around to the counter 0, which is rejected
    #[inline]
    fn randomizer(
        &self,
        _secret_seed: &Self::SecretSeed,
        _key: &KeyAddress,
        _message: &Self::Message,
        attempt: u32,
    ) -> [u8; COUNTER_BYTES] {
        attempt.wrapping_add(1).to_be_bytes()
    }

    /// Digest of `message` with the counter `randomizer`, `None` for the counter 0
    #[inline]
    fn message_digest(
        &self,
        key: &KeyAddress,
        randomizer: &[u8; COUNTER_BYTES],
        message: &Self::Message,
    ) -> Option<[u8; HASH_BYTES::<N>]> {
        let counter = u32::from_be_bytes(*randomizer);
        if counter == 0 {
            return None;
        }

        let address = key.full(AddressType::MessageDigest, counter, 0);
        Some(self.hash(&address, message))
    }
}

impl<const N: HashLen> ShakeHasher<N> {
    /// Create a new instance for `public_seed`
    #[inline(always)]
    pub fn new(public_seed: &[u8; HASH_BYTES::<N>]) -> Self {
        Self {
            public_seed: *public_seed,
        }
    }

    /// SHAKE256 of the public seed, `address` and `input` with `n` bytes of output
    #[inline(always)]
    fn hash(&self, address: &[u8; ADDRESS_BYTES], input: &[u8]) -> [u8; HASH_BYTES::<N>] {
        let mut shake = Shake256::default();
        shake.update(&self.public_seed);
        shake.update(address);
        shake.update(input);

        let mut output = [0; HASH_BYTES::<N>];
        shake.finalize_xof_into(&mut output);
        output
    }
}
