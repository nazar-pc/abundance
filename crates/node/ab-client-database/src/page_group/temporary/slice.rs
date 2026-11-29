use crate::storage_backend::OwnedPages;
use crate::storage_backend_adapter::storage_item::fields::{
    FieldsReader, FieldsWriter, SINGLE_FIELD_TABLE_SIZE, StorageItemFields,
};
use crate::storage_backend_adapter::storage_item::{StorageItemError, StorageItemPrefix};
use ab_io_type::trivial_type::AnyBitPattern;

/// Entries of a type that is valid for any bit pattern ([`AnyBitPattern`]), written as one field
#[derive(Debug)]
pub(crate) struct StorageItemTemporarySlice<Entry> {
    pub(crate) entries: Vec<Entry>,
}

impl<Entry> StorageItemFields for StorageItemTemporarySlice<Entry>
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

impl<Entry> StorageItemTemporarySlice<Entry> {
    /// The number of entries that can be added without increasing the number of pages this storage
    /// item occupies
    pub(crate) fn num_free_entries_in_last_page(&self) -> usize {
        const {
            assert!(size_of::<Entry>() > 0, "Entries take space");
        }

        let num_free_bytes = self
            .entries
            .len()
            .checked_mul(size_of::<Entry>())
            .and_then(|entries_len| {
                entries_len.checked_add(SINGLE_FIELD_TABLE_SIZE + size_of::<StorageItemPrefix>())
            })
            .and_then(|num_bytes| {
                let num_occupied_bytes =
                    num_bytes.checked_next_multiple_of(OwnedPages::ALIGN as usize)?;
                num_occupied_bytes.checked_sub(num_bytes)
            })
            .expect("Entries in memory take at most `isize::MAX` bytes; qed");

        num_free_bytes / size_of::<Entry>()
    }
}
