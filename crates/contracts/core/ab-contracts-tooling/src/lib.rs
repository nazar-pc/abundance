//! Low-level tooling around Abundance contracts

#![feature(const_convert, const_trait_impl, try_blocks)]

pub mod build;
pub mod convert;
pub mod recover;
pub mod target_specification;

/// Environment used in target specification
pub const TARGET_ENV: &str = "abundance";
