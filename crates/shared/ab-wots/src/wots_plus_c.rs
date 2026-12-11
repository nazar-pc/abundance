//! WOTS+C one-time signatures.
//!
//! Instead of appending checksum digits, the signer hashes the message with randomizers of
//! increasing attempt numbers until the digits of the message digest sum up to a fixed target.
//! Increasing any digit of a signature then requires decreasing another one to keep the sum, so a
//! forged signature needs another message and randomizer whose digest has exactly the same digits.
//! The randomizer is a part of the signature, and the verifier rejects message digests whose
//! digits don't sum up to the target.
//!
//! Signing walks exactly `target_sum` chain steps and verification walks the remaining
//! `chains * (w - 1) - target_sum`, so the cost of verification is constant. A target sum above the
//! average makes verification cheaper at the cost of more signing attempts.
//!
//! The message digest can also be required to end with zero bits, at the cost of twice as many
//! signing attempts for every zero bit. Removing chains together with requiring `log2(w)` zero bits
//! for each of them makes signatures smaller, at the cost of `w` times more signing attempts for
//! every removed chain.
//!
//! Digits are read from the least significant bit of each byte of the message digest, and zero
//! bits are the most significant bits of its last bytes. This matches WOTS+C in SPHINCS+C.
//!
//! # Security
//!
//! The verifier only checks bits of the message digest that are digits or zero bits, other bits
//! can be anything. Forging a signature for a message the attacker can't influence therefore takes
//! about `2^(chains * log2(w) + zero_bits)` hash evaluations. That is `2^(8n)` by default, since
//! bits after the last digit are zero bits, unless [`WotsPlusCParams::with_zero_bits()`] leaves
//! some of them unchecked for compatibility with specifications.
//!
//! An attacker who can choose the message and predict randomizers only needs two messages with
//! randomizers whose digests have the same digits, which takes about the square root of that, about
//! `2^(4n)` hash evaluations for `n`-byte digests. Randomizers that are attempt numbers are
//! predictable, so they are only suitable for messages that attackers can't influence, like roots
//! of trees in SPHINCS+C. Otherwise, randomizers must be derived from the secret seed, the key
//! address, the message and the attempt number with a keyed hash, such that attackers can't predict
//! them, and signatures with one key reveal nothing about randomizers of other keys. They must also
//! be long enough that attackers can't guess which of the randomizers that result in valid digests
//! the signer uses: [`MIN_RANDOMIZER_BYTES`] is the minimum for given parameters, and `n` bytes are
//! always enough.
//!
//! The message is typically a hash of what is actually signed. If attackers can influence what is
//! signed and that hash is deterministic, they only need a collision of it, so its output must be
//! twice as long as the security level, or the randomizer must be hashed together with what is
//! actually signed.
//!
//! Signing tries attempts until a message digest is valid, so the time it takes reveals the number
//! of attempts, which doesn't help forging signatures.

mod combinations;
#[cfg(test)]
mod tests;

use crate::chains::{ChainJob, KEYS_CHAINS, compress_public_keys, walk_chains};
use crate::wots_plus_c::combinations::digit_combinations;
use crate::{ChainPosition, HASH_BYTES, HashLen, NUM_LANES, Winternitz, WotsHasher};
use core::marker::ConstParamTy;

/// Hash output length of [`WotsPlusCParams`], usable as a const generic argument
pub const HASH_LEN<const PARAMS: WotsPlusCParams>: HashLen = PARAMS.n;
/// Number of chains of [`WotsPlusCParams`], usable as an array length
pub const CHAINS<const PARAMS: WotsPlusCParams>: usize = usize::from(PARAMS.chains);
/// Size of [`WotsPlusCSignature`] in bytes
pub const SIGNATURE_BYTES<const PARAMS: WotsPlusCParams, const RANDOMIZER_BYTES: usize>: usize =
    RANDOMIZER_BYTES + CHAINS::<PARAMS> * HASH_BYTES::<{ HASH_LEN::<PARAMS> }>;
/// Minimum number of bits of randomizers that attackers can't predict, such that WOTS+C with
/// `PARAMS` keeps its security level when attackers choose the signed messages.
///
/// Forging a signature of a message that attackers can't influence takes about `2^checked_bits`
/// hash evaluations, where `checked_bits` is `chains * log2(w) + zero_bits`. An attacker who
/// chooses messages can instead search for messages with randomizers whose valid digests have the
/// same digits, a birthday search over the `valid_digests` combinations of digits that sum up to
/// the target sum, where every valid digest takes `attempts = 2^checked_bits / valid_digests` hash
/// evaluations on average. Unpredictable randomizers make a collision useless unless the signer
/// happens to use its randomizer, out of the `2^randomizer_bits / attempts` randomizers that result
/// in valid digests of the message. As long as that number is at least `sqrt(valid_digests)`, which
/// is equivalent to `2^randomizer_bits * sqrt(valid_digests)` being at least `2^checked_bits`, such
/// searches with any number of messages and randomizers take about `2^checked_bits` hash
/// evaluations per forged signature or more. This is the smallest number of bits for which that
/// holds.
///
/// It assumes that randomizers are derived from the secret seed, the key address, the message and
/// the attempt number, such that signatures with one key reveal nothing about randomizers of other
/// keys, and that message digests depend on the key address. The number of valid digests is
/// computed exactly with integer arithmetic, and the result is rounded up. Randomizers that
/// attackers can predict, like attempt numbers, don't help regardless of their length. The bound
/// follows from generic attacks like the above, the best of which are within a small constant
/// factor of `2^checked_bits` at the minimum, rather than from a published security proof.
pub const MIN_RANDOMIZER_BITS<const PARAMS: WotsPlusCParams>: u32 = PARAMS.min_randomizer_bits();
/// [`MIN_RANDOMIZER_BITS`] rounded up to bytes, usable as [`WotsCHasher::RANDOMIZER_BYTES`]
pub const MIN_RANDOMIZER_BYTES<const PARAMS: WotsPlusCParams>: usize = {
    let Ok(bytes) = usize::try_from(MIN_RANDOMIZER_BITS::<PARAMS>.div_ceil(u8::BITS)) else {
        panic!("At most 512 bits, which fit into `usize`; qed");
    };
    bytes
};

/// Parameters of WOTS+C.
///
/// Fields can only be set by constructors that check them, such that parameters are always valid:
/// there is at least one chain, digits and zero bits fit into the message digest, the target sum
/// doesn't exceed the largest sum of digits, and removing digits doesn't change the number of
/// checked bits. Constructors are `const` to create parameters for const generic arguments, like
/// `{ WotsPlusCParams::new(n, w).with_zero_bits(2).unwrap() }`, and zero bits and digits don't
/// depend on the order they are called in, but [`Self::with_zero_digits()`] replaces the target
/// sum, so [`Self::with_target_sum()`] should be called last.
///
/// Bits of the message digest that are neither digits nor zero bits are not checked by the
/// verifier. By default every bit is checked: the `8n mod log2(w)` bits after the last digit are
/// zero bits. [`Self::with_zero_bits()`] can leave some of them unchecked, which some
/// specifications do to make signing faster at the cost of security. The security level is
/// `chains * log2(w) + zero_bits` bits, see the [module documentation](self#security).
#[derive(ConstParamTy, Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
pub struct WotsPlusCParams {
    /// Hash output length `n`
    pub mut(self) n: HashLen,
    /// Winternitz parameter `w`
    pub mut(self) w: Winternitz,
    /// Number of chains, one for each digit of the message digest
    pub mut(self) chains: u16,
    /// Sum of digits of a valid message digest
    pub mut(self) target_sum: u16,
    /// Number of bits at the end of a valid message digest that are zero
    pub mut(self) zero_bits: u8,
}

impl WotsPlusCParams {
    /// Parameters with as many chains as there are digits in the message digest, the average sum of
    /// their digits as the target sum, and the `8n mod log2(w)` bits after the last digit as zero
    /// bits, such that every bit of the message digest is checked
    #[inline(always)]
    pub const fn new(n: HashLen, w: Winternitz) -> Self {
        let chains = n.bits() / u16::from(w.digit_bits());
        let Ok(zero_bits) = u8::try_from(n.bits() % u16::from(w.digit_bits())) else {
            panic!("Fewer than `log2(w)` bits after the last digit, which fit into `u8`; qed");
        };

        Self {
            n,
            w,
            chains,
            target_sum: Self::average_sum(chains, w),
            zero_bits,
        }
    }

    /// Replace the target sum with `target_sum`.
    ///
    /// Returns `None` if it exceeds the largest sum of digits.
    #[inline(always)]
    pub const fn with_target_sum(self, target_sum: u16) -> Option<Self> {
        if target_sum > Self::max_sum(self.chains, self.w) {
            return None;
        }

        Some(Self { target_sum, ..self })
    }

    /// Require only `zero_bits` of the `8n mod log2(w)` bits of the message digest after the last
    /// digit to be zero, instead of all of them, replacing the number set by a previous call.
    ///
    /// This is only meant for compatibility with specifications that do it, like SPHINCS+C with
    /// some parameters: every bit that is not required to be zero halves the expected number of
    /// signing attempts, but also lowers the security level by a bit. Zero bits are always the last
    /// bits of the message digest, so with digits removed by [`Self::with_zero_digits()`], the
    /// unchecked bits are the ones right after the last remaining digit instead, but their number
    /// is the same.
    ///
    /// Returns `None` if `zero_bits` exceeds the number of bits after the last digit.
    #[inline(always)]
    pub const fn with_zero_bits(self, zero_bits: u8) -> Option<Self> {
        let bits_after_digits = self
            .n
            .bits()
            .checked_sub(Self::digit_bits(self.chains, self.w))
            .expect("Digits fit into the message digest (guaranteed by constructors); qed");
        let leftover_bits = bits_after_digits % u16::from(self.w.digit_bits());
        if u16::from(zero_bits) > leftover_bits {
            return None;
        }
        // Bits of removed digits stay checked as zero bits
        let zero_bits = bits_after_digits - leftover_bits + u16::from(zero_bits);
        let Ok(zero_bits) = u8::try_from(zero_bits) else {
            panic!("At most `n * 8 - log2(w)` zero bits, which fit into `u8`; qed");
        };

        Some(Self { zero_bits, ..self })
    }

    /// Remove `digits` chains and require their `digits * log2(w)` bits of the message digest to
    /// be zero, the target sum is replaced with the average sum of digits of the remaining chains.
    ///
    /// The security level stays the same, signatures are smaller and every removed chain makes the
    /// expected number of signing attempts `w` times larger.
    ///
    /// Returns `None` if no chains would remain.
    #[inline(always)]
    pub const fn with_zero_digits(self, digits: u16) -> Option<Self> {
        let Some(chains) = self.chains.checked_sub(digits) else {
            return None;
        };
        if chains == 0 {
            return None;
        }
        // Bits of removed digits become zero bits, so digits and zero bits still fit into the
        // message digest, and at least one digit remains
        let zero_bits = u16::from(self.zero_bits) + Self::digit_bits(digits, self.w);
        let Ok(zero_bits) = u8::try_from(zero_bits) else {
            panic!("At most `n * 8 - log2(w)` zero bits, which fit into `u8`; qed");
        };

        Some(Self {
            chains,
            target_sum: Self::average_sum(chains, self.w),
            zero_bits,
            ..self
        })
    }

    /// Number of bits of `digits` digits, which must not exceed the number of chains of valid
    /// parameters
    #[inline(always)]
    const fn digit_bits(digits: u16, w: Winternitz) -> u16 {
        digits
            .checked_mul(u16::from(w.digit_bits()))
            .expect("Digits fit into the message digest of at most 256 bits; qed")
    }

    /// Largest sum of digits of `chains` chains, which must not exceed the number of chains of
    /// valid parameters
    #[inline(always)]
    const fn max_sum(chains: u16, w: Winternitz) -> u16 {
        chains.checked_mul(u16::from(w.max_digit())).expect(
            "Digits fit into the message digest of at most 256 bits, so there are at most \
            `256 / log2(w)` digits and their sum is at most `32 * 255`; qed",
        )
    }

    /// Average sum of digits of `chains` chains, rounded up like in SPHINCS+C, `chains` must not
    /// exceed the number of chains of valid parameters
    #[inline(always)]
    const fn average_sum(chains: u16, w: Winternitz) -> u16 {
        let max_sum = Self::max_sum(chains, w);
        max_sum - max_sum / 2
    }

    /// See [`MIN_RANDOMIZER_BITS`]
    const fn min_randomizer_bits(self) -> u32 {
        let checked_bits =
            u32::from(Self::digit_bits(self.chains, self.w)) + u32::from(self.zero_bits);
        let Some(valid_digests_log2) =
            digit_combinations(self.chains, self.w, self.target_sum).ilog2()
        else {
            panic!(
                "The target sum doesn't exceed the largest sum of digits (guaranteed by \
                constructors), so at least one combination of digits has it; qed"
            );
        };

        // The work of the attack is `2^randomizer_bits * sqrt(valid_digests)`, which must be at
        // least `2^checked_bits`. The logarithm is rounded down, which only ever increases the
        // result.
        (2 * checked_bits)
            .checked_sub(valid_digests_log2)
            .expect("There are at most `2^digit_bits` combinations of digits; qed")
            .div_ceil(2)
    }
}

/// Digits of a message digest, or `None` if the digest is not valid: it doesn't end with
/// [`WotsPlusCParams::zero_bits`] zero bits or its digits don't sum up to
/// [`WotsPlusCParams::target_sum`]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
fn digits<const PARAMS: WotsPlusCParams>(
    digest: &[u8; HASH_BYTES::<{ HASH_LEN::<PARAMS> }>],
) -> Option<[ChainPosition; CHAINS::<PARAMS>]> {
    let zero_bits = u32::from(PARAMS.zero_bits);
    let zero_bytes = usize::try_from(zero_bits / u8::BITS)
        .expect("At most 255 / 8 zero bytes, which fit into `usize`; qed");
    let zero_high_bits = zero_bits % u8::BITS;
    let (digest, zero_tail) = digest
        .split_at_checked(digest.len() - zero_bytes)
        .expect("Zero bits fit into the digest (guaranteed by `WotsPlusCParams`); qed");
    if zero_tail.iter().any(|&byte| byte != 0) {
        return None;
    }
    if zero_high_bits > 0
        && let Some(&last_byte) = digest.last()
        && last_byte >> (u8::BITS - zero_high_bits) != 0
    {
        return None;
    }

    let digit_bits = u32::from(PARAMS.w.digit_bits());
    let max_digit = PARAMS.w.max_digit();

    let mut digits = [ChainPosition::START; CHAINS::<PARAMS>];
    // Bits that were read from the digest, but not yet consumed by digits, are in the lowest
    // `buffer_bits` bits of `buffer`
    let mut buffer = 0;
    let mut buffer_bits = 0;
    let mut digest_bytes = digest.iter();
    let mut sum = 0;
    for digit in &mut digits {
        if buffer_bits < digit_bits {
            // Digits fit into the digest (guaranteed by `WotsPlusCParams`), so the default is never
            // used, but the compiler can't prove it, so it is used to avoid a panicking branch
            let byte = digest_bytes.next().copied().unwrap_or_default();
            buffer |= u16::from(byte) << buffer_bits;
            buffer_bits += u8::BITS;
        }
        let value =
            u8::try_from(buffer & u16::from(max_digit)).expect("Masked by the largest digit; qed");
        buffer >>= digit_bits;
        buffer_bits -= digit_bits;

        *digit = ChainPosition::from_digit(value);
        sum += u32::from(value);
    }

    (sum == u32::from(PARAMS.target_sum)).then_some(digits)
}

/// Randomizer of a signing attempt and the message digest, which is `None` if the randomizer is not
/// valid, see [`WotsCHasher::signing_attempts()`]
pub type SigningAttempt<const N: HashLen, const RANDOMIZER_BYTES: usize> =
    ([u8; RANDOMIZER_BYTES], Option<[u8; HASH_BYTES::<N>]>);

/// Hash function of WOTS+C, in addition to [`WotsHasher`].
///
/// WOTS+C doesn't sign the message itself, but a digest of the message and a randomizer, whose
/// digits must sum up to a fixed target. The signer tries attempts `0, 1, 2, ...` until the digest
/// of an attempt is valid, and the randomizer of that attempt becomes a part of the signature, from
/// which the verifier computes the same digest:
/// * [`Self::randomizer()`] derives the randomizer of an attempt: the attempt number itself is only
///   suitable for messages that attackers can't influence, otherwise it must be derived from the
///   secret seed, the key address, the message and the attempt number, see the [module
///   documentation](self#security)
/// * [`Self::message_digest()`] hashes the message and the randomizer into the digest that is
///   signed, separated from all hash calls of [`WotsHasher`] the same way they are separated from
///   each other
///
/// The expected number of signing attempts is the inverse of the probability that a digest is
/// valid, for example about 66 with `n = 16` and `w = 16`, and about 1600 with `n = 16`, `w = 128`
/// and 2 zero bits (SPHINCS+C-128s). Verification computes a single digest. Hashers that can hash
/// many inputs at once should override [`Self::signing_attempts()`].
pub trait WotsCHasher<const N: HashLen>: WotsHasher<N> {
    /// Size of the randomizer in bytes, at least [`MIN_RANDOMIZER_BYTES`] for randomizers derived
    /// from the secret seed
    const RANDOMIZER_BYTES: usize;

    /// Message to sign, typically a hash of the actual message, see the
    /// [module documentation](self#security) about its length
    type Message: ?Sized;

    /// Randomizer of attempt `attempt` of signing `message` with the key at `key`
    fn randomizer(
        &self,
        secret_seed: &Self::SecretSeed,
        key: &Self::KeyAddress,
        message: &Self::Message,
        attempt: u32,
    ) -> [u8; Self::RANDOMIZER_BYTES];

    /// Digest of `message` with `randomizer` signed by the key at `key`, or `None` if the
    /// randomizer is not valid.
    ///
    /// The signer skips attempts with invalid randomizers and the verifier rejects signatures with
    /// them, which allows hashers to reserve randomizers, like the counter 0 of SPHINCS+C.
    fn message_digest(
        &self,
        key: &Self::KeyAddress,
        randomizer: &[u8; Self::RANDOMIZER_BYTES],
        message: &Self::Message,
    ) -> Option<[u8; HASH_BYTES::<N>]>;

    /// Randomizers and message digests of [`WotsHasher::LANES`] attempts of signing `message` with
    /// the key at `key`.
    ///
    /// Attempts of the last batch can exceed the maximum number of attempts and repeat `u32::MAX`,
    /// results of such attempts are ignored.
    ///
    /// The default implementation calls [`Self::randomizer()`] and [`Self::message_digest()`] for
    /// each attempt. An override must return the same.
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn signing_attempts(
        &self,
        secret_seed: &Self::SecretSeed,
        key: &Self::KeyAddress,
        message: &Self::Message,
        attempts: &[u32; NUM_LANES::<N, Self>],
        scratch: &mut Self::Scratch,
    ) -> [SigningAttempt<N, { Self::RANDOMIZER_BYTES }>; NUM_LANES::<N, Self>] {
        let _: &mut _ = scratch;
        let mut results = [([0; Self::RANDOMIZER_BYTES], None); NUM_LANES::<N, Self>];
        for ((randomizer, digest), &attempt) in results.iter_mut().zip(attempts) {
            *randomizer = self.randomizer(secret_seed, key, message, attempt);
            *digest = self.message_digest(key, randomizer, message);
        }
        results
    }
}

/// WOTS+C signature
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct WotsPlusCSignature<const PARAMS: WotsPlusCParams, const RANDOMIZER_BYTES: usize> {
    /// Randomizer of the message digest
    pub randomizer: [u8; RANDOMIZER_BYTES],
    /// Chain values at positions of digits of the message digest
    pub chains: [[u8; HASH_BYTES::<{ HASH_LEN::<PARAMS> }>]; CHAINS::<PARAMS>],
}

impl<const PARAMS: WotsPlusCParams, const RANDOMIZER_BYTES: usize>
    WotsPlusCSignature<PARAMS, RANDOMIZER_BYTES>
{
    /// View signature as bytes
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; SIGNATURE_BYTES::<PARAMS, RANDOMIZER_BYTES>] {
        const { Self::assert_layout() };

        // SAFETY: `#[repr(C)]` struct whose fields are arrays of bytes, so it has the size of
        // `SIGNATURE_BYTES` bytes and alignment of 1 (asserted above) and no padding
        unsafe { &*(&raw const *self).cast::<[u8; SIGNATURE_BYTES::<PARAMS, RANDOMIZER_BYTES>]>() }
    }

    /// View bytes as a signature
    #[inline(always)]
    pub const fn from_bytes(bytes: &[u8; SIGNATURE_BYTES::<PARAMS, RANDOMIZER_BYTES>]) -> &Self {
        const { Self::assert_layout() };

        // SAFETY: `#[repr(C)]` struct whose fields are arrays of bytes, so it has the size of
        // `SIGNATURE_BYTES` bytes and alignment of 1 (asserted above), no padding and every bit
        // pattern is valid
        unsafe { &*(&raw const *bytes).cast::<Self>() }
    }

    /// Size of the signature is the sum of sizes of its fields with alignment of 1, such that it
    /// can be viewed as bytes
    const fn assert_layout() {
        assert!(size_of::<Self>() == SIGNATURE_BYTES::<PARAMS, RANDOMIZER_BYTES>);
        assert!(align_of::<Self>() == 1);
    }
}

/// WOTS+C one-time signature scheme with parameters `PARAMS`
#[derive(Debug, Clone)]
pub struct WotsPlusC<const PARAMS: WotsPlusCParams, Hasher> {
    hasher: Hasher,
}

impl<const PARAMS: WotsPlusCParams, Hasher> WotsPlusC<PARAMS, Hasher>
where
    Hasher: WotsCHasher<{ HASH_LEN::<PARAMS> }>,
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
    ) -> [u8; HASH_BYTES::<{ HASH_LEN::<PARAMS> }>] {
        let secrets = self
            .hasher
            .chain_secrets::<{ CHAINS::<PARAMS> }>(secret_seed, key);
        let mut jobs = ChainJob::for_key(
            key,
            &secrets,
            &[ChainPosition::START; _],
            &[ChainPosition::end(PARAMS.w); _],
        );
        walk_chains(&self.hasher, jobs.each_mut());

        self.hasher
            .compress_public_key(key, &jobs.map(|job| job.value))
    }

    /// Sign `message` with the one-time key at `key`.
    ///
    /// Signing hashes `message` with randomizers of up to `max_attempts` attempts, and returns
    /// `None` if none of them resulted in a valid message digest. The key must not be used to sign
    /// any other message.
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn sign(
        &self,
        secret_seed: &Hasher::SecretSeed,
        key: &Hasher::KeyAddress,
        message: &Hasher::Message,
        max_attempts: u32,
    ) -> Option<WotsPlusCSignature<PARAMS, { Hasher::RANDOMIZER_BYTES }>> {
        let mut scratch = Hasher::Scratch::default();
        let mut first_attempt = 0;
        while first_attempt < max_attempts {
            let mut attempts = [first_attempt; NUM_LANES::<{ HASH_LEN::<PARAMS> }, Hasher>];
            let mut next_attempt = first_attempt;
            for attempt in &mut attempts {
                *attempt = next_attempt;
                next_attempt = next_attempt.saturating_add(1);
            }
            first_attempt = next_attempt;

            let results =
                self.hasher
                    .signing_attempts(secret_seed, key, message, &attempts, &mut scratch);

            for (&attempt, (randomizer, digest)) in attempts.iter().zip(&results) {
                if attempt >= max_attempts {
                    return None;
                }
                let Some(digits) = digest.as_ref().and_then(digits::<PARAMS>) else {
                    continue;
                };

                let secrets = self
                    .hasher
                    .chain_secrets::<{ CHAINS::<PARAMS> }>(secret_seed, key);
                let mut jobs =
                    ChainJob::for_key(key, &secrets, &[ChainPosition::START; _], &digits);
                walk_chains(&self.hasher, jobs.each_mut());

                return Some(WotsPlusCSignature {
                    randomizer: *randomizer,
                    chains: jobs.map(|job| job.value),
                });
            }
        }

        None
    }

    /// Public key of the one-time key at `key` that `signature` of `message` is valid for.
    ///
    /// Returns `None` if the randomizer or the message digest is not valid, any other invalid
    /// signature results in an unrelated public key.
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn public_key_from_signature(
        &self,
        key: &Hasher::KeyAddress,
        message: &Hasher::Message,
        signature: &WotsPlusCSignature<PARAMS, { Hasher::RANDOMIZER_BYTES }>,
    ) -> Option<[u8; HASH_BYTES::<{ HASH_LEN::<PARAMS> }>]> {
        let digest = self
            .hasher
            .message_digest(key, &signature.randomizer, message)?;
        let digits = digits::<PARAMS>(&digest)?;

        let mut jobs = ChainJob::for_key(
            key,
            &signature.chains,
            &digits,
            &[ChainPosition::end(PARAMS.w); _],
        );
        walk_chains(&self.hasher, jobs.each_mut());

        Some(
            self.hasher
                .compress_public_key(key, &jobs.map(|job| job.value)),
        )
    }

    /// Public keys that `NUM` signatures are valid for, each given as a tuple of a key address,
    /// a message and its signature, see [`Self::public_key_from_signature()`].
    ///
    /// Chain steps of all signatures are hashed together, which keeps [`WotsHasher::LANES`] busy
    /// until the last few steps instead of the last few steps of every signature.
    ///
    /// Chain values of all signatures are on the stack several times, so a large `NUM` needs a
    /// large stack. Batches of a few multiples of [`WotsHasher::LANES`] signatures already keep
    /// lanes busy.
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn public_keys_from_signatures<const NUM: usize>(
        &self,
        signatures: &[(
            &Hasher::KeyAddress,
            &Hasher::Message,
            &WotsPlusCSignature<PARAMS, { Hasher::RANDOMIZER_BYTES }>,
        ); NUM],
    ) -> [Option<[u8; HASH_BYTES::<{ HASH_LEN::<PARAMS> }>]>; NUM] {
        // Chains of signatures with invalid randomizers or message digests are already at their
        // ends and are not walked
        let mut jobs = signatures.each_ref().map(|&(key, _message, signature)| {
            ChainJob::for_key(
                key,
                &signature.chains,
                &[ChainPosition::end(PARAMS.w); _],
                &[ChainPosition::end(PARAMS.w); _],
            )
        });
        let mut valid = [false; NUM];
        for ((signature_jobs, &(key, message, signature)), valid) in
            jobs.iter_mut().zip(signatures).zip(&mut valid)
        {
            let digits = self
                .hasher
                .message_digest(key, &signature.randomizer, message)
                .as_ref()
                .and_then(digits::<PARAMS>);
            if let Some(digits) = digits {
                *signature_jobs = ChainJob::for_key(
                    key,
                    &signature.chains,
                    &digits,
                    &[ChainPosition::end(PARAMS.w); _],
                );
                *valid = true;
            }
        }
        walk_chains::<_, _, { KEYS_CHAINS::<{ CHAINS::<PARAMS> }, NUM> }>(
            &self.hasher,
            array_reshape::flatten(jobs.each_mut().map(<[_; _]>::each_mut)),
        );

        // Public keys of signatures with invalid randomizers or message digests are compressed too,
        // but not returned
        let public_keys = compress_public_keys(
            &self.hasher,
            &signatures.each_ref().map(|&(key, ..)| key),
            &jobs.map(|signature_jobs| signature_jobs.map(|job| job.value)),
        );
        let mut results = [None; NUM];
        for ((result, public_key), valid) in results.iter_mut().zip(public_keys).zip(valid) {
            if valid {
                *result = Some(public_key);
            }
        }
        results
    }

    /// Verify `signature` of `message` by the one-time key at `key` with `public_key`
    #[inline]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn verify(
        &self,
        public_key: &[u8; HASH_BYTES::<{ HASH_LEN::<PARAMS> }>],
        key: &Hasher::KeyAddress,
        message: &Hasher::Message,
        signature: &WotsPlusCSignature<PARAMS, { Hasher::RANDOMIZER_BYTES }>,
    ) -> bool {
        self.public_key_from_signature(key, message, signature)
            .is_some_and(|computed_public_key| computed_public_key == *public_key)
    }
}
