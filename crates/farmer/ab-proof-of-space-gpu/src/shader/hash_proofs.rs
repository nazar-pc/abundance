#[cfg(all(test, not(miri), not(target_arch = "spirv")))]
mod gpu_tests;

use crate::shader::constants::NUM_CHUNKS;
use crate::shader::find_proofs::PROOF_U32_WORDS;
use cast_as::CastFrom;
use core::mem::MaybeUninit;
use spirv_std_nightly::glam::UVec3;
use spirv_std_nightly::spirv;

// TODO: Same number as hardcoded in `#[spirv(compute(threads(..)))]` below, can be removed once
//  https://github.com/Rust-GPU/rust-gpu/discussions/287 is resolved
pub const WORKGROUP_SIZE: u32 = 256;
const BLOCK_U32_WORDS: usize = ab_blake3::BLOCK_LEN / size_of::<u32>();
const HASH_U32_WORDS: usize = ab_blake3::OUT_LEN / size_of::<u32>();

const {
    assert!(
        NUM_CHUNKS
            .strict_cast::<u32>()
            .is_multiple_of(WORKGROUP_SIZE)
    );
}

/// Hash each proof, this is the only part of the proof that is necessary to encode a record
#[spirv(compute(threads(256), entry_point_name = "hash_proofs"))]
pub fn hash_proofs(
    #[spirv(global_invocation_id)] global_invocation_id: UVec3,
    #[spirv(storage_buffer, descriptor_set = 0, binding = 0)] proofs: &[u32; PROOF_U32_WORDS
         * NUM_CHUNKS],
    #[spirv(storage_buffer, descriptor_set = 0, binding = 1)] proof_hashes: &mut [MaybeUninit<[u32; HASH_U32_WORDS]>;
             NUM_CHUNKS],
) {
    let proof_index = usize::cast_from(global_invocation_id.x);

    let mut blocks = [[0; BLOCK_U32_WORDS]; PROOF_U32_WORDS.div_ceil(BLOCK_U32_WORDS)];
    for word_index in 0..PROOF_U32_WORDS {
        blocks[word_index / BLOCK_U32_WORDS][word_index % BLOCK_U32_WORDS] =
            proofs[proof_index * PROOF_U32_WORDS + word_index];
    }

    let num_bytes = const { (PROOF_U32_WORDS * size_of::<u32>()).strict_cast::<u32>() };
    proof_hashes[proof_index].write(ab_blake3::single_chunk_hash_portable_words(
        &blocks, num_bytes,
    ));
}
