//! WOTS+C one-time signatures of block seals.
//!
//! A farm has [`WotsPlusCSealKeyIndex::NUM_KEYS`] one-time seal keys, each of which must only ever
//! sign one pre-seal hash. Keys are derived from a
//! [`WotsPlusCSealSecretSeed`] and identified by their [`WotsPlusCSealKeyIndex`], all hashes are
//! keyed with the [`WotsPlusCSealSecretSeed`] or with a public [`WotsPlusCSealPublicSeed`].
//! Verifiers recover the [`WotsPlusCSealPublicKey`] from a [`WotsPlusCSealSignature`], the key
//! index and the pre-seal hash, and check it against a commitment to the public keys of the farm.
//!
//! WOTS+C is used with 16-byte hashes and the Winternitz parameter 256: 16 chains of 255 steps,
//! one per byte of the message digest, the average sum of digits as the target sum, and
//! randomizers of the minimum size for messages that attackers can influence. A signature is a
//! randomizer followed by one chain value per chain.
//!
//! All hashes are keyed BLAKE3 hashes, truncated to the size of their output. Each input starts
//! with a domain separator of its kind and the 3-byte key index, followed by a fixed layout of
//! the kind (multibyte integers are little-endian). Chain secrets and randomizers are keyed with
//! the secret seed, everything else with the public seed. Except for public keys, inputs are a
//! single BLAKE3 block of 64 bytes, padded with zeros where shorter, so that many of them are
//! hashed at once with SIMD:
//! * Chain secrets: domain separator `0`, key index, the pair index (1 byte) and the public seed
//!   (32 bytes), the output is the secret of chain `2 * pair_index` followed by the secret of the
//!   next chain
//! * Chain steps: domain separator `1`, key index, chain index (2 bytes), position of the value in
//!   the chain (1 byte) and the value (16 bytes), the output is the value at the next position
//! * Public keys: domain separator `2`, key index and the 16 chain ends (16 bytes each), without
//!   padding, the output is the 16-byte public key
//! * Message digests: domain separator `3`, key index, randomizer (9 bytes) and the 32-byte
//!   message, the output is the 16-byte message digest
//! * Randomizers: domain separator `4`, key index, attempt (4 bytes), the 32-byte message and the
//!   first 24 bytes of the public seed, which fill the block, the output is the 9-byte randomizer
//!
//! Chain secrets and randomizers bind the public seed, so a secret seed used with another public
//! seed gives unrelated chain secrets and randomizers. A chain secret revealed by a signature (for
//! a zero digit) can't be reused under another public seed, and signatures with one key reveal
//! nothing about randomizers of another key, as `ab-wots` requires. Randomizers bind 24 bytes of
//! the public seed because that is what fits into the block: a secret seed gives the same
//! randomizers with two public seeds only if their 24-byte prefixes are equal, and public seeds are
//! derived rather than chosen by attackers.
//!
//! The message is the 32-byte pre-seal hash. Since attackers can influence what it commits to,
//! randomizers are derived from the secret seed, so that attackers can't predict them.

#[cfg(test)]
mod tests;

use crate::hashes::Blake3Hash;
use ab_blake3::{
    BLOCK_LEN, CHUNK_LEN, KEY_LEN, MAX_SIMD_DEGREE, OUT_LEN, single_block_keyed_hash,
    single_block_keyed_hash_many_exact, single_chunk_keyed_hash,
};
use ab_io_type::trivial_type::TrivialType;
use ab_wots::wots_plus_c::{
    CHAINS, MIN_RANDOMIZER_BYTES, SIGNATURE_BYTES, SigningAttempt, WotsCHasher, WotsPlusC,
    WotsPlusCParams, WotsPlusCSignature,
};
use ab_wots::{ChainStep, HASH_BYTES, HashLen, Lanes, NUM_LANES, Winternitz, WotsHasher};
use core::fmt;
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, Input, MaxEncodedLen};
#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer};
#[cfg(feature = "serde")]
use serde_big_array::BigArray;

/// Hash output length
const N: HashLen = HashLen::N16;
/// Parameters of WOTS+C
const PARAMS: WotsPlusCParams = WotsPlusCParams::new(N, Winternitz::W256);
/// Size of randomizers, the minimum for messages that attackers can influence
const RANDOMIZER_BYTES: usize = MIN_RANDOMIZER_BYTES::<PARAMS>;
/// Number of hashes that derive the chain secrets of a key, each output is two chain secrets
const CHAIN_SECRETS_BLOCKS: usize = CHAINS::<PARAMS> * HASH_BYTES::<N> / OUT_LEN;
/// Maximum number of signing attempts.
///
/// A message digest is valid with a probability of about `1 / 748`, so all attempts fail with a
/// probability of about `(1 - 1 / 748)^(2^17)`, which is below `2^-250` and therefore never happens
/// in practice. Signing takes up to a few milliseconds then.
const MAX_SIGNING_ATTEMPTS: u32 = 2u32.pow(17);

const {
    assert!(
        CHAINS::<PARAMS> * HASH_BYTES::<N> == CHAIN_SECRETS_BLOCKS * OUT_LEN,
        "Chain secrets fill whole hashes"
    );
    assert!(
        RANDOMIZER_BYTES < OUT_LEN,
        "Randomizers are truncated BLAKE3 hashes"
    );
}

/// Index of a seal key among the seal keys of a farm.
///
/// It is stored as its 3-byte little-endian encoding, which is canonical because the index is
/// below [`Self::NUM_KEYS`]. The same encoding is hashed into every hash of the key.
///
/// Parsing, SCALE decoding and deserialization reject indices that are not below
/// [`Self::NUM_KEYS`]. Serialization uses the index as a number.
#[derive(Default, Copy, Clone, Eq, PartialEq, Hash, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, MaxEncodedLen))]
#[repr(C)]
#[trivial_type(validate = Self::is_valid)]
pub struct WotsPlusCSealKeyIndex([u8; WotsPlusCSealKeyIndex::SIZE]);

impl fmt::Debug for WotsPlusCSealKeyIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("WotsPlusCSealKeyIndex")
            .field(&u32::from(*self))
            .finish()
    }
}

#[cfg(feature = "scale-codec")]
impl Decode for WotsPlusCSealKeyIndex {
    fn decode<I>(input: &mut I) -> Result<Self, parity_scale_codec::Error>
    where
        I: Input,
    {
        let bytes = Decode::decode(input)
            .map_err(|error| error.chain("Could not decode `WotsPlusCSealKeyIndex`"))?;

        Self::from_le_bytes(bytes).ok_or_else(|| "Invalid `WotsPlusCSealKeyIndex`".into())
    }
}

#[cfg(feature = "serde")]
impl Serialize for WotsPlusCSealKeyIndex {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        u32::from(*self).serialize(serializer)
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for WotsPlusCSealKeyIndex {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(u32::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("Invalid `WotsPlusCSealKeyIndex`"))
    }
}

const impl From<WotsPlusCSealKeyIndex> for u32 {
    #[inline(always)]
    fn from(value: WotsPlusCSealKeyIndex) -> Self {
        let [byte_0, byte_1, byte_2] = value.0;
        Self::from_le_bytes([byte_0, byte_1, byte_2, 0])
    }
}

impl From<WotsPlusCSealKeyIndex> for usize {
    #[inline(always)]
    fn from(value: WotsPlusCSealKeyIndex) -> Self {
        Self::try_from(u32::from(value))
            .expect("The crate requires `usize` to be at least 32 bits; qed")
    }
}

impl WotsPlusCSealKeyIndex {
    /// Size of the encoding in bytes
    pub const SIZE: usize = 3;
    /// Number of seal keys of a farm
    pub const NUM_KEYS: u32 = 2u32.pow(20);

    /// Create a new instance, returns `None` if `index` is not below [`Self::NUM_KEYS`]
    #[inline(always)]
    pub const fn new(index: u32) -> Option<Self> {
        let [byte_0, byte_1, byte_2, _] = index.to_le_bytes();
        if index < Self::NUM_KEYS {
            Some(Self([byte_0, byte_1, byte_2]))
        } else {
            None
        }
    }

    /// Little-endian encoding
    #[inline(always)]
    pub const fn to_le_bytes(self) -> [u8; Self::SIZE] {
        self.0
    }

    /// Decode from [`Self::to_le_bytes()`], returns `None` for indices not below [`Self::NUM_KEYS`]
    #[inline(always)]
    pub const fn from_le_bytes(bytes: [u8; Self::SIZE]) -> Option<Self> {
        let key_index = Self(bytes);
        if key_index.is_valid() {
            Some(key_index)
        } else {
            None
        }
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "`validate` functions take a reference"
    )]
    #[inline(always)]
    const fn is_valid(&self) -> bool {
        u32::from(*self) < Self::NUM_KEYS
    }
}

/// Public seed of the seal keys of a farm, the BLAKE3 key of all hashes except chain secrets and
/// randomizers
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct WotsPlusCSealPublicSeed([u8; WotsPlusCSealPublicSeed::SIZE]);

impl WotsPlusCSealPublicSeed {
    /// Size in bytes
    pub const SIZE: usize = KEY_LEN;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// Public key of a seal key, the compressed ends of its chains
#[derive(Default, Copy, Clone, Eq, PartialEq, Hash, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct WotsPlusCSealPublicKey([u8; WotsPlusCSealPublicKey::SIZE]);

impl fmt::Debug for WotsPlusCSealPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for WotsPlusCSealPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct WotsPlusCSealPublicKeyBinary([u8; WotsPlusCSealPublicKey::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct WotsPlusCSealPublicKeyHex(#[serde(with = "hex")] [u8; WotsPlusCSealPublicKey::SIZE]);

#[cfg(feature = "serde")]
impl Serialize for WotsPlusCSealPublicKey {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            WotsPlusCSealPublicKeyHex(self.0).serialize(serializer)
        } else {
            WotsPlusCSealPublicKeyBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for WotsPlusCSealPublicKey {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            WotsPlusCSealPublicKeyHex::deserialize(deserializer)?.0
        } else {
            WotsPlusCSealPublicKeyBinary::deserialize(deserializer)?.0
        }))
    }
}

impl WotsPlusCSealPublicKey {
    /// Size in bytes
    pub const SIZE: usize = HASH_BYTES::<N>;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// One-time signature of a pre-seal hash with a seal key
#[derive(Copy, Clone, Eq, PartialEq, Hash, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct WotsPlusCSealSignature([u8; WotsPlusCSealSignature::SIZE]);

impl Default for WotsPlusCSealSignature {
    #[inline(always)]
    fn default() -> Self {
        Self([0; _])
    }
}

impl fmt::Debug for WotsPlusCSealSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for WotsPlusCSealSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct WotsPlusCSealSignatureBinary(#[serde(with = "BigArray")] [u8; WotsPlusCSealSignature::SIZE]);

/// Hex encoding of signatures, whose size `hex` doesn't support for arrays
#[cfg(feature = "serde")]
struct WotsPlusCSealSignatureHex([u8; WotsPlusCSealSignature::SIZE]);

#[cfg(feature = "serde")]
impl hex::FromHex for WotsPlusCSealSignatureHex {
    type Error = hex::FromHexError;

    #[inline]
    fn from_hex<T>(hex: T) -> Result<Self, Self::Error>
    where
        T: AsRef<[u8]>,
    {
        let mut bytes = [0; _];
        hex::decode_to_slice(hex, &mut bytes)?;
        Ok(Self(bytes))
    }
}

#[cfg(feature = "serde")]
impl Serialize for WotsPlusCSealSignature {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            hex::serde::serialize(self.0, serializer)
        } else {
            WotsPlusCSealSignatureBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for WotsPlusCSealSignature {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            hex::serde::deserialize::<_, WotsPlusCSealSignatureHex>(deserializer)?.0
        } else {
            WotsPlusCSealSignatureBinary::deserialize(deserializer)?.0
        }))
    }
}

impl WotsPlusCSealSignature {
    /// Size in bytes: the randomizer followed by one 16-byte chain value per chain
    pub const SIZE: usize = SIGNATURE_BYTES::<PARAMS, RANDOMIZER_BYTES>;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }

    /// Public key of the seal key at `key_index` that this signature of the pre-seal hash
    /// `message` is valid for.
    ///
    /// Returns `None` if the message digest is not valid, any other invalid signature results in an
    /// unrelated public key.
    #[inline]
    pub fn public_key(
        &self,
        public_seed: &WotsPlusCSealPublicSeed,
        key_index: WotsPlusCSealKeyIndex,
        message: &Blake3Hash,
    ) -> Option<WotsPlusCSealPublicKey> {
        let wots = WotsPlusC::<PARAMS, _>::new(WotsPlusCSealHasher::new(public_seed));
        let signature = WotsPlusCSignature::<PARAMS, RANDOMIZER_BYTES>::from_bytes(&self.0);
        wots.public_key_from_signature(&key_index, message, signature)
            .map(WotsPlusCSealPublicKey)
    }
}

/// Secret seed of the seal keys of a farm, the BLAKE3 key of chain secrets and randomizers
#[derive(Copy, Clone)]
pub struct WotsPlusCSealSecretSeed([u8; WotsPlusCSealSecretSeed::SIZE]);

impl fmt::Debug for WotsPlusCSealSecretSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The seed is secret, so it is redacted to not end up in logs
        f.debug_tuple("WotsPlusCSealSecretSeed")
            .finish_non_exhaustive()
    }
}

impl WotsPlusCSealSecretSeed {
    /// Size in bytes
    pub const SIZE: usize = KEY_LEN;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }

    /// Public key of the seal key at `key_index`
    #[inline]
    pub fn public_key(
        &self,
        public_seed: &WotsPlusCSealPublicSeed,
        key_index: WotsPlusCSealKeyIndex,
    ) -> WotsPlusCSealPublicKey {
        let wots = WotsPlusC::<PARAMS, _>::new(WotsPlusCSealHasher::new(public_seed));
        WotsPlusCSealPublicKey(wots.public_key(self, &key_index))
    }

    /// Sign the pre-seal hash `message` with the seal key at `key_index`.
    ///
    /// Returns `None` if no valid message digest is found within the maximum number of attempts,
    /// which in practice never happens.
    ///
    /// # Security
    ///
    /// Signing two different messages with one key (the same key index and public seed) makes
    /// forging signatures with that key practical. Signing is deterministic, so signing the same
    /// message again gives the same signature and is harmless. Callers must persist which keys were
    /// used before a signature leaves them.
    #[inline]
    pub fn sign(
        &self,
        public_seed: &WotsPlusCSealPublicSeed,
        key_index: WotsPlusCSealKeyIndex,
        message: &Blake3Hash,
    ) -> Option<WotsPlusCSealSignature> {
        let wots = WotsPlusC::<PARAMS, _>::new(WotsPlusCSealHasher::new(public_seed));
        let signature = wots.sign(self, &key_index, message, MAX_SIGNING_ATTEMPTS)?;
        Some(WotsPlusCSealSignature(*signature.as_bytes()))
    }
}

/// Domain separator of a kind of hash, the first byte of its input
#[derive(Copy, Clone, TrivialType)]
#[repr(u8)]
enum HashDomain {
    /// Chain secrets
    ChainSecrets = 0,
    /// Chain steps
    ChainStep = 1,
    /// Public keys
    PublicKey = 2,
    /// Message digests
    MessageDigest = 3,
    /// Randomizers
    Randomizer = 4,
}

/// Input of a hash of chain secrets, keyed with the secret seed
#[derive(Copy, Clone, TrivialType)]
#[repr(C)]
struct ChainSecretsBlock {
    domain: HashDomain,
    key_index: [u8; WotsPlusCSealKeyIndex::SIZE],
    pair_index: u8,
    public_seed: [u8; WotsPlusCSealPublicSeed::SIZE],
    // TODO: Hash inputs without padding once `ab-blake3` can hash many inputs shorter than a block
    //  with SIMD
    padding: [u8; 27],
}

impl ChainSecretsBlock {
    #[inline(always)]
    const fn new(
        key_index: WotsPlusCSealKeyIndex,
        pair_index: u8,
        public_seed: &WotsPlusCSealPublicSeed,
    ) -> Self {
        Self {
            domain: HashDomain::ChainSecrets,
            key_index: key_index.to_le_bytes(),
            pair_index,
            public_seed: *public_seed.as_bytes(),
            padding: [0; _],
        }
    }
}

/// Input of a chain step, keyed with the public seed
#[derive(Copy, Clone, TrivialType)]
#[repr(C)]
struct ChainStepBlock {
    domain: HashDomain,
    key_index: [u8; WotsPlusCSealKeyIndex::SIZE],
    chain: u16,
    position: u8,
    value: [u8; HASH_BYTES::<N>],
    // TODO: Hash inputs without padding once `ab-blake3` can hash many inputs shorter than a block
    //  with SIMD
    padding: [u8; 41],
}

impl ChainStepBlock {
    /// Block with the domain separator and zeros everywhere else
    const EMPTY: Self = Self {
        domain: HashDomain::ChainStep,
        key_index: [0; _],
        chain: 0,
        position: 0,
        value: [0; _],
        padding: [0; _],
    };

    /// Write `step` into the block
    #[inline(always)]
    fn set(&mut self, step: &ChainStep<'_, WotsPlusCSealKeyIndex, N>) {
        self.key_index = step.key.to_le_bytes();
        self.chain = u16::from(step.chain);
        self.position = u8::from(step.position);
        self.value = step.value;
    }
}

/// Input of a public key compression, keyed with the public seed
#[derive(Copy, Clone, TrivialType)]
#[repr(C)]
struct PublicKeyInput {
    domain: HashDomain,
    key_index: [u8; WotsPlusCSealKeyIndex::SIZE],
    chain_ends: [[u8; HASH_BYTES::<N>]; CHAINS::<PARAMS>],
}

/// Input of a message digest, keyed with the public seed
#[derive(Copy, Clone, TrivialType)]
#[repr(C)]
struct MessageDigestBlock {
    domain: HashDomain,
    key_index: [u8; WotsPlusCSealKeyIndex::SIZE],
    randomizer: [u8; RANDOMIZER_BYTES],
    message: [u8; Blake3Hash::SIZE],
    // TODO: Hash inputs without padding once `ab-blake3` can hash many inputs shorter than a block
    //  with SIMD
    padding: [u8; 19],
}

impl MessageDigestBlock {
    /// Block with the domain separator and zeros everywhere else
    const EMPTY: Self = Self {
        domain: HashDomain::MessageDigest,
        key_index: [0; _],
        randomizer: [0; _],
        message: [0; _],
        padding: [0; _],
    };

    /// Write the input into the block
    #[inline(always)]
    fn set(
        &mut self,
        key_index: WotsPlusCSealKeyIndex,
        randomizer: &[u8; RANDOMIZER_BYTES],
        message: &Blake3Hash,
    ) {
        self.key_index = key_index.to_le_bytes();
        self.randomizer = *randomizer;
        self.message = *message.as_bytes();
    }
}

/// Input of a randomizer, keyed with the secret seed
#[derive(Copy, Clone, TrivialType)]
#[repr(C)]
struct RandomizerBlock {
    domain: HashDomain,
    key_index: [u8; WotsPlusCSealKeyIndex::SIZE],
    attempt: u32,
    message: [u8; Blake3Hash::SIZE],
    /// The beginning of the public seed, as much as fits into the block
    public_seed_prefix: [u8; 24],
}

impl RandomizerBlock {
    /// Block with the domain separator and zeros everywhere else
    const EMPTY: Self = Self {
        domain: HashDomain::Randomizer,
        key_index: [0; _],
        attempt: 0,
        message: [0; _],
        public_seed_prefix: [0; _],
    };

    /// Write the input into the block
    #[inline(always)]
    fn set(
        &mut self,
        key_index: WotsPlusCSealKeyIndex,
        attempt: u32,
        message: &Blake3Hash,
        public_seed: &WotsPlusCSealPublicSeed,
    ) {
        self.key_index = key_index.to_le_bytes();
        self.attempt = attempt;
        self.message = *message.as_bytes();
        self.public_seed_prefix = *public_seed
            .as_bytes()
            .first_chunk()
            .expect("The prefix is shorter than the public seed; qed");
    }
}

const {
    assert!(size_of::<ChainSecretsBlock>() == BLOCK_LEN);
    assert!(size_of::<ChainStepBlock>() == BLOCK_LEN);
    assert!(size_of::<MessageDigestBlock>() == BLOCK_LEN);
    assert!(size_of::<RandomizerBlock>() == BLOCK_LEN);
    assert!(size_of::<PublicKeyInput>() <= CHUNK_LEN);
}

/// BLAKE3 hasher of WOTS+C for a public seed
#[derive(Debug, Clone)]
struct WotsPlusCSealHasher {
    public_seed: WotsPlusCSealPublicSeed,
}

/// Blocks and their hashes of a batch, which are reused between batches.
///
/// Blocks are created with their domain separators and zero padding, which batches don't write
/// again. Not [`Debug`], since blocks and hashes contain secret values.
struct WotsPlusCSealScratch {
    chain_steps: [ChainStepBlock; NUM_LANES::<N, WotsPlusCSealHasher>],
    randomizers: [RandomizerBlock; NUM_LANES::<N, WotsPlusCSealHasher>],
    message_digests: [MessageDigestBlock; NUM_LANES::<N, WotsPlusCSealHasher>],
    hashes: [[u8; OUT_LEN]; NUM_LANES::<N, WotsPlusCSealHasher>],
}

impl Default for WotsPlusCSealScratch {
    #[inline(always)]
    fn default() -> Self {
        Self {
            chain_steps: [ChainStepBlock::EMPTY; _],
            randomizers: [RandomizerBlock::EMPTY; _],
            message_digests: [MessageDigestBlock::EMPTY; _],
            hashes: [[0; OUT_LEN]; _],
        }
    }
}

impl WotsHasher<N> for WotsPlusCSealHasher {
    /// AVX-512 hashes 16 blocks at once, AVX2 hashes 8 blocks twice
    const LANES: Lanes = Lanes::L16;

    type KeyAddress = WotsPlusCSealKeyIndex;
    type SecretSeed = WotsPlusCSealSecretSeed;
    type Scratch = WotsPlusCSealScratch;

    /// Hashes of all secret pairs are computed at once with SIMD where available
    #[inline]
    fn chain_secrets<const NUM_CHAINS: usize>(
        &self,
        secret_seed: &WotsPlusCSealSecretSeed,
        key: &WotsPlusCSealKeyIndex,
    ) -> [[u8; HASH_BYTES::<N>]; NUM_CHAINS] {
        const {
            assert!(NUM_CHAINS == CHAINS::<PARAMS>, "Only used with `PARAMS`");
        }

        let mut blocks = [ChainSecretsBlock::new(*key, 0, &self.public_seed); CHAIN_SECRETS_BLOCKS];
        for (block, pair_index) in blocks.iter_mut().zip(0..) {
            block.pair_index = pair_index;
        }
        let mut hashes = [[0; OUT_LEN]; CHAIN_SECRETS_BLOCKS];
        single_block_keyed_hash_many_exact(
            secret_seed.as_bytes(),
            array_reshape::unflatten_ref(blocks.as_bytes()),
            &mut hashes,
        );

        let mut secrets = [[0; HASH_BYTES::<N>]; NUM_CHAINS];
        for (secret, hash_half) in secrets.iter_mut().zip(hashes.as_flattened().as_chunks().0) {
            *secret = *hash_half;
        }
        secrets
    }

    #[inline]
    fn chain_step(&self, step: &ChainStep<'_, WotsPlusCSealKeyIndex, N>) -> [u8; HASH_BYTES::<N>] {
        let mut block = ChainStepBlock::EMPTY;
        block.set(step);
        let hash = single_block_keyed_hash(self.public_seed.as_bytes(), block.as_bytes())
            .expect("Exactly one block; qed");
        truncate(&hash)
    }

    /// All steps are hashed at once with SIMD where available
    #[inline(always)]
    fn chain_steps(
        &self,
        steps: &mut [ChainStep<'_, WotsPlusCSealKeyIndex, N>; NUM_LANES::<N, Self>],
        scratch: &mut WotsPlusCSealScratch,
    ) {
        for (block, step) in scratch.chain_steps.iter_mut().zip(steps.iter()) {
            block.set(step);
        }
        single_block_keyed_hash_many_exact(
            self.public_seed.as_bytes(),
            array_reshape::unflatten_ref(scratch.chain_steps.as_bytes()),
            &mut scratch.hashes,
        );
        for (step, hash) in steps.iter_mut().zip(&scratch.hashes) {
            step.value = truncate(hash);
        }
    }

    #[inline]
    fn compress_public_key<const NUM_CHAINS: usize>(
        &self,
        key: &WotsPlusCSealKeyIndex,
        chain_ends: &[[u8; HASH_BYTES::<N>]; NUM_CHAINS],
    ) -> [u8; HASH_BYTES::<N>] {
        const {
            assert!(NUM_CHAINS == CHAINS::<PARAMS>, "Only used with `PARAMS`");
        }

        let mut input = PublicKeyInput {
            domain: HashDomain::PublicKey,
            key_index: key.to_le_bytes(),
            chain_ends: [[0; _]; _],
        };
        for (input_chain_end, chain_end) in input.chain_ends.iter_mut().zip(chain_ends) {
            *input_chain_end = *chain_end;
        }
        let hash = single_chunk_keyed_hash(self.public_seed.as_bytes(), input.as_bytes())
            .expect("Fits into a single chunk, asserted at compile time; qed");
        truncate(&hash)
    }
}

const {
    assert!(
        NUM_LANES::<N, WotsPlusCSealHasher> >= MAX_SIMD_DEGREE,
        "Batches fill the widest SIMD implementation of BLAKE3"
    );
}

impl WotsCHasher<N> for WotsPlusCSealHasher {
    const RANDOMIZER_BYTES: usize = RANDOMIZER_BYTES;

    /// Pre-seal hash
    type Message = Blake3Hash;

    /// Keyed hash of the attempt, the message and the beginning of the public seed with the secret
    /// seed as the key, which attackers can't predict
    #[inline]
    fn randomizer(
        &self,
        secret_seed: &WotsPlusCSealSecretSeed,
        key: &WotsPlusCSealKeyIndex,
        message: &Blake3Hash,
        attempt: u32,
    ) -> [u8; RANDOMIZER_BYTES] {
        let mut block = RandomizerBlock::EMPTY;
        block.set(*key, attempt, message, &self.public_seed);
        let hash = single_block_keyed_hash(secret_seed.as_bytes(), block.as_bytes())
            .expect("Exactly one block; qed");
        truncate(&hash)
    }

    /// Every randomizer is valid
    #[inline]
    fn message_digest(
        &self,
        key: &WotsPlusCSealKeyIndex,
        randomizer: &[u8; RANDOMIZER_BYTES],
        message: &Blake3Hash,
    ) -> Option<[u8; HASH_BYTES::<N>]> {
        let mut block = MessageDigestBlock::EMPTY;
        block.set(*key, randomizer, message);
        let hash = single_block_keyed_hash(self.public_seed.as_bytes(), block.as_bytes())
            .expect("Exactly one block; qed");
        Some(truncate(&hash))
    }

    /// Randomizers and then message digests of all attempts are hashed at once with SIMD where
    /// available
    #[inline]
    fn signing_attempts(
        &self,
        secret_seed: &WotsPlusCSealSecretSeed,
        key: &WotsPlusCSealKeyIndex,
        message: &Blake3Hash,
        attempts: &[u32; NUM_LANES::<N, Self>],
        scratch: &mut WotsPlusCSealScratch,
    ) -> [SigningAttempt<N, RANDOMIZER_BYTES>; NUM_LANES::<N, Self>] {
        for (block, &attempt) in scratch.randomizers.iter_mut().zip(attempts) {
            block.set(*key, attempt, message, &self.public_seed);
        }
        single_block_keyed_hash_many_exact(
            secret_seed.as_bytes(),
            array_reshape::unflatten_ref(scratch.randomizers.as_bytes()),
            &mut scratch.hashes,
        );
        let mut randomizers = [[0; RANDOMIZER_BYTES]; NUM_LANES::<N, Self>];
        for (randomizer, hash) in randomizers.iter_mut().zip(&scratch.hashes) {
            *randomizer = truncate(hash);
        }

        for (block, randomizer) in scratch.message_digests.iter_mut().zip(&randomizers) {
            block.set(*key, randomizer, message);
        }
        single_block_keyed_hash_many_exact(
            self.public_seed.as_bytes(),
            array_reshape::unflatten_ref(scratch.message_digests.as_bytes()),
            &mut scratch.hashes,
        );

        let mut results = [([0; RANDOMIZER_BYTES], None); NUM_LANES::<N, Self>];
        for (result, (randomizer, digest)) in results
            .iter_mut()
            .zip(randomizers.into_iter().zip(&scratch.hashes))
        {
            *result = (randomizer, Some(truncate(digest)));
        }
        results
    }
}

impl WotsPlusCSealHasher {
    #[inline(always)]
    fn new(public_seed: &WotsPlusCSealPublicSeed) -> Self {
        Self {
            public_seed: *public_seed,
        }
    }
}

/// The beginning of a BLAKE3 hash
#[inline(always)]
fn truncate<const LEN: usize>(hash: &[u8; OUT_LEN]) -> [u8; LEN] {
    const {
        assert!(LEN <= OUT_LEN, "Not longer than BLAKE3 hashes");
    }

    *hash
        .first_chunk()
        .expect("Not longer than BLAKE3 hashes, checked above; qed")
}
