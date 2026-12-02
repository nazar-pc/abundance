use crate::cli::CliCommand;
use crate::storage_backend::FileStorageBackend;
use crate::{Error, PAGE_GROUP_SIZE};
use ab_client_database::{ClientDatabase, ClientDatabaseFormatError, ClientDatabaseFormatOptions};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use ab_direct_io_file::DirectIoFile;
use bytesize::ByteSize;
use clap::Parser;
use fs4::FileExt;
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

        if let Some(size) = size {
            // A block device has a fixed size, the whole device is used
            if file
                .is_block_device()
                .map_err(|error| FormatDbError::CheckBlockDevice { error })?
            {
                return Err(FormatDbError::SizeOfBlockDevice);
            }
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
                page_group_size: PAGE_GROUP_SIZE,
                force,
            },
        )
        .await?;

        Ok(())
    }
}
