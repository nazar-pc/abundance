use crate::cli::CliCommand;
use crate::storage_backend::FileStorageBackend;
use crate::{Error, PAGE_GROUP_SIZE};
use ab_client_database::{ClientDatabase, ClientDatabaseFormatError, ClientDatabaseFormatOptions};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_direct_io_file::DirectIoFile;
use bytesize::ByteSize;
use clap::Parser;
use std::fs::{OpenOptions, TryLockError};
use std::io;
use std::path::PathBuf;
use tracing::warn;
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
    /// Database size to format to (for files).
    ///
    /// For disks (block devices) can be skipped.
    #[arg(long)]
    size: Option<ByteSize>,
    /// Force formatting of the existing database
    #[arg(long)]
    force: bool,
}

impl CliCommand for FormatDb {
    fn run(self) -> Result<(), Error> {
        Ok(self.run()?)
    }
}

impl FormatDb {
    #[tokio::main]
    async fn run(self) -> Result<(), FormatDbError> {
        let Self { path, size, force } = self;

        let file = DirectIoFile::open(
            {
                let mut open_options = OpenOptions::new();
                open_options
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false);

                open_options
            },
            path,
        )
        .map_err(|error| FormatDbError::OpenDatabase { error })?;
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

        if let Some(size) = size {
            let size = size.as_u64();

            // Allocating the whole file (`set_len` below can create a sparse file, which will cause
            // writes to fail later)
            file.allocate(size)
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
                page_group_size: PAGE_GROUP_SIZE,
                force,
            },
        )
        .await?;

        Ok(())
    }
}
