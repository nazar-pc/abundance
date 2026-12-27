//! Core primitives for the protocol

#![cfg_attr(any(target_os = "none", target_os = "unknown"), no_std)]
#![warn(rust_2018_idioms, missing_debug_implementations, missing_docs)]
#![feature(
    const_block_items,
    const_cmp,
    const_convert,
    const_default,
    const_option_ops,
    const_trait_impl,
    const_try,
    gca_const_items,
    gca_min_const_items,
    impl_restriction,
    inherent_associated_types,
    integer_casts,
    integer_widen_truncate,
    min_adt_const_params,
    mut_restriction,
    portable_simd,
    step_trait,
    trusted_len
)]
#![cfg_attr(feature = "alloc", feature(maybe_uninit_fill))]
#![expect(incomplete_features, reason = "generic_const_*")]

pub mod address;
pub mod balance;
pub mod block;
#[cfg(feature = "scale-codec")]
pub mod checksum;
pub mod farm_commitments;
pub mod hashes;
mod nano_u256;
pub mod pieces;
pub mod pos;
pub mod pot;
pub mod replot_schedule;
pub mod sectors;
pub mod segments;
pub mod shard;
pub mod solutions;
pub mod transaction;
pub mod trees;
pub mod wots_plus_c_seal;

#[cfg(feature = "alloc")]
extern crate alloc;

const {
    assert!(
        size_of::<usize>() >= size_of::<u32>(),
        "Must be at least 32-bit platform"
    );
}
