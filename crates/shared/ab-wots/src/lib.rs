//! Generic high-performance WOTS+ and WOTS+C hash-based one-time signatures.
//!
//! Winternitz one-time signatures are built from hash chains: a secret value is hashed `w - 1`
//! times, where `w` is the Winternitz parameter, and the public key is a hash of the ends of all
//! chains. A message is split into base `w` digits, and the signature for digit `d` is the value at
//! position `d` of the corresponding chain. The verifier hashes each signature value the remaining
//! `w - 1 - d` times and compares the hash of the resulting chain ends with the public key.
//!
//! Anyone can hash a signature value further, which turns digit `d` into any larger digit, so the
//! digits of a valid signature must be impossible to increase without decreasing others:
//! * [WOTS+](wots_plus) appends checksum digits that decrease whenever message digits increase
//! * [WOTS+C](wots_plus_c) hashes the message with different randomizers until its digits sum up to
//!   a fixed target, which removes the checksum chains and makes verification cost constant
//!
//! Both schemes are generic over the Winternitz parameter ([`Winternitz`]), the hash output length
//! ([`HashLen`]) and the hash functions ([`WotsHasher`],
//! [`WotsCHasher`](wots_plus_c::WotsCHasher)), whose documentation explains what implementations
//! have to do.
//!
//! Chains are independent, so hashers that can hash many inputs at once (like BLAKE3 with SIMD)
//! declare it with [`WotsHasher::LANES`], and chains are walked in batches that keep all lanes
//! busy.
//!
//! `examples/blake3` in the repository implements a SIMD-accelerated hasher with BLAKE3 and shows
//! how to sign and verify with both schemes.
//!
//! Instantiations of specifications are behind optional features: `sha2` enables WOTS+ of FIPS 205
//! (SLH-DSA) with SHA2 in the `sha2` module, `shake` enables WOTS+ of FIPS 205 and WOTS+C of
//! SPHINCS+C with SHAKE in the `shake` module. No features are enabled by default, without them the
//! crate doesn't depend on any hash function implementation.
//!
//! Does not require a standard library (`no_std`) or an allocator, never panics (as long as the
//! hasher doesn't).
//!
//! # Security
//!
//! Each key must only ever sign one message. Signing two different messages with the same key
//! reveals values at lower positions of some chains, which allows forging signatures. Signing is
//! deterministic, so signing the same message again produces the same signature and is harmless.
//! Keys are derived from a secret seed, so preventing reuse is up to the caller.
//!
//! A key is identified by its address ([`WotsHasher::KeyAddress`]), which must be unique across
//! everything a secret seed is used for, not just among keys of the same scheme and parameters.
//! Chain secrets and chain steps typically only depend on the address, chain index and position, so
//! a signature with one Winternitz parameter or scheme reveals chain values of a key with the same
//! address with any other, which again allows forging signatures.
//!
//! Signed messages are `n` bytes, typically hashes of the actual messages. Forging a signature for
//! a message the attacker can't influence takes about `2^(8n)` hash evaluations, but an attacker
//! who can choose the message that is signed only needs two messages with equal hashes, which
//! takes about `2^(4n)` hash evaluations. Messages that attackers can influence must therefore be
//! hashed with a value they can't predict, like a randomizer derived from the secret seed, or `n`
//! must be twice the security level.
//!
//! Chain secrets and values of chains below the signed positions are secret. Their copies on the
//! stack and in [`WotsHasher::Scratch`] are not cleared after use. Key generation and signing only
//! branch on and index memory with the message, addresses and parameters, which are public, except
//! that WOTS+C signing also depends on which attempts result in valid message digests, see
//! [WOTS+C](wots_plus_c#security). Hashers decide whether hashing itself is constant time.

#![no_std]
#![expect(incomplete_features, reason = "generic_const_*")]
#![feature(
    associated_type_defaults,
    const_cmp,
    const_convert,
    const_trait_impl,
    derive_const,
    gca_const_items,
    gca_macroless_args,
    gca_min_const_items,
    generic_const_items,
    min_adt_const_params,
    mut_restriction
)]

mod chains;
#[cfg(any(feature = "sha2", feature = "shake"))]
pub mod fips205;
#[cfg(feature = "sha2")]
pub mod sha2;
#[cfg(feature = "shake")]
pub mod shake;
pub mod wots_plus;
pub mod wots_plus_c;

use core::fmt;
use core::marker::ConstParamTy;

/// Hash output length in bytes, usable as an array length
pub const HASH_BYTES<const N: HashLen>: usize = usize::from(u8::from(N));
/// [`WotsHasher::LANES`] as `usize`, the length of arrays that batch methods of hashers take and
/// return
pub const NUM_LANES<const N: HashLen, Hasher: WotsHasher<N> + ?Sized>: usize =
    usize::from(u8::from(Hasher::LANES));

/// Hash output length `n`, which is the size of every chain value and public key
#[derive(ConstParamTy, Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u8)]
pub enum HashLen {
    /// 16 bytes, NIST security category 1
    N16 = 16,
    /// 24 bytes, NIST security category 3
    N24 = 24,
    /// 32 bytes, NIST security category 5
    N32 = 32,
}

const impl From<HashLen> for u8 {
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    fn from(value: HashLen) -> Self {
        value as u8
    }
}

impl HashLen {
    /// Hash output length in bits
    #[inline(always)]
    pub const fn bits(self) -> u16 {
        u16::from(u8::from(self)) * 8
    }
}

/// Winternitz parameter `w`: the base of message digits and the number of positions in each chain
#[derive(ConstParamTy, Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u16)]
pub enum Winternitz {
    /// Digits of 1 bit
    W2 = 2,
    /// Digits of 2 bits
    W4 = 4,
    /// Digits of 3 bits
    W8 = 8,
    /// Digits of 4 bits
    W16 = 16,
    /// Digits of 5 bits
    W32 = 32,
    /// Digits of 6 bits
    W64 = 64,
    /// Digits of 7 bits
    W128 = 128,
    /// Digits of 8 bits
    W256 = 256,
}

const impl From<Winternitz> for u16 {
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    fn from(value: Winternitz) -> Self {
        value as u16
    }
}

impl Winternitz {
    /// Number of bits in each digit, `log2(w)`
    #[inline(always)]
    pub const fn digit_bits(self) -> u8 {
        match self {
            Self::W2 => 1,
            Self::W4 => 2,
            Self::W8 => 3,
            Self::W16 => 4,
            Self::W32 => 5,
            Self::W64 => 6,
            Self::W128 => 7,
            Self::W256 => 8,
        }
    }

    /// The largest digit `w - 1`, which is also the position of the end of each chain
    #[inline(always)]
    pub const fn max_digit(self) -> u8 {
        u8::MAX >> (u8::BITS - u32::from(self.digit_bits()))
    }
}

/// Number of independent hash inputs a hasher processes together, for example in SIMD lanes
#[derive(ConstParamTy, Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
#[repr(u8)]
pub enum Lanes {
    /// 1 lane
    L1 = 1,
    /// 2 lanes
    L2 = 2,
    /// 4 lanes
    L4 = 4,
    /// 8 lanes
    L8 = 8,
    /// 16 lanes
    L16 = 16,
    /// 32 lanes
    L32 = 32,
    /// 64 lanes
    L64 = 64,
}

const impl From<Lanes> for u8 {
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    fn from(value: Lanes) -> Self {
        value as u8
    }
}

/// Index of a chain within a one-time key
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq)]
pub struct ChainIndex(u16);

const impl From<ChainIndex> for u16 {
    #[inline(always)]
    fn from(value: ChainIndex) -> Self {
        value.0
    }
}

impl ChainIndex {
    #[inline(always)]
    const fn new(index: u16) -> Self {
        Self(index)
    }
}

/// Position within a chain, from `0` for the chain secret to `w - 1` for the chain end
#[derive(Debug, Clone, Copy)]
#[derive_const(PartialEq, Eq, PartialOrd, Ord)]
pub struct ChainPosition(u8);

const impl From<ChainPosition> for u8 {
    #[inline(always)]
    fn from(value: ChainPosition) -> Self {
        value.0
    }
}

impl ChainPosition {
    /// Position of the chain secret
    const START: Self = Self(0);

    /// Position of the chain end for Winternitz parameter `w`
    #[inline(always)]
    const fn end(w: Winternitz) -> Self {
        Self(w.max_digit())
    }

    /// Position of a message or checksum digit
    #[inline(always)]
    const fn from_digit(digit: u8) -> Self {
        Self(digit)
    }

    /// The next position.
    ///
    /// Must only be called for positions before the chain end, which is never larger than
    /// `u8::MAX`.
    #[inline(always)]
    const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

/// Single step of a hash chain: `value` at `position` of chain `chain` of the key at `key`, which
/// hashes into the value at the next position.
///
/// Hashers must only replace `value` in [`WotsHasher::chain_steps()`] and must not reorder or
/// replace steps, other fields are maintained by the caller.
///
/// `value` is secret during key generation and signing, so it is omitted from the [`Debug`] output.
pub struct ChainStep<'a, KeyAddress, const N: HashLen> {
    /// Address of the one-time key
    pub mut(crate) key: &'a KeyAddress,
    /// Chain index
    pub mut(crate) chain: ChainIndex,
    /// Position of `value` in the chain
    pub mut(crate) position: ChainPosition,
    /// Value to hash
    pub value: [u8; HASH_BYTES::<N>],
}

impl<KeyAddress, const N: HashLen> fmt::Debug for ChainStep<'_, KeyAddress, N>
where
    KeyAddress: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChainStep")
            .field("key", &self.key)
            .field("chain", &self.chain)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

impl<KeyAddress, const N: HashLen> Clone for ChainStep<'_, KeyAddress, N> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<KeyAddress, const N: HashLen> Copy for ChainStep<'_, KeyAddress, N> {}

/// Hash functions of WOTS+, see [`WotsCHasher`](wots_plus_c::WotsCHasher) for the additional hash
/// function of WOTS+C.
///
/// WOTS+ uses three hash functions with `n`-byte outputs, which FIPS 205 calls `PRF`, `F` and
/// `T_len`:
/// * [`Self::chain_secrets()`] derives the secret values at the start of all chains of a key from a
///   secret seed
/// * [`Self::chain_step()`] hashes a value in a chain into the next value of the same chain
/// * [`Self::compress_public_key()`] hashes the values at the ends of all chains of a key into its
///   public key
///
/// # Domain separation
///
/// Every hash call must behave like an independent random function. Otherwise an attacker who
/// targets many hash outputs at once, for example of all keys of a large tree, needs much less work
/// than breaking a single hash output. That's why, in addition to its input, each call takes the
/// address of the key ([`Self::KeyAddress`]) and, where it applies, a chain index and a position in
/// the chain, which are all hashed together with the input. The caller chooses addresses such that
/// every key has a different one.
///
/// Keys of different users must not collide either, even if their addresses are equal. That is
/// typically achieved with a random public seed, which is a part of the public key and is hashed
/// into every call. Since it is the same for all calls, it is a part of the state of the hasher
/// rather than an argument of every method, and the hasher can process it once in advance, for
/// example as a SHA-256 state after a block with the public seed or as a BLAKE3 key. A hasher is
/// therefore created for each public seed, how exactly is up to its implementation.
///
/// # Implementation
///
/// A typical implementation hashes `public seed || address || input`, where the address is a
/// fixed-size encoding of the key address, the kind of call (one of the methods above), the chain
/// index and the position, and truncates the output to `n` bytes.
///
/// Only [`Self::chain_secrets()`], [`Self::chain_step()`] and [`Self::compress_public_key()`] need
/// to be implemented, other methods have default implementations based on them.
///
/// # Performance
///
/// Almost all time is spent in [`Self::chain_step()`]: generating a key, signing and verifying all
/// take up to `w - 1` chain steps per chain, compared to one call of the other functions per chain
/// or per key. Hashers can be faster by:
/// * Processing the public seed once when the hasher is created
/// * Encoding the address compactly, such that the input of a chain step fits into a single block
///   of the hash function
/// * Hashing many inputs at once with SIMD: setting [`Self::LANES`] and overriding batch methods
///   like [`Self::chain_steps()`] (inputs of a batch can belong to different chains and different
///   keys)
/// * Keeping buffers of batch methods between batches in [`Self::Scratch`], such that parts of
///   inputs that don't change, like padding, are written only once
/// * Deriving several chain secrets per hash call in [`Self::chain_secrets()`], for example from an
///   extendable output function
pub trait WotsHasher<const N: HashLen> {
    /// Number of inputs batch methods like [`Self::chain_steps()`] hash together, [`Lanes::L1`]
    /// for hashers that hash inputs one by one
    const LANES: Lanes = Lanes::L1;

    /// Address of a one-time key, like its position in a tree.
    ///
    /// The caller must choose a different address for every key the hasher is used with.
    type KeyAddress;
    /// Secret seed that chain secrets are derived from.
    ///
    /// It can be a type that clears its memory on drop, but chain secrets and other secret values
    /// derived from it are not cleared, see the [crate documentation](crate#security).
    type SecretSeed: ?Sized;
    /// Scratch space of batch methods like [`Self::chain_steps()`], for buffers that are reused
    /// between batches.
    ///
    /// Every instance is created with [`Default::default()`] for a single operation, like walking
    /// chains of keys, and is passed to all batches of that operation. An instance is only ever
    /// passed to one batch method, such that it can keep inputs of that method between batches.
    type Scratch: Default = ();

    /// Derive the secret values at the start of all `CHAINS` chains of the key at `key`
    fn chain_secrets<const CHAINS: usize>(
        &self,
        secret_seed: &Self::SecretSeed,
        key: &Self::KeyAddress,
    ) -> [[u8; HASH_BYTES::<N>]; CHAINS];

    /// Hash a single chain step, returns the value at the next position
    fn chain_step(&self, step: &ChainStep<'_, Self::KeyAddress, N>) -> [u8; HASH_BYTES::<N>];

    /// Similar to [`Self::chain_step()`], but hashes [`Self::LANES`] steps at once, replacing
    /// `value` of each step with the value at the next position.
    ///
    /// Steps are updated in place, such that values stay where the next batch reads them from.
    ///
    /// The default implementation hashes steps one by one. An override must produce the same values
    /// as [`Self::chain_step()`].
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn chain_steps(
        &self,
        steps: &mut [ChainStep<'_, Self::KeyAddress, N>; NUM_LANES::<N, Self>],
        scratch: &mut Self::Scratch,
    ) {
        let _: &mut _ = scratch;
        for step in steps {
            step.value = self.chain_step(step);
        }
    }

    /// Compress the ends of all `CHAINS` chains of the key at `key` into its public key
    fn compress_public_key<const CHAINS: usize>(
        &self,
        key: &Self::KeyAddress,
        chain_ends: &[[u8; HASH_BYTES::<N>]; CHAINS],
    ) -> [u8; HASH_BYTES::<N>];

    /// Similar to [`Self::compress_public_key()`], but compresses public keys of [`Self::LANES`]
    /// keys at once.
    ///
    /// The default implementation compresses public keys one by one. An override must return the
    /// same as [`Self::compress_public_key()`] for each key.
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn compress_public_keys<const CHAINS: usize>(
        &self,
        keys: &[&Self::KeyAddress; NUM_LANES::<N, Self>],
        chain_ends: &[[[u8; HASH_BYTES::<N>]; CHAINS]; NUM_LANES::<N, Self>],
        scratch: &mut Self::Scratch,
    ) -> [[u8; HASH_BYTES::<N>]; NUM_LANES::<N, Self>] {
        let _: &mut _ = scratch;
        let mut public_keys = [[0; HASH_BYTES::<N>]; NUM_LANES::<N, Self>];
        for ((public_key, key), chain_ends) in public_keys.iter_mut().zip(keys).zip(chain_ends) {
            *public_key = self.compress_public_key(key, chain_ends);
        }
        public_keys
    }
}
