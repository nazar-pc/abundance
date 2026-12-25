//! BLAKE3 functions that process at most a single chunk.
//!
//! This module and submodules are copied with modifications from the official [`blake3`] crate, but
//! is unlikely to be upstreamed.

#[cfg(test)]
mod tests;

use crate::platform::{le_bytes_from_words_32, words_from_le_bytes_32};
use crate::{
    BLOCK_LEN, BlockWords, CHUNK_END, CHUNK_LEN, CHUNK_START, CVWords, DERIVE_KEY_CONTEXT,
    DERIVE_KEY_MATERIAL, IV, KEY_LEN, KEYED_HASH, OUT_LEN, ROOT, portable,
};
use blake3::platform::Platform;

// Hash a single chunk worth of values
#[inline(always)]
fn hash_chunk(input: &[u8], key: CVWords, flags: u8) -> Option<[u8; OUT_LEN]> {
    // If the whole subtree is one chunk, hash it directly with a ChunkState.
    if input.len() > CHUNK_LEN {
        return None;
    }

    let mut cv = key;
    let platform = Platform::detect();
    let (blocks, remainder) = input.as_chunks();
    let num_blocks = blocks.len() + usize::from(!remainder.is_empty());

    for (block_index, block) in blocks.iter().enumerate() {
        let mut block_flags = flags;
        if block_index == 0 {
            block_flags |= CHUNK_START;
        }
        if block_index + 1 == num_blocks {
            block_flags |= CHUNK_END | ROOT;
        }

        platform.compress_in_place(&mut cv, block, BLOCK_LEN as u8, 0, block_flags);
    }

    // `num_blocks == 0` means zero bytes input length
    if !remainder.is_empty() || num_blocks == 0 {
        let mut block_flags = flags | CHUNK_END | ROOT;
        if num_blocks <= 1 {
            block_flags |= CHUNK_START;
        }

        let mut buf = [0; BLOCK_LEN];
        buf[..remainder.len()].copy_from_slice(remainder);
        platform.compress_in_place(&mut cv, &buf, remainder.len() as u8, 0, block_flags);
    }

    Some(*le_bytes_from_words_32(&cv))
}

/// Hashing function for at most single chunk ([`CHUNK_LEN`]) worth of bytes.
///
/// Returns `None` if the input length exceeds one chunk.
#[inline]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
pub fn single_chunk_hash(input: &[u8]) -> Option<[u8; OUT_LEN]> {
    hash_chunk(input, *IV, 0)
}

/// The keyed hash function for at most a single chunk ([`CHUNK_LEN`]) worth of bytes.
///
/// Returns `None` if the input length exceeds one chunk.
#[inline]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
pub fn single_chunk_keyed_hash(key: &[u8; KEY_LEN], input: &[u8]) -> Option<[u8; OUT_LEN]> {
    let key_words = words_from_le_bytes_32(key);
    hash_chunk(input, key_words, KEYED_HASH)
}

/// The key derivation function for at most a single chunk ([`CHUNK_LEN`]) worth of bytes.
///
/// Returns `None` if either context or key material length exceed one chunk.
#[inline]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
pub fn single_chunk_derive_key(context: &str, key_material: &[u8]) -> Option<[u8; OUT_LEN]> {
    let context_key = hash_chunk(context.as_bytes(), *IV, DERIVE_KEY_CONTEXT)?;
    let context_key_words = words_from_le_bytes_32(&context_key);
    hash_chunk(key_material, context_key_words, DERIVE_KEY_MATERIAL)
}

/// Hashing function for at most a single chunk ([`CHUNK_LEN`]) worth of words using portable
/// implementation.
///
/// This API operates on words and is GPU-friendly.
///
/// `num_bytes` specifies how many actual bytes are occupied by useful value in `input`, the last
/// block must have at least one of them unless there is just one block. Bytes outside that must be
/// set to `0`.
///
/// NOTE: If unused bytes are not set to `0` or an invalid number of bytes is specified, it'll
/// simply result in an invalid hash.
///
/// [`words_from_le_bytes_32()`], [`words_from_le_bytes_64()`] and [`le_bytes_from_words_32()`] can
/// be used to convert bytes to words and back if necessary.
///
/// [`words_from_le_bytes_64()`]: crate::words_from_le_bytes_64
#[inline]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
pub fn single_chunk_hash_portable_words<const NUM_BLOCKS: usize>(
    input: &[BlockWords; NUM_BLOCKS],
    num_bytes: u32,
) -> CVWords {
    const {
        assert!(NUM_BLOCKS > 0);
        assert!(NUM_BLOCKS * BLOCK_LEN <= CHUNK_LEN);
    }

    let mut cv = *IV;

    #[expect(
        clippy::needless_range_loop,
        reason = "Iterating over an array doesn't compile with `rust-gpu`"
    )]
    for block_index in 0..NUM_BLOCKS {
        let mut block_len = BLOCK_LEN as u32;
        let mut block_flags = 0;
        if block_index == 0 {
            block_flags |= u32::from(CHUNK_START);
        }
        if block_index + 1 == NUM_BLOCKS {
            block_len = num_bytes.wrapping_sub(block_index as u32 * BLOCK_LEN as u32);
            block_flags |= u32::from(CHUNK_END) | u32::from(ROOT);
        }

        portable::compress_in_place_u32(&mut cv, &input[block_index], block_len, 0, block_flags);
    }

    cv
}
