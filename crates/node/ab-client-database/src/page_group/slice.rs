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

    /// The number of entries that can be added without increasing the number of pages this storage
    /// item occupies
    pub(crate) fn num_free_entries_in_last_page(&self) -> usize {
        let (page_size, entries_offset) = const {
            assert!(size_of::<Entry>() > 0, "Entries take space");
            let Ok(page_size) = usize::try_from(OwnedPages::ALIGN) else {
                panic!("Page size fits into `usize`");
            };
            let Ok(entries_offset) = usize::try_from(ENTRIES_OFFSET) else {
                panic!("Entries offset fits into `usize`");
            };
            (page_size, entries_offset)
        };
        let num_free_bytes = self
            .entries
            .len()
            .checked_mul(size_of::<Entry>())
            .and_then(|entries_len| entries_len.checked_add(entries_offset))
            .and_then(|num_bytes| {
                let num_occupied_bytes = num_bytes.checked_next_multiple_of(page_size)?;
                num_occupied_bytes.checked_sub(num_bytes)
            })
            .expect("Entries in memory take at most `isize::MAX` bytes; qed");

        num_free_bytes / size_of::<Entry>()
    }
}
