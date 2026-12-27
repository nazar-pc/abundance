//! Opaque helpers for RV32 Zbc extension

// TODO: Remove once https://github.com/rust-lang/rust-clippy/issues/17498 is resolved
#![cfg_attr(
    all(
        any(miri, not(all(target_arch = "riscv32", target_feature = "zbc"))),
        any(
            all(
                target_arch = "aarch64",
                target_feature = "neon",
                target_feature = "aes"
            ),
            all(target_arch = "x86_64", target_feature = "pclmulqdq")
        ),
        not(feature = "no-panic")
    ),
    expect(
        clippy::items_after_statements,
        reason = "https://github.com/rust-lang/rust-clippy/issues/17498"
    )
)]

use crate::const_utils::ConstRange;
use const_fn_specialization::const_fn_specialization;

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub fn clmul(a: u32, b: u32) -> u32 {
    // TODO: Miri is excluded because corresponding intrinsic is not implemented there
    cfg_select! {
        all(not(miri), target_arch = "riscv32", target_feature = "zbkc") => {
            // SAFETY: Compile-time checked for supported feature
            unsafe { core::arch::riscv32::clmul_32(a, b) }
        }
        _ => clmul_internal(a, b).truncate::<u32>(),
    }
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub fn clmulh(a: u32, b: u32) -> u32 {
    // TODO: Miri is excluded because corresponding intrinsic is not implemented there
    cfg_select! {
        all(not(miri), target_arch = "riscv32", target_feature = "zbkc") => {
            // SAFETY: Compile-time checked for supported feature
            unsafe { core::arch::riscv32::clmulh_32(a, b) }
        }
        _ => (clmul_internal(a, b) >> 32).truncate::<u32>(),
    }
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub fn clmulr(a: u32, b: u32) -> u32 {
    // TODO: Miri is excluded because corresponding intrinsic is not implemented there
    cfg_select! {
        all(not(miri), target_arch = "riscv32", target_feature = "zbc") => {
            // SAFETY: Compile-time checked for supported feature
            unsafe { core::arch::riscv32::clmulr_32(a, b) }
        }
        _ => (clmul_internal(a, b) >> 31).truncate::<u32>(),
    }
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub const fn clmul(a: u32, b: u32) -> u32 {
    clmul_internal_generic(u64::from(a), u64::from(b)).truncate::<u32>()
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub const fn clmulh(a: u32, b: u32) -> u32 {
    (clmul_internal_generic(u64::from(a), u64::from(b)) >> 32).truncate::<u32>()
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub const fn clmulr(a: u32, b: u32) -> u32 {
    (clmul_internal_generic(u64::from(a), u64::from(b)) >> 31).truncate::<u32>()
}

/// Carryless multiplication helper
#[cfg(any(miri, not(all(target_arch = "riscv32", target_feature = "zbc"))))]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
fn clmul_internal(a: u32, b: u32) -> u64 {
    let a = u64::from(a);
    let b = u64::from(b);

    cfg_select! {
        all(
            target_arch = "aarch64",
            target_feature = "neon",
            target_feature = "aes"
        ) => {
            use core::arch::aarch64::vmull_p64;

            // SAFETY: Compile-time checked for supported feature
            // Only lower 32 bits of a and b are meaningful; result fits in 64 bits
            unsafe { vmull_p64(a, b).truncate::<u64>() }
        }
        all(target_arch = "x86_64", target_feature = "pclmulqdq") => {
            use core::arch::x86_64::{_mm_clmulepi64_si128, _mm_cvtsi64_si128};
            use core::simd::u64x2;

            // SAFETY: Compile-time checked for supported feature
            let result = unsafe {
                _mm_clmulepi64_si128(
                    _mm_cvtsi64_si128(a.cast_signed()),
                    _mm_cvtsi64_si128(b.cast_signed()),
                    0,
                )
            };
            // Result fits in 64 bits
            let [low, _high] = u64x2::from(result).to_array();

            low
        }
        _ => clmul_internal_generic(a, b),
    }
}

/// Generic carryless multiplication of two 32-bit values widened to `u64`, result fits in 64 bits
#[inline(always)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
const fn clmul_internal_generic(a: u64, b: u64) -> u64 {
    let mut result = 0u64;
    let mut b = b;
    for i in ConstRange::new(0, u32::BITS) {
        let bit = b & 1;
        result ^= a.wrapping_shl(i) & (0u64.wrapping_sub(bit));
        b >>= 1;
    }
    result
}
