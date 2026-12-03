use crate::ClientDatabaseError;
use crate::storage_backend_adapter::storage_item::StorageItemError;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, StorageItemFields,
};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_io_type::trivial_type::TrivialType;

/// Parameters of the chain the database stores, which stay the same every time it is opened.
///
/// They are the first storage item after the header of the first page group.
/// [`ClientDatabase::open()`] writes them when the database doesn't have them yet and checks them
/// against the options otherwise.
///
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open()
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemPermanentChainParameters {
    /// Root of the genesis block of the chain the database stores
    pub(crate) genesis_root: BlockRoot,
    /// Block confirmation depth the database is opened with, see [`ClientDatabaseOptions`]
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(crate) block_confirmation_depth: BlockNumber,
}

impl StorageItemFields for StorageItemPermanentChainParameters {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(self)
    }

    #[inline(always)]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        reader.read_trivial().copied()
    }
}

impl StorageItemPermanentChainParameters {
    /// Check that the chain parameters `stored` in the database are the same as these
    pub(crate) fn check_stored(&self, stored: &Self) -> Result<(), ClientDatabaseError> {
        if stored.genesis_root != self.genesis_root {
            return Err(ClientDatabaseError::GenesisRootMismatch {
                expected: self.genesis_root,
                stored: stored.genesis_root,
            });
        }
        if stored.block_confirmation_depth != self.block_confirmation_depth {
            return Err(ClientDatabaseError::BlockConfirmationDepthMismatch {
                expected: self.block_confirmation_depth,
                stored: stored.block_confirmation_depth,
            });
        }

        Ok(())
    }
}
