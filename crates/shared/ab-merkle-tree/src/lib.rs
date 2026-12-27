//! High-performance Merkle Tree and related data structures (Merkle Mountain Range, Sparse Merkle
//! Tree).
//!
//! This crate contains several high-performance Merkle Tree implementations and related data
//! structures, many of which are a subset of each other.
//!
//! These implementations can be an order of magnitude faster than traditional implementations by
//! leveraging the ability of hash functions like BLAKE3 to hash multiple blocks at once with SIMD.
//! Typical Merkle Tree crates only allow customizing a hash function of two leaves, which makes it
//! impossible to benefit from the inherent strength of such hash functions.
//!
//! Currently [`BalancedMerkleTree`], [`UnbalancedMerkleTree`], [`MerkleMountainRange`] and
//! [`SparseMerkleTree`] are available.
//!
//! [`BalancedMerkleTree`] is an optimized special case of [`UnbalancedMerkleTree`], which is in
//! turn an optimized version of [`MerkleMountainRange`], and all 3 will return the same results for
//! identical inputs and hasher.
//!
//! [`SparseMerkleTree`] is a special kind of Merkle Tree, usually of intractable size, where most
//! of the leaves are empty (missing). It will also produce the same root as other trees in case the
//! tree doesn't have any empty leaves, though it is unlikely to happen in practice.
//!
//! [`BalancedMerkleTree`]: balanced::BalancedMerkleTree
//! [`MerkleMountainRange`]: mmr::MerkleMountainRange
//! [`UnbalancedMerkleTree`]: unbalanced::UnbalancedMerkleTree
//! [`SparseMerkleTree`]: sparse::SparseMerkleTree
//!
//! All trees are generic over [`MerkleHasher`], which can hash many pairs of nodes at once and
//! defines the size of nodes. Hashers are created from a runtime context
//! ([`MerkleHasher::Context`]), which is `()` for hashers without state and which tree methods
//! that hash take as their first argument. Hashers that don't depend on the number of leaves are
//! created with [`SizeIndependentMerkleHasher`], which is implemented for all hashers without a
//! context that implement [`Default`], otherwise with [`MerkleHasherForTreeSize`], which is
//! implemented for all hashers that implement [`SizeIndependentMerkleHasher`]. Trees that don't
//! know the number of leaves upfront only support hashers that implement
//! [`SizeIndependentMerkleHasher`], and [`MerkleMountainRange`], which keeps peaks between method
//! calls, only supports hashers without a context.
//!
//! `blake3` module contains the BLAKE3 hasher and aliases of all trees that use it (requires
//! `blake3` feature).
//!
//! Does not require a standard library (`no_std`), most APIs are usable without an allocator, never
//! panics.

#![expect(incomplete_features, reason = "generic_const_*")]
#![feature(
    const_block_items,
    const_convert,
    const_default,
    const_trait_impl,
    gca_const_items,
    gca_macroless_args,
    gca_min_const_items,
    generic_const_items,
    integer_widen_truncate,
    iter_advance_by,
    maybe_uninit_uninit_array_transpose,
    phantom_variance_markers,
    trusted_len
)]
#![no_std]

pub mod balanced;
mod batching;
#[cfg(feature = "blake3")]
pub mod blake3;
pub mod mmr;
pub mod sparse;
pub mod unbalanced;

#[cfg(feature = "alloc")]
extern crate alloc;

/// Hash function for inner nodes of Merkle Trees.
///
/// Hashing of many pairs at once is a part of the API, such that hash functions like BLAKE3 can use
/// SIMD to hash multiple pairs in parallel.
///
/// Hashers used with [`SparseMerkleTree`] must never hash nodes into all zeroes, see its docs for
/// details.
///
/// [`SparseMerkleTree`]: sparse::SparseMerkleTree
pub trait MerkleHasher {
    /// Size of a node hash in bytes
    const OUT_LEN: usize;
    /// Number of pairs [`Self::hash_pairs()`] hashes in parallel, 1 for hashers that hash pairs one
    /// by one.
    ///
    /// Trees size batches of pairs and buffers for them accordingly, such that hashers without
    /// parallelism don't pay for batching. Must be a power of two that is not larger than 64.
    const PARALLEL_PAIRS: usize = 1;

    /// Runtime state hashers are created from, `()` for hashers without state.
    ///
    /// It is passed by value, so hashers with large state use a reference as the context (for
    /// example `&'a [u8; 32]`, with a lifetime on the hasher).
    type Context: Copy;

    /// Hash a pair of nodes together
    fn hash_pair(&self, pair: &[[u8; Self::OUT_LEN]; 2]) -> [u8; Self::OUT_LEN];

    /// Similar to [`Self::hash_pair()`], but hashes multiple pairs at once.
    ///
    /// The default implementation hashes pairs one by one, hash functions that can do better
    /// should override it. An override must return the same as [`Self::hash_pair()`] for each pair,
    /// because trees mix both.
    #[inline(always)]
    fn hash_pairs<const NUM_PAIRS: usize>(
        &self,
        pairs: &[[[u8; Self::OUT_LEN]; 2]; NUM_PAIRS],
    ) -> [[u8; Self::OUT_LEN]; NUM_PAIRS] {
        pairs.each_ref().map(|pair| self.hash_pair(pair))
    }

    /// Root of an [`UnbalancedMerkleTree`] or [`MerkleMountainRange`] with a single leaf.
    ///
    /// The default implementation returns the leaf unchanged, which keeps a tree of trees the
    /// same as a single larger tree. Hashers that depend on the tree size should hash the leaf
    /// instead, otherwise the size isn't committed to when the tree has a single leaf and no inner
    /// nodes.
    ///
    /// [`UnbalancedMerkleTree`]: unbalanced::UnbalancedMerkleTree
    /// [`MerkleMountainRange`]: mmr::MerkleMountainRange
    #[inline(always)]
    fn hash_single_leaf(&self, leaf: &[u8; Self::OUT_LEN]) -> [u8; Self::OUT_LEN] {
        *leaf
    }
}

/// Creates hashers that don't depend on the tree size.
///
/// Hashers without a context implement [`Default`] and get this trait through the blanket
/// implementation, hashers with a context implement it directly.
pub const trait SizeIndependentMerkleHasher: MerkleHasher + Sized {
    /// Create a hasher from `context`
    fn new(context: Self::Context) -> Self;
}

/// Hashers without a context that implement [`Default`] are created with it
const impl<H> SizeIndependentMerkleHasher for H
where
    H: MerkleHasher<Context = ()> + [const] Default,
{
    #[inline(always)]
    fn new((): Self::Context) -> Self {
        H::default()
    }
}

/// Creates hashers for trees with a known number of leaves.
///
/// A hasher either ignores the tree size, in which case it implements
/// [`SizeIndependentMerkleHasher`] and gets this trait through the blanket implementation, or
/// depends on it, in which case it implements this trait directly and must not implement
/// [`SizeIndependentMerkleHasher`]. It can't be both: the two implementations would conflict.
pub const trait MerkleHasherForTreeSize: MerkleHasher + Sized {
    /// Create a hasher from `context` for a tree with `num_leaves` leaves
    fn new_for_tree_size(context: Self::Context, num_leaves: u64) -> Self;
}

/// Hashers that implement [`SizeIndependentMerkleHasher`] ignore the tree size
const impl<H> MerkleHasherForTreeSize for H
where
    H: [const] SizeIndependentMerkleHasher,
{
    #[inline(always)]
    fn new_for_tree_size(context: Self::Context, _num_leaves: u64) -> Self {
        H::new(context)
    }
}
