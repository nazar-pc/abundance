//! Optimized and more exotic APIs around BLAKE3: `const fn` and GPU-friendly ([rust-gpu])
//!
//! [rust-gpu]: https://github.com/rust-gpu/rust-gpu
//!
//! Does not require a standard library (`no_std`) or an allocator.

#![no_std]
// TODO: Replace `as` with `T::from()`, `cast-as`, `truncate()` and `strict_cast()` once these
//  features are stable:
//  https://github.com/rust-lang/rust/issues/143773 (`const_convert`)
//  https://github.com/rust-lang/rust/issues/143874 (`const_trait_impl`)
//  https://github.com/rust-lang/rust/issues/154330 (`integer_widen_truncate`)
//  https://github.com/rust-lang/rust/issues/157388 (`integer_casts`)
#![expect(
    clippy::cast_possible_truncation,
    reason = "Better alternatives are not available in `const fn` on stable Rust"
)]

mod const_fn;
mod platform;
mod portable;
mod single_block;
mod single_chunk;

pub use const_fn::{const_derive_key, const_hash, const_keyed_hash};
pub use platform::{le_bytes_from_words_32, words_from_le_bytes_32, words_from_le_bytes_64};
pub use single_block::{
    single_block_derive_key, single_block_hash, single_block_hash_many_exact,
    single_block_hash_portable_words, single_block_keyed_hash, single_block_keyed_hash_many_exact,
};
pub use single_chunk::{
    single_chunk_derive_key, single_chunk_hash, single_chunk_hash_portable_words,
    single_chunk_keyed_hash,
};

/// The number of bytes in a hash
pub const OUT_LEN: usize = 32;
/// The number of bytes in a key
pub const KEY_LEN: usize = 32;
/// The number of bytes in a block
pub const BLOCK_LEN: usize = 64;

/// The maximum number of inputs hashed in parallel with SIMD on the target, depends on the target
/// and enabled features.
///
/// Hashing many inputs at once with functions like [`single_block_hash_many_exact()`] is the most
/// efficient with a multiple of this number of inputs.
pub const MAX_SIMD_DEGREE: usize = blake3::platform::MAX_SIMD_DEGREE;

/// The number of bytes in a chunk, 1024.
///
/// You don't usually need to think about this number, but it often comes up in benchmarks, because
/// the maximum degree of parallelism used by the implementation equals the number of chunks.
pub const CHUNK_LEN: usize = 1024;

// While iterating the compression function within a chunk, the CV is
// represented as words, to avoid doing two extra endianness conversions for
// each compression in the portable implementation. But the hash_many interface
// needs to hash both input bytes and parent nodes, so its better for its
// output CVs to be represented as bytes.
type CVWords = [u32; 8];
type CVBytes = [u8; 32]; // little-endian

type BlockBytes = [u8; BLOCK_LEN];
type BlockWords = [u32; 16];

const IV: &CVWords = &[
    0x6A09_E667,
    0xBB67_AE85,
    0x3C6E_F372,
    0xA54F_F53A,
    0x510E_527F,
    0x9B05_688C,
    0x1F83_D9AB,
    0x5BE0_CD19,
];

const MSG_SCHEDULE: [[usize; 16]; 7] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8],
    [3, 4, 10, 12, 13, 2, 7, 14, 6, 5, 9, 0, 11, 15, 8, 1],
    [10, 7, 12, 9, 14, 3, 13, 15, 4, 0, 11, 2, 5, 8, 1, 6],
    [12, 13, 9, 11, 15, 10, 14, 8, 7, 2, 5, 3, 0, 1, 6, 4],
    [9, 14, 11, 5, 8, 12, 15, 1, 13, 3, 0, 10, 2, 6, 4, 7],
    [11, 15, 5, 0, 1, 9, 8, 6, 14, 10, 2, 12, 3, 4, 7, 13],
];

// These are the internal flags that we use to domain separate root/non-root,
// chunk/parent, and chunk beginning/middle/end. These get set at the high end
// of the block flags word in the compression function, so their values start
// high and go down.
const CHUNK_START: u8 = 1 << 0;
const CHUNK_END: u8 = 1 << 1;
const PARENT: u8 = 1 << 2;
const ROOT: u8 = 1 << 3;
const KEYED_HASH: u8 = 1 << 4;
const DERIVE_KEY_CONTEXT: u8 = 1 << 5;
const DERIVE_KEY_MATERIAL: u8 = 1 << 6;
