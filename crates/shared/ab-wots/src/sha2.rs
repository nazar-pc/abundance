//! WOTS+ of FIPS 205 (SLH-DSA) with SHA2.
//!
//! [`Sha2Hasher`] implements `PRF`, `F` and `T_len` of FIPS 205 section 11.2: SHA-256 for `PRF`
//! and `F` with all hash output lengths, SHA-256 for `T_len` with [`HashLen::N16`] and SHA-512
//! with [`HashLen::N24`] and [`HashLen::N32`]. Public keys and signatures of
//! [`WotsPlus`](crate::wots_plus::WotsPlus) with [`Winternitz::W16`](crate::Winternitz::W16) are
//! those of WOTS+ in SLH-DSA.
//!
//! The public seed is padded to a full block and hashed once when [`Sha2Hasher`] is created, after
//! which `PRF` and `F` take a single SHA-256 compression each.

use crate::fips205::{AddressType, COMPRESSED_ADDRESS_BYTES, KeyAddress};
use crate::{ChainStep, HASH_BYTES, HashLen, WotsHasher};
use sha2::block_api::compress256;
use sha2::{Digest, Sha256, Sha512};

/// SHA-256 initial hash value (FIPS 180-4, section 5.3.3)
const SHA256_IV: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];
/// Size of a SHA-256 block in bytes
const SHA256_BLOCK_BYTES: usize = 64;
/// Size of a SHA-512 block in bytes
const SHA512_BLOCK_BYTES: usize = 128;

/// `PRF`, `F` and `T_len` of FIPS 205 with SHA2 for the public seed it was created with
#[derive(Debug, Clone)]
pub struct Sha2Hasher<const N: HashLen> {
    /// SHA-256 state after the padded public seed
    sha256_state: [u32; 8],
    /// SHA-256 after the padded public seed, used for `T_len` with `n = 16`
    sha256: Sha256,
    /// SHA-512 after the padded public seed, used for `T_len` with `n > 16`
    sha512: Sha512,
}

impl<const N: HashLen> WotsHasher<N> for Sha2Hasher<N> {
    type KeyAddress = KeyAddress;
    type SecretSeed = [u8; HASH_BYTES::<N>];

    #[inline]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn chain_secrets<const CHAINS: usize>(
        &self,
        secret_seed: &Self::SecretSeed,
        key: &KeyAddress,
    ) -> [[u8; HASH_BYTES::<N>]; CHAINS] {
        let mut secrets = [[0; HASH_BYTES::<N>]; CHAINS];
        for (chain, secret) in (0..).zip(&mut secrets) {
            *secret = self.hash_block(
                &key.compressed(AddressType::ChainSecret, chain, 0),
                secret_seed,
            );
        }
        secrets
    }

    #[inline]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn chain_step(&self, step: &ChainStep<'_, KeyAddress, N>) -> [u8; HASH_BYTES::<N>] {
        let address = step.key.compressed(
            AddressType::ChainStep,
            u32::from(u16::from(step.chain)),
            u32::from(u8::from(step.position)),
        );
        self.hash_block(&address, &step.value)
    }

    #[inline]
    // SHA-512 of the `sha2` crate can't be proven to not panic on Apple platforms
    #[cfg_attr(
        all(feature = "no-panic", not(target_vendor = "apple")),
        no_panic::no_panic
    )]
    fn compress_public_key<const CHAINS: usize>(
        &self,
        key: &KeyAddress,
        chain_ends: &[[u8; HASH_BYTES::<N>]; CHAINS],
    ) -> [u8; HASH_BYTES::<N>] {
        let address = key.compressed(AddressType::PublicKey, 0, 0);
        if N == HashLen::N16 {
            let hash = self
                .sha256
                .clone()
                .chain_update(address)
                .chain_update(chain_ends.as_flattened())
                .finalize();
            *hash
                .first_chunk()
                .expect("Hash output length is at most the size of SHA-256 output; qed")
        } else {
            let hash = self
                .sha512
                .clone()
                .chain_update(address)
                .chain_update(chain_ends.as_flattened())
                .finalize();
            *hash
                .first_chunk()
                .expect("Hash output length is at most the size of SHA-512 output; qed")
        }
    }
}

impl<const N: HashLen> Sha2Hasher<N> {
    /// Create a new instance for `public_seed`
    // SHA-512 of the `sha2` crate can't be proven to not panic on Apple platforms
    #[cfg_attr(
        all(feature = "no-panic", not(target_vendor = "apple")),
        no_panic::no_panic
    )]
    pub fn new(public_seed: &[u8; HASH_BYTES::<N>]) -> Self {
        let mut sha256_block = [0; SHA256_BLOCK_BYTES];
        *sha256_block
            .first_chunk_mut()
            .expect("Public seed is smaller than a block; qed") = *public_seed;
        let mut sha512_block = [0; SHA512_BLOCK_BYTES];
        *sha512_block
            .first_chunk_mut()
            .expect("Public seed is smaller than a block; qed") = *public_seed;

        let mut sha256_state = SHA256_IV;
        compress256(&mut sha256_state, &[sha256_block]);

        Self {
            sha256_state,
            sha256: Sha256::new_with_prefix(sha256_block),
            sha512: Sha512::new_with_prefix(sha512_block),
        }
    }

    /// `PRF` and `F`: SHA-256 of the padded public seed, `address` and `input`, truncated to `n`
    /// bytes.
    ///
    /// The padded public seed was already compressed, `address` and `input` are compressed as the
    /// final block together with SHA-256 padding.
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn hash_block(
        &self,
        address: &[u8; COMPRESSED_ADDRESS_BYTES],
        input: &[u8; HASH_BYTES::<N>],
    ) -> [u8; HASH_BYTES::<N>] {
        let message_bits =
            u64::try_from(SHA256_BLOCK_BYTES + COMPRESSED_ADDRESS_BYTES + HASH_BYTES::<N>)
                .expect("Less than one block of input after the public seed; qed")
                * u64::from(u8::BITS);

        let mut block = [0; SHA256_BLOCK_BYTES];
        let (address_bytes, rest) = block
            .split_first_chunk_mut()
            .expect("Block is large enough; qed");
        *address_bytes = *address;
        let (input_bytes, rest) = rest
            .split_first_chunk_mut::<{ HASH_BYTES::<N> }>()
            .expect("Block is large enough; qed");
        *input_bytes = *input;
        let (padding, length) = rest
            .split_last_chunk_mut()
            .expect("Block is large enough; qed");
        *padding.first_mut().expect("Block is large enough; qed") = 0x80;
        *length = message_bits.to_be_bytes();

        let mut state = self.sha256_state;
        compress256(&mut state, &[block]);

        let mut output = [0; HASH_BYTES::<N>];
        for (output, word) in output.as_chunks_mut::<4>().0.iter_mut().zip(state) {
            *output = word.to_be_bytes();
        }
        output
    }
}
