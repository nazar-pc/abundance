//! WOTS+ one-time signatures.
//!
//! A message of `n` bytes is split into `len1` digits, followed by `len2` checksum digits of the
//! sum of `w - 1 - d` over all message digits `d`, which decreases whenever any message digit
//! increases. Increasing a message digit of a signature therefore requires decreasing a checksum
//! digit, which is as hard as finding a hash preimage.
//!
//! Message digits are read from the most significant bit of each byte, checksum digits are the
//! checksum in base `w`, most significant digit first. When `log2(w)` doesn't divide the message
//! length in bits, the message is padded with zero bits. This matches WOTS+ in FIPS 205, which only
//! uses `w = 16`.

#[cfg(test)]
mod tests;

use crate::chains::{ChainJob, KEYS_CHAINS, compress_public_keys, walk_chains};
use crate::{ChainPosition, HASH_BYTES, HashLen, Winternitz, WotsHasher};
use transparent_wrapper::TransparentWrapper;

/// Number of message digits `len1`
pub const MESSAGE_CHAINS<const N: HashLen, const W: Winternitz>: usize =
    usize::from(N.bits()).div_ceil(usize::from(W.digit_bits()));
/// Number of checksum digits `len2`, enough to represent the largest checksum `len1 * (w - 1)`
pub const CHECKSUM_CHAINS<const N: HashLen, const W: Winternitz>: usize = {
    let mut max_checksum = MESSAGE_CHAINS::<N, W> * usize::from(W.max_digit());
    let mut chains = 0;
    while max_checksum > 0 {
        max_checksum >>= W.digit_bits();
        chains += 1;
    }
    chains
};
/// Total number of chains `len`
pub const CHAINS<const N: HashLen, const W: Winternitz>: usize =
    MESSAGE_CHAINS::<N, W> + CHECKSUM_CHAINS::<N, W>;
/// Size of [`WotsPlusSignature`] in bytes
pub const SIGNATURE_BYTES<const N: HashLen, const W: Winternitz>: usize =
    CHAINS::<N, W> * HASH_BYTES::<N>;

/// Message digits followed by checksum digits of `message`
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
fn digits<const N: HashLen, const W: Winternitz>(
    message: &[u8; HASH_BYTES::<N>],
) -> [ChainPosition; CHAINS::<N, W>] {
    let digit_bits = u32::from(W.digit_bits());
    let max_digit = W.max_digit();

    let mut digits = [ChainPosition::START; CHAINS::<N, W>];
    let (message_digits, checksum_digits) = digits
        .split_first_chunk_mut::<{ MESSAGE_CHAINS::<N, W> }>()
        .expect("Checksum digits follow message digits; qed");

    // Bits that were read from the message, but not yet consumed by digits, are in the lowest
    // `buffer_bits` bits of `buffer`
    let mut buffer = 0;
    let mut buffer_bits = 0;
    let mut message_bytes = message.iter();
    let mut checksum = 0;
    for digit in message_digits {
        if buffer_bits < digit_bits {
            // Zero padding after the end of the message
            let byte = message_bytes.next().copied().unwrap_or_default();
            buffer = (buffer << u8::BITS) | u16::from(byte);
            buffer_bits += u8::BITS;
        }
        buffer_bits -= digit_bits;
        let value = u8::try_from((buffer >> buffer_bits) & u16::from(max_digit))
            .expect("Masked by the largest digit; qed");
        buffer &= (1 << buffer_bits) - 1;

        *digit = ChainPosition::from_digit(value);
        checksum += u32::from(max_digit - value);
    }

    for digit in checksum_digits.iter_mut().rev() {
        *digit = ChainPosition::from_digit(
            u8::try_from(checksum & u32::from(max_digit))
                .expect("Masked by the largest digit; qed"),
        );
        checksum >>= digit_bits;
    }

    digits
}

/// WOTS+ signature
#[derive(Debug, Clone, Copy, PartialEq, Eq, TransparentWrapper)]
#[repr(C)]
pub struct WotsPlusSignature<const N: HashLen, const W: Winternitz> {
    /// Chain values at positions of message digits, followed by those of checksum digits
    pub chains: [[u8; HASH_BYTES::<N>]; CHAINS::<N, W>],
}

impl<const N: HashLen, const W: Winternitz> WotsPlusSignature<N, W> {
    /// View signature as bytes
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; SIGNATURE_BYTES::<N, W>] {
        array_reshape::flatten_ref(transparent_wrapper::peel_ref(self))
    }

    /// View bytes as a signature
    #[inline(always)]
    pub const fn from_bytes(bytes: &[u8; SIGNATURE_BYTES::<N, W>]) -> &Self {
        transparent_wrapper::wrap_ref(array_reshape::unflatten_ref(bytes))
    }
}

/// WOTS+ one-time signature scheme with hash output length `N` and Winternitz parameter `W`
#[derive(Debug, Clone)]
pub struct WotsPlus<const N: HashLen, const W: Winternitz, Hasher> {
    hasher: Hasher,
}

impl<const N: HashLen, const W: Winternitz, Hasher> WotsPlus<N, W, Hasher>
where
    Hasher: WotsHasher<N>,
{
    /// Create a new instance
    #[inline(always)]
    pub const fn new(hasher: Hasher) -> Self {
        Self { hasher }
    }

    /// Public key of the one-time key at `key`
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn public_key(
        &self,
        secret_seed: &Hasher::SecretSeed,
        key: &Hasher::KeyAddress,
    ) -> [u8; HASH_BYTES::<N>] {
        let secrets = self
            .hasher
            .chain_secrets::<{ CHAINS::<N, W> }>(secret_seed, key);
        let mut jobs = ChainJob::for_key(
            key,
            &secrets,
            &[ChainPosition::START; _],
            &[ChainPosition::end(W); _],
        );
        walk_chains(&self.hasher, jobs.each_mut());

        self.hasher
            .compress_public_key(key, &jobs.map(|job| job.value))
    }

    /// Sign `message` with the one-time key at `key`.
    ///
    /// The key must not be used to sign any other message.
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn sign(
        &self,
        secret_seed: &Hasher::SecretSeed,
        key: &Hasher::KeyAddress,
        message: &[u8; HASH_BYTES::<N>],
    ) -> WotsPlusSignature<N, W> {
        let secrets = self
            .hasher
            .chain_secrets::<{ CHAINS::<N, W> }>(secret_seed, key);
        let mut jobs = ChainJob::for_key(
            key,
            &secrets,
            &[ChainPosition::START; _],
            &digits::<N, W>(message),
        );
        walk_chains(&self.hasher, jobs.each_mut());

        WotsPlusSignature {
            chains: jobs.map(|job| job.value),
        }
    }

    /// Public key of the one-time key at `key` that `signature` of `message` is valid for.
    ///
    /// An invalid signature results in an unrelated public key.
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn public_key_from_signature(
        &self,
        key: &Hasher::KeyAddress,
        message: &[u8; HASH_BYTES::<N>],
        signature: &WotsPlusSignature<N, W>,
    ) -> [u8; HASH_BYTES::<N>] {
        let mut jobs = ChainJob::for_key(
            key,
            &signature.chains,
            &digits::<N, W>(message),
            &[ChainPosition::end(W); _],
        );
        walk_chains(&self.hasher, jobs.each_mut());

        self.hasher
            .compress_public_key(key, &jobs.map(|job| job.value))
    }

    /// Public keys that `NUM` signatures are valid for, each given as a tuple of a key address,
    /// a message and its signature, see [`Self::public_key_from_signature()`].
    ///
    /// Chain steps of all signatures are hashed together, which keeps [`WotsHasher::LANES`] busy
    /// until the last few steps instead of the last few steps of every signature, and public keys
    /// are compressed in batches of [`WotsHasher::LANES`] too.
    ///
    /// Chain values of all signatures are on the stack several times, so a large `NUM` needs a
    /// large stack. Batches of a few multiples of [`WotsHasher::LANES`] signatures already keep
    /// lanes busy.
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn public_keys_from_signatures<const NUM: usize>(
        &self,
        signatures: &[(
            &Hasher::KeyAddress,
            &[u8; HASH_BYTES::<N>],
            &WotsPlusSignature<N, W>,
        ); NUM],
    ) -> [[u8; HASH_BYTES::<N>]; NUM] {
        let mut jobs = signatures.each_ref().map(|&(key, message, signature)| {
            ChainJob::for_key(
                key,
                &signature.chains,
                &digits::<N, W>(message),
                &[ChainPosition::end(W); _],
            )
        });
        walk_chains::<_, _, { KEYS_CHAINS::<{ CHAINS::<N, W> }, NUM> }>(
            &self.hasher,
            array_reshape::flatten(jobs.each_mut().map(<[_; _]>::each_mut)),
        );

        compress_public_keys(
            &self.hasher,
            &signatures.each_ref().map(|&(key, ..)| key),
            &jobs.map(|signature_jobs| signature_jobs.map(|job| job.value)),
        )
    }

    /// Verify `signature` of `message` by the one-time key at `key` with `public_key`
    #[inline]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn verify(
        &self,
        public_key: &[u8; HASH_BYTES::<N>],
        key: &Hasher::KeyAddress,
        message: &[u8; HASH_BYTES::<N>],
        signature: &WotsPlusSignature<N, W>,
    ) -> bool {
        self.public_key_from_signature(key, message, signature) == *public_key
    }
}
