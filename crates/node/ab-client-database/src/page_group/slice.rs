use crate::storage_backend::OwnedPages;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, SINGLE_FIELD_TABLE_SIZE, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{StorageItemError, StorageItemPrefix};
use ab_io_type::trivial_type::{AnyBitPattern, TrivialType};

/// The number of bytes in front of the entries: the prefix and the table of the only field
pub(crate) const ENTRIES_OFFSET: u32 = StorageItemPrefix::SIZE + SINGLE_FIELD_TABLE_SIZE;

/// Entries of a type that is valid for any bit pattern ([`AnyBitPattern`]), written as one field
#[derive(Debug)]
pub(crate) struct StorageItemSlice<Entry> {
    pub(crate) entries: Vec<Entry>,
}

impl<Entry> StorageItemFields for StorageItemSlice<Entry>
where
    Entry: AnyBitPattern,
{
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial_slice(&self.entries)
    }

    #[inline(always)]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        Ok(Self {
            entries: reader.read_trivial_slice()?.to_vec(),
        })
    }
}

impl<Entry> StorageItemSlice<Entry>
where
    Entry: TrivialType,
{
    /// The number of entries that fit into a storage item of a single page
    pub(crate) const NUM_ENTRIES_PER_PAGE: usize = {
        let num_entries = (OwnedPages::ALIGN - ENTRIES_OFFSET) / Entry::SIZE;
        assert!(num_entries > 0, "At least one entry fits into a page");

        let Ok(num_entries) = usize::try_from(num_entries) else {
            panic!("Entries of a page fit into `usize`");
        };
        num_entries
    };
}
