//! Consensus node CLI

#![feature(
    const_block_items,
    const_convert,
    const_trait_impl,
    default_field_values,
    integer_casts
)]

mod cli;
mod storage_backend;

use crate::cli::CliCommand;
use crate::cli::format_database::{FormatDb, FormatDbError};
use crate::cli::run::{Run, RunError};
use ab_cli_utils::{init_logger, raise_fd_limit, set_exit_on_panic};
use ab_client_database::storage_backend::OwnedPages;
use bytesize::ByteSize;
use clap::Parser;
use std::num::NonZeroU32;

#[cfg(not(miri))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// This is the current recommended page group size.
///
/// It might become customizable in the future, but should not be necessary for now.
const PAGE_GROUP_SIZE: NonZeroU32 = NonZeroU32::new(
    (ByteSize::mib(256).as_u64() / u64::from(OwnedPages::ALIGN)).strict_cast::<u32>(),
)
.expect("Not zero; qed");
/// Page group size of databases formatted in `--dev` mode.
///
/// Smaller page groups make the minimum size of the database smaller.
const DEV_PAGE_GROUP_SIZE: NonZeroU32 = NonZeroU32::new(
    (ByteSize::mib(64).as_u64() / u64::from(OwnedPages::ALIGN)).strict_cast::<u32>(),
)
.expect("Not zero; qed");

/// Node CLI
#[derive(Debug, Parser)]
#[clap(about, version)]
enum Cli {
    /// Format a database file/disk
    FormatDb(FormatDb),
    /// Run the blockchain node
    Run(Run),
}

#[derive(Debug, thiserror::Error)]
enum Error {
    /// Format database error
    #[error("Format database error: {0}")]
    FormatDb(#[from] FormatDbError),
    /// Run error
    #[error("Run error: {0}")]
    Run(#[from] RunError),
}

fn main() -> Result<(), Error> {
    set_exit_on_panic();
    init_logger();
    raise_fd_limit();

    match Cli::parse() {
        Cli::FormatDb(cmd) => cmd.run(),
        Cli::Run(cmd) => cmd.run(),
    }
}
