//! Opaque helpers for Zbc extension

use crate::const_utils::ConstRange;
use const_fn_specialization::const_fn_specialization;

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub fn clmul(a: u64, b: u64) -> u64 {
    // TODO: Miri is excluded because corresponding intrinsic is not implemented there
    cfg_select! {
        all(not(miri), target_arch = "riscv64", target_feature = "zbkc") => {
            // SAFETY: Compile-time checked for supported feature
            unsafe { core::arch::riscv64::clmul_64(a, b) }
        }
        _ => clmul_internal(a, b).truncate::<u64>(),
    }
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub fn clmulh(a: u64, b: u64) -> u64 {
    // TODO: Miri is excluded because corresponding intrinsic is not implemented there
    cfg_select! {
        all(not(miri), target_arch = "riscv64", target_feature = "zbkc") => {
            // SAFETY: Compile-time checked for supported feature
            unsafe { core::arch::riscv64::clmulh_64(a, b) }
        }
        _ => (clmul_internal(a, b) >> 64).truncate::<u64>(),
    }
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub fn clmulr(a: u64, b: u64) -> u64 {
    // TODO: Miri is excluded because corresponding intrinsic is not implemented there
    cfg_select! {
        all(not(miri), target_arch = "riscv64", target_feature = "zbc") => {
            // SAFETY: Compile-time checked for supported feature
            unsafe { core::arch::riscv64::clmulr_64(a, b) }
        }
        _ => (clmul_internal(a, b) >> 63).truncate::<u64>(),
    }
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub const fn clmul(a: u64, b: u64) -> u64 {
    clmul_internal_generic(a, b).truncate::<u64>()
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub const fn clmulh(a: u64, b: u64) -> u64 {
    (clmul_internal_generic(a, b) >> 64).truncate::<u64>()
}

#[const_fn_specialization]
#[inline(always)]
#[doc(hidden)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
pub const fn clmulr(a: u64, b: u64) -> u64 {
    (clmul_internal_generic(a, b) >> 63).truncate::<u64>()
}

/// Carryless multiplication helper
#[cfg(any(miri, not(all(target_arch = "riscv64", target_feature = "zbc"))))]
#[inline(always)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
fn clmul_internal(a: u64, b: u64) -> u128 {
    cfg_select! {
        all(
            target_arch = "aarch64",
            target_feature = "neon",
            target_feature = "aes"
        ) => {
            use core::arch::aarch64::vmull_p64;

            // SAFETY: Compile-time checked for supported feature
            unsafe { vmull_p64(a, b) }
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
            let [low, high] = u64x2::from(result).to_array();

            u128::from(low) | (u128::from(high) << u64::BITS)
        }
        _ => clmul_internal_generic(a, b),
    }
}

/// Generic carryless multiplication of two 64-bit values, result fits in 128 bits
#[inline(always)]
#[cfg_attr(feature = "no-panic", no_panic_const::no_panic)]
const fn clmul_internal_generic(a: u64, b: u64) -> u128 {
    let mut result = 0u128;
    let a = u128::from(a);
    let mut b = b;
    for i in ConstRange::new(0, u64::BITS) {
        let bit = u128::from(b & 1);
        result ^= a.wrapping_shl(i) & (0u128.wrapping_sub(bit));
        b >>= 1u8;
    }
    result
}
