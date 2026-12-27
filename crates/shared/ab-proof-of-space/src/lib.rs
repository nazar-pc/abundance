//! Proof of space implementation
#![no_std]
#![expect(incomplete_features, reason = "generic_const_*")]
#![warn(rust_2018_idioms, missing_debug_implementations, missing_docs)]
#![feature(
    const_block_items,
    const_convert,
    const_trait_impl,
    gca_const_items,
    gca_macroless_args,
    gca_min_const_items,
    generic_const_items,
    impl_restriction,
    inherent_associated_types,
    integer_casts,
    integer_widen_truncate,
    mut_restriction,
    portable_simd,
    step_trait
)]
#![cfg_attr(all(test, feature = "alloc"), feature(float_erf))]
#![cfg_attr(feature = "parallel", feature(exact_size_is_empty, sync_unsafe_cell))]
#![cfg_attr(feature = "alloc", feature(maybe_uninit_fill, ptr_as_uninit))]

pub mod chia;
pub mod chiapos;
pub mod shim;

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "alloc")]
use ab_core_primitives::pieces::Record;
use ab_core_primitives::pos::{PosProof, PosSeed};
use ab_core_primitives::sectors::SBucket;
use ab_core_primitives::solutions::SolutionPosVerifier;
#[cfg(feature = "alloc")]
use alloc::boxed::Box;
#[cfg(feature = "alloc")]
use cast_as::CastFrom;
#[cfg(feature = "alloc")]
use core::fmt;
#[cfg(feature = "alloc")]
use core::hint;

/// Proof of space table type
#[derive(Debug, Clone, Copy)]
pub enum PosTableType {
    /// Chia table
    Chia,
    /// Shim table
    Shim,
}

// TODO: Return a single full proof and the rest as hashes instead to optimize memory usage and
//  parallelize compute more easily
/// Proof-of-space proofs
#[derive(Debug)]
#[cfg(feature = "alloc")]
#[repr(C)]
pub struct PosProofs {
    /// S-buckets at which proofs were found.
    ///
    /// S-buckets are grouped by 8, within each `u8` bits right to left (LSB) indicate the presence
    /// of a proof for corresponding s-bucket, so that the whole array of bytes can be thought as a
    /// large set of bits.
    ///
    /// There are always exactly [`Record::NUM_CHUNKS`] proofs produced/bits set to `1`. This is a
    /// protected invariant. [`PosProofs::for_s_bucket()`] relies on it, and so does plotting in
    /// the farmer, which encodes every record chunk with one of these proofs. Some of them may be
    /// [`PosProofs::PLACEHOLDER_PROOF`].
    pub mut(self) found_proofs: [u8; Record::NUM_S_BUCKETS / usize::cast_from(u8::BITS)],
    /// [`Record::NUM_CHUNKS`] proofs, corresponding to set bits of `found_proofs`.
    pub mut(self) proofs: [PosProof; const { Record::NUM_CHUNKS }],
}

// TODO: A method that returns hashed proofs (with SIMD) for all s-buckets for plotting
#[cfg(feature = "alloc")]
impl PosProofs {
    /// Proof for s-buckets that are marked as having a proof without actually having one.
    ///
    /// Very rarely there are fewer s-buckets with a proof than [`Record::NUM_CHUNKS`]. Then the
    /// first s-buckets without a proof are marked as having this one instead, which can be used for
    /// encoding like any other proof, but it is not a valid proof.
    pub const PLACEHOLDER_PROOF: [u8; PosProof::SIZE] = [0; PosProof::SIZE];

    /// Get proof for specified s-bucket (if exists), which may be [`Self::PLACEHOLDER_PROOF`].
    ///
    /// Note that this is not the most efficient API possible, so prefer using the `proofs` field
    /// directly if the use case allows.
    #[inline]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub fn for_s_bucket(&self, s_bucket: SBucket) -> Option<PosProof> {
        let proof_index = Self::proof_index_for_s_bucket(&self.found_proofs, s_bucket)?;

        // SAFETY: Protected invariant of the data structure
        unsafe {
            hint::assert_unchecked(proof_index < Record::NUM_CHUNKS);
        }

        Some(self.proofs[proof_index])
    }

    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    fn proof_index_for_s_bucket(
        found_proofs: &[u8; Record::NUM_S_BUCKETS / usize::cast_from(u8::BITS)],
        s_bucket: SBucket,
    ) -> Option<usize> {
        let bits_offset = usize::from(s_bucket);
        let found_proofs_byte_offset = bits_offset / usize::cast_from(u8::BITS);
        let found_proofs_bit_offset = u32::from(u16::from(s_bucket)) % u8::BITS;
        let (found_proofs_before, found_proofs_after) =
            found_proofs.split_at(found_proofs_byte_offset);
        if (found_proofs_after[0] & (1 << found_proofs_bit_offset)) == 0 {
            return None;
        }
        let proof_index = found_proofs_before
            .iter()
            .map(|&bits| bits.count_ones())
            .sum::<u32>()
            + found_proofs_after[0]
                .unbounded_shl(u8::BITS - found_proofs_bit_offset)
                .count_ones();

        Some(usize::cast_from(proof_index))
    }
}

// TODO: Think about redesigning this API now that proofs are the output rather than tables
/// Stateful table generator with better performance.
///
/// Prefer cloning it over creating multiple separate generators.
#[cfg(feature = "alloc")]
pub trait TableGenerator<T: Table>:
    fmt::Debug + Default + Clone + Send + Sync + Sized + 'static
{
    /// Create proofs with 32 bytes seed.
    ///
    /// There is also `Self::create_proofs_parallel()` that can achieve higher performance and
    /// lower latency at the cost of lower CPU efficiency and higher memory usage.
    fn create_proofs(&self, seed: &PosSeed) -> Box<PosProofs>;

    /// Almost the same as [`Self::create_proofs()`], but uses parallelism internally for better
    /// performance and lower latency at the cost of lower CPU efficiency and higher memory usage
    #[cfg(feature = "parallel")]
    fn create_proofs_parallel(&self, seed: &PosSeed) -> Box<PosProofs> {
        self.create_proofs(seed)
    }
}

/// Proof of space kind
pub trait Table: SolutionPosVerifier + Sized + Send + Sync + 'static {
    /// Proof of space table type
    const TABLE_TYPE: PosTableType;
    /// Instance that can be used to generate tables with better performance
    #[cfg(feature = "alloc")]
    type Generator: TableGenerator<Self>;

    /// Check whether proof created earlier is valid
    fn is_proof_valid(seed: &PosSeed, s_bucket: SBucket, proof: &PosProof) -> bool;

    /// Returns a stateful table generator with better performance
    #[cfg(feature = "alloc")]
    fn generator() -> Self::Generator {
        Self::Generator::default()
    }
}
