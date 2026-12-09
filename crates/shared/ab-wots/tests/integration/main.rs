#![expect(incomplete_features, reason = "generic_const_*")]
#![feature(
    gca_const_items,
    gca_macroless_args,
    gca_min_const_items,
    generic_const_items,
    min_adt_const_params
)]

// SHA-512 of the `sha2` crate can't be proven to not panic on Apple platforms, the rest of the code
// is exercised by other tests
#[cfg(all(
    feature = "sha2",
    not(all(feature = "no-panic", target_vendor = "apple"))
))]
mod sha2;
mod test_hasher;
mod wots_plus;
mod wots_plus_c;
