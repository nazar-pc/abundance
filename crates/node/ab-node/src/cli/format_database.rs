use crate::cli::CliCommand;
use crate::cli::run::{ChainKind, DatabaseSizeOptions};
use crate::storage_backend::FileStorageBackend;
use crate::{DEV_PAGE_GROUP_SIZE, Error, PAGE_GROUP_SIZE};
use ab_client_database::storage_backend::OwnedPages;
use ab_client_database::{
    ClientDatabase, ClientDatabaseError, ClientDatabaseFormatError, ClientDatabaseFormatOptions,
};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_direct_io_file::DirectIoFile;
use bytesize::ByteSize;
use clap::Parser;
use fs4::FileExt;
use std::fs::{OpenOptions, TryLockError};
use std::io;
use std::path::PathBuf;
use tracing::{info, warn};
use triomphe::Arc;

/// Error for [`FormatDb`]
#[derive(Debug, thiserror::Error)]
pub(crate) enum FormatDbError {
    /// Failed to open the database
    #[error("Failed to open the database: {error}")]
    OpenDatabase {
        /// Low-level error
        error: io::Error,
    },
    /// The database is already in use by another process
    #[error("The database is already in use by another process")]
    DatabaseInUse,
    /// Failed to lock the database
    #[error("Failed to lock the database: {error}")]
    LockDatabase {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to check whether the database is a block device
    #[error("Failed to check whether the database is a block device: {error}")]
    CheckBlockDevice {
        /// Low-level error
        error: io::Error,
    },
    /// Size specified for a block device
    #[error("`--size` can't be used with a block device, the whole device is used")]
    SizeOfBlockDevice,
    /// Failed to allocate the database
    #[error("Failed to allocate the database: {error}")]
    AllocateDatabase {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to instantiate the storage backend
    #[error("Failed to instantiate the storage backend: {error}")]
    InstantiateStorageBackend {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to get the size of the database
    #[error("Failed to get the size of the database: {error}")]
    DatabaseSize {
        /// Low-level error
        error: io::Error,
    },
    /// Failed to compute the minimum size of the database
    #[error("Failed to compute the minimum size of the database: {error}")]
    MinDatabaseSize {
        /// Low-level error
        error: ClientDatabaseError,
    },
    /// The database is smaller than the minimum size of the database
    #[error("The database is too small ({size}), the minimum size of the database is {min_size}")]
    DatabaseTooSmall {
        /// Size of the database
        size: ByteSize,
        /// The minimum size of the database
        min_size: ByteSize,
    },
    /// Failed to format the database
    #[error("Failed to format the database: {error}")]
    FormatDatabase {
        /// Low-level error
        #[from]
        error: ClientDatabaseFormatError,
    },
}

/// Format a database file/disk
#[derive(Debug, Parser)]
pub(crate) struct FormatDb {
    /// Path to the database/disk
    path: PathBuf,
    /// Database size to format a file to.
    ///
    /// The current size of the file is used when not specified. Not allowed for disks (block
    /// devices), the whole disk is used.
    #[arg(long)]
    size: Option<ByteSize>,
    /// Force formatting of the existing database
    #[arg(long)]
    force: bool,
    /// Chain to check the size of the database for.
    ///
    /// Without it, the size is only checked when the node opens the database.
    #[arg(long)]
    chain: Option<ChainKind>,
    /// Format the database for development mode.
    ///
    /// Implies following flags (unless customized):
    /// * `--chain dev` (unless specified explicitly)
    /// * `--upper-bound-history-size 1TiB` (unless specified explicitly)
    /// * `--upper-bound-global-history-size 10TiB` (unless specified explicitly)
    /// * `--orphaned-blocks-budget 256MiB` (unless specified explicitly)
    ///
    /// The database uses page groups of 64 MiB instead of 256 MiB.
    #[arg(long, verbatim_doc_comment)]
    dev: bool,
    /// Database size options, the same as for the `run` command
    #[clap(flatten)]
    database_size_options: DatabaseSizeOptions,
}

impl CliCommand for FormatDb {
    fn run(self) -> Result<(), Error> {
        Ok(self.run()?)
    }
}

impl FormatDb {
    #[tokio::main]
    async fn run(self) -> Result<(), FormatDbError> {
        let Self {
            path,
            size,
            force,
            mut chain,
            dev,
            mut database_size_options,
        } = self;

        let mut page_group_size = PAGE_GROUP_SIZE;

        // Development mode handling is limited to this section
        {
            if dev {
                if chain.is_none() {
                    chain = Some(ChainKind::Dev);
                }
                page_group_size = DEV_PAGE_GROUP_SIZE;
                database_size_options.set_dev_defaults();
            }
        }

        let maybe_min_num_pages = if let Some(chain) = chain {
            Some(
                ClientDatabase::<OwnedBeaconChainBlock, ()>::min_num_pages(
                    &database_size_options.client_database_options(chain, (), ()),
                    page_group_size,
                )
                .map_err(|error| FormatDbError::MinDatabaseSize { error })?,
            )
        } else {
            info!(
                "The size of the database is not checked without `--chain`, the node checks it \
                when it opens the database"
            );
            None
        };

        let open = |create| {
            let mut open_options = OpenOptions::new();
            open_options
                .read(true)
                .write(true)
                .create(create)
                .truncate(false);

            DirectIoFile::open(open_options, &path)
        };
        // Only a missing file is created, disks are opened as they are, which is also the only way
        // Windows opens them
        let mut maybe_file = open(false);
        if let Err(error) = &maybe_file
            && error.kind() == io::ErrorKind::NotFound
        {
            maybe_file = open(true);
        }
        let file = maybe_file.map_err(|error| FormatDbError::OpenDatabase { error })?;
        // The lock is advisory on Unix, it keeps other nodes and `format-db` away from the database
        match file.file().try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(FormatDbError::DatabaseInUse);
            }
            Err(TryLockError::Error(error)) => {
                // Some platforms may not support locking block devices
                if file.is_block_device().unwrap_or_default() {
                    warn!(
                        %error,
                        "Failed to lock the database block device, make sure it is not used by \
                        another process"
                    );
                } else {
                    return Err(FormatDbError::LockDatabase { error });
                }
            }
        }

        // A block device has a fixed size, the whole device is used
        if size.is_some()
            && file
                .is_block_device()
                .map_err(|error| FormatDbError::CheckBlockDevice { error })?
        {
            return Err(FormatDbError::SizeOfBlockDevice);
        }

        if let Some(min_num_pages) = maybe_min_num_pages {
            let size = match size {
                Some(size) => size,
                None => ByteSize::b(
                    file.len()
                        .map_err(|error| FormatDbError::DatabaseSize { error })?,
                ),
            };
            // The storage backend only uses whole pages
            if size.as_u64() / u64::from(OwnedPages::ALIGN) < u64::from(min_num_pages) {
                return Err(FormatDbError::DatabaseTooSmall {
                    size,
                    min_size: ByteSize::b(u64::from(min_num_pages) * u64::from(OwnedPages::ALIGN)),
                });
            }
        }

        if let Some(size) = size {
            let size = size.as_u64();

            // Allocating the whole file (`set_len` below can create a sparse file, which will cause
            // writes to fail later)
            file.file()
                .allocate(size)
                .map_err(|error| FormatDbError::AllocateDatabase { error })?;

            // Truncating the file (if necessary)
            file.set_len(size)
                .map_err(|error| FormatDbError::AllocateDatabase { error })?;
        }

        let storage_backend = FileStorageBackend::new(Arc::new(file))
            .map_err(|error| FormatDbError::InstantiateStorageBackend { error })?;

        ClientDatabase::<OwnedBeaconChainBlock, _>::format(
            &storage_backend,
            ClientDatabaseFormatOptions {
                page_group_size,
                force,
            },
        )
        .await?;

        Ok(())
    }
}
