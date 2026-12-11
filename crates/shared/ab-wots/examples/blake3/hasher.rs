//! Hasher of WOTS+ and WOTS+C based on BLAKE3, which hashes many chain steps at once with SIMD.
//!
//! All hashes are keyed BLAKE3 hashes, the key is the public seed for everything except chain
//! secrets and randomizers of WOTS+C, where it is the secret seed. The first byte of every hashed
//! input is a domain separator for the kind of hash, the key address and other inputs follow in a
//! fixed layout for each kind. Chain steps, randomizers and message digests fit into a single
//! BLAKE3 block, which is what `ab-blake3` hashes many of at once.
//!
//! Randomizers are derived from the secret seed, such that WOTS+C can sign messages that attackers
//! can influence, and the message is a full 32-byte hash of what is actually signed for the same
//! reason. A collision of that hash still takes only about `2^128` hash evaluations, which matches
//! `N16`, larger `N` would need a longer hash.

use ab_blake3::{
    BLOCK_LEN, KEY_LEN, OUT_LEN, single_block_keyed_hash, single_block_keyed_hash_many_exact,
};
use ab_wots::wots_plus_c::{SigningAttempt, WotsCHasher};
use ab_wots::{ChainStep, HASH_BYTES, HashLen, Lanes, NUM_LANES, WotsHasher};
use core::gca;

/// Domain separator of chain secrets
const CHAIN_SECRETS: u8 = 0;
/// Domain separator of chain steps
const CHAIN_STEP: u8 = 1;
/// Domain separator of public keys
const PUBLIC_KEY: u8 = 2;
/// Domain separator of message digests of WOTS+C
const MESSAGE_DIGEST: u8 = 3;
/// Domain separator of randomizers of WOTS+C
const RANDOMIZER: u8 = 4;

/// Address of a one-time key: its index among all keys of the same public seed
pub(crate) type KeyAddress = u64;

/// BLAKE3 hasher for a public seed with randomizers of WOTS+C of `RANDOMIZER_BYTES` bytes.
///
/// The randomizer size is typically
/// [`MIN_RANDOMIZER_BYTES`](ab_wots::wots_plus_c::MIN_RANDOMIZER_BYTES) of the parameters of
/// WOTS+C, it must be small enough that a message digest input fits into a single block, and it
/// doesn't matter for WOTS+.
#[derive(Debug, Clone)]
pub(crate) struct Blake3Hasher<const N: HashLen, const RANDOMIZER_BYTES: usize> {
    public_seed: [u8; KEY_LEN],
}

impl<const N: HashLen, const RANDOMIZER_BYTES: usize> Blake3Hasher<N, RANDOMIZER_BYTES> {
    /// Create a new instance for `public_seed`, which is a BLAKE3 key regardless of `N`
    pub(crate) fn new(public_seed: &[u8; KEY_LEN]) -> Self {
        const {
            assert!(
                1 + size_of::<KeyAddress>() + RANDOMIZER_BYTES + OUT_LEN <= BLOCK_LEN,
                "Message digest input must fit into a single block"
            );
        }

        Self {
            public_seed: *public_seed,
        }
    }
}

/// Blocks and their hashes of a batch, which are reused between batches.
///
/// Every batch writes the same parts of blocks, so their zero padding is written only once. Not
/// [`Debug`], since blocks and hashes contain secret values.
pub(crate) struct Blake3Scratch<const N: HashLen, const RANDOMIZER_BYTES: usize> {
    /// Blocks of chain steps or message digests
    blocks: [[u8; BLOCK_LEN]; NUM_LANES::<N, Blake3Hasher<N, RANDOMIZER_BYTES>>],
    /// Blocks of randomizers, which are hashed before message digests
    randomizer_blocks: [[u8; BLOCK_LEN]; NUM_LANES::<N, Blake3Hasher<N, RANDOMIZER_BYTES>>],
    hashes: [[u8; OUT_LEN]; NUM_LANES::<N, Blake3Hasher<N, RANDOMIZER_BYTES>>],
}

impl<const N: HashLen, const RANDOMIZER_BYTES: usize> Default
    for Blake3Scratch<N, RANDOMIZER_BYTES>
{
    fn default() -> Self {
        Self {
            blocks: [[0; BLOCK_LEN]; NUM_LANES::<N, Blake3Hasher<N, RANDOMIZER_BYTES>>],
            randomizer_blocks: [[0; BLOCK_LEN]; NUM_LANES::<N, Blake3Hasher<N, RANDOMIZER_BYTES>>],
            hashes: [[0; OUT_LEN]; NUM_LANES::<N, Blake3Hasher<N, RANDOMIZER_BYTES>>],
        }
    }
}

impl<const N: HashLen, const RANDOMIZER_BYTES: usize> WotsHasher<N>
    for Blake3Hasher<N, RANDOMIZER_BYTES>
{
    /// AVX-512 hashes 16 blocks at once, AVX2 hashes 8 blocks twice
    const LANES: Lanes = Lanes::L16;

    type KeyAddress = KeyAddress;
    type SecretSeed = [u8; KEY_LEN];
    type Scratch = Blake3Scratch<N, RANDOMIZER_BYTES>;

    /// All secrets of a key are read from a single BLAKE3 output of arbitrary length
    fn chain_secrets<const CHAINS: usize>(
        &self,
        secret_seed: &[u8; KEY_LEN],
        key: &KeyAddress,
    ) -> [[u8; HASH_BYTES::<N>]; CHAINS] {
        let mut secrets = [[0; HASH_BYTES::<N>]; CHAINS];
        blake3::Hasher::new_keyed(secret_seed)
            .update(&[CHAIN_SECRETS])
            .update(&self.public_seed)
            .update(&key.to_le_bytes())
            .finalize_xof()
            .fill(secrets.as_flattened_mut());
        secrets
    }

    fn chain_step(&self, step: &ChainStep<'_, KeyAddress, N>) -> [u8; HASH_BYTES::<N>] {
        let mut block = [0; BLOCK_LEN];
        write_chain_step(&mut block, step);
        let hash =
            single_block_keyed_hash(&self.public_seed, &block).expect("Exactly one block; qed");
        truncate::<N>(&hash)
    }

    /// All steps are hashed at once with SIMD where available
    #[inline(always)]
    fn chain_steps(
        &self,
        steps: &mut [ChainStep<'_, KeyAddress, N>; NUM_LANES::<N, Self>],
        scratch: &mut Blake3Scratch<N, RANDOMIZER_BYTES>,
    ) {
        for (block, step) in scratch.blocks.iter_mut().zip(steps.iter()) {
            write_chain_step(block, step);
        }
        single_block_keyed_hash_many_exact(&self.public_seed, &scratch.blocks, &mut scratch.hashes);
        for (step, hash) in steps.iter_mut().zip(&scratch.hashes) {
            step.value = truncate::<N>(hash);
        }
    }

    fn compress_public_key<const CHAINS: usize>(
        &self,
        key: &KeyAddress,
        chain_ends: &[[u8; HASH_BYTES::<N>]; CHAINS],
    ) -> [u8; HASH_BYTES::<N>] {
        let hash = blake3::Hasher::new_keyed(&self.public_seed)
            .update(&[PUBLIC_KEY])
            .update(&key.to_le_bytes())
            .update(chain_ends.as_flattened())
            .finalize();
        truncate::<N>(hash.as_bytes())
    }
}

impl<const N: HashLen, const RANDOMIZER_BYTES: usize> WotsCHasher<N>
    for Blake3Hasher<N, RANDOMIZER_BYTES>
{
    const RANDOMIZER_BYTES: usize = gca!(RANDOMIZER_BYTES);

    /// 32-byte BLAKE3 hash of what is actually signed, which limits security against messages that
    /// attackers choose to 128 bits
    type Message = [u8; OUT_LEN];

    /// Keyed hash of the attempt number and the message with the secret seed as the key, which
    /// attackers can't predict
    fn randomizer(
        &self,
        secret_seed: &[u8; KEY_LEN],
        key: &KeyAddress,
        message: &Self::Message,
        attempt: u32,
    ) -> [u8; RANDOMIZER_BYTES] {
        let mut block = [0; BLOCK_LEN];
        write_randomizer_input(&mut block, *key, attempt, message);
        let hash = single_block_keyed_hash(secret_seed, &block).expect("Exactly one block; qed");
        truncate_randomizer(&hash)
    }

    fn message_digest(
        &self,
        key: &KeyAddress,
        randomizer: &[u8; RANDOMIZER_BYTES],
        message: &Self::Message,
    ) -> Option<[u8; HASH_BYTES::<N>]> {
        let mut block = [0; BLOCK_LEN];
        write_message_digest_input(&mut block, *key, randomizer, message);
        let digest =
            single_block_keyed_hash(&self.public_seed, &block).expect("Exactly one block; qed");
        Some(truncate::<N>(&digest))
    }

    /// Randomizers and then message digests of all attempts are hashed at once with SIMD where
    /// available
    fn signing_attempts(
        &self,
        secret_seed: &[u8; KEY_LEN],
        key: &KeyAddress,
        message: &Self::Message,
        attempts: &[u32; NUM_LANES::<N, Self>],
        scratch: &mut Blake3Scratch<N, RANDOMIZER_BYTES>,
    ) -> [SigningAttempt<N, RANDOMIZER_BYTES>; NUM_LANES::<N, Self>] {
        for (block, &attempt) in scratch.randomizer_blocks.iter_mut().zip(attempts) {
            write_randomizer_input(block, *key, attempt, message);
        }
        single_block_keyed_hash_many_exact(
            secret_seed,
            &scratch.randomizer_blocks,
            &mut scratch.hashes,
        );
        let mut randomizers = [[0; RANDOMIZER_BYTES]; NUM_LANES::<N, Self>];
        for (randomizer, hash) in randomizers.iter_mut().zip(&scratch.hashes) {
            *randomizer = truncate_randomizer(hash);
        }

        for (block, randomizer) in scratch.blocks.iter_mut().zip(&randomizers) {
            write_message_digest_input(block, *key, randomizer, message);
        }
        single_block_keyed_hash_many_exact(&self.public_seed, &scratch.blocks, &mut scratch.hashes);

        let mut results = [([0; RANDOMIZER_BYTES], None); NUM_LANES::<N, Self>];
        for (result, (randomizer, digest)) in results
            .iter_mut()
            .zip(randomizers.into_iter().zip(&scratch.hashes))
        {
            *result = (randomizer, Some(truncate::<N>(digest)));
        }
        results
    }
}

/// Write a chain step to the start of a BLAKE3 block: domain separator, chain index, position, key
/// address and the value. The rest of the block is padding, which must be zero.
fn write_chain_step<const N: HashLen>(
    block: &mut [u8; BLOCK_LEN],
    step: &ChainStep<'_, KeyAddress, N>,
) {
    let mut remaining = block.as_mut_slice();
    remaining
        .split_off_mut(..1)
        .expect("Chain step fits into a block; qed")
        .copy_from_slice(&[CHAIN_STEP]);
    remaining
        .split_off_mut(..2)
        .expect("Chain step fits into a block; qed")
        .copy_from_slice(&u16::from(step.chain).to_le_bytes());
    remaining
        .split_off_mut(..1)
        .expect("Chain step fits into a block; qed")
        .copy_from_slice(&[u8::from(step.position)]);
    remaining
        .split_off_mut(..size_of::<KeyAddress>())
        .expect("Chain step fits into a block; qed")
        .copy_from_slice(&step.key.to_le_bytes());
    remaining
        .split_off_mut(..HASH_BYTES::<N>)
        .expect("Chain step fits into a block; qed")
        .copy_from_slice(&step.value);
}

/// Write a randomizer input to the start of a BLAKE3 block: domain separator, key address, attempt
/// number and the message. The rest of the block is padding, which must be zero.
fn write_randomizer_input(
    block: &mut [u8; BLOCK_LEN],
    key: KeyAddress,
    attempt: u32,
    message: &[u8; OUT_LEN],
) {
    let mut remaining = block.as_mut_slice();
    remaining
        .split_off_mut(..1)
        .expect("Randomizer input fits into a block; qed")
        .copy_from_slice(&[RANDOMIZER]);
    remaining
        .split_off_mut(..size_of::<KeyAddress>())
        .expect("Randomizer input fits into a block; qed")
        .copy_from_slice(&key.to_le_bytes());
    remaining
        .split_off_mut(..size_of::<u32>())
        .expect("Randomizer input fits into a block; qed")
        .copy_from_slice(&attempt.to_le_bytes());
    remaining
        .split_off_mut(..OUT_LEN)
        .expect("Randomizer input fits into a block; qed")
        .copy_from_slice(message);
}

/// Write a message digest input to the start of a BLAKE3 block: domain separator, key address,
/// randomizer and the message. The rest of the block is padding, which must be zero.
fn write_message_digest_input<const RANDOMIZER_BYTES: usize>(
    block: &mut [u8; BLOCK_LEN],
    key: KeyAddress,
    randomizer: &[u8; RANDOMIZER_BYTES],
    message: &[u8; OUT_LEN],
) {
    let mut remaining = block.as_mut_slice();
    remaining
        .split_off_mut(..1)
        .expect("Message digest input fits into a block; qed")
        .copy_from_slice(&[MESSAGE_DIGEST]);
    remaining
        .split_off_mut(..size_of::<KeyAddress>())
        .expect("Message digest input fits into a block; qed")
        .copy_from_slice(&key.to_le_bytes());
    remaining
        .split_off_mut(..RANDOMIZER_BYTES)
        .expect("Message digest input fits into a block; qed")
        .copy_from_slice(randomizer);
    remaining
        .split_off_mut(..OUT_LEN)
        .expect("Message digest input fits into a block; qed")
        .copy_from_slice(message);
}

/// The first `N` bytes of a BLAKE3 hash
fn truncate<const N: HashLen>(hash: &[u8; OUT_LEN]) -> [u8; HASH_BYTES::<N>] {
    *hash
        .first_chunk()
        .expect("Hash output length is at most 32 bytes; qed")
}

/// The first `RANDOMIZER_BYTES` bytes of a BLAKE3 hash
fn truncate_randomizer<const RANDOMIZER_BYTES: usize>(
    hash: &[u8; OUT_LEN],
) -> [u8; RANDOMIZER_BYTES] {
    *hash
        .first_chunk()
        .expect("Randomizer is shorter than a hash (asserted in `Blake3Hasher::new()`); qed")
}
