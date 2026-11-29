pub(crate) mod fields;
#[cfg(test)]
mod tests;

use crate::storage_backend::{OwnedPages, SharedPages};
use crate::storage_backend_adapter::PageGroupKind;
use crate::storage_backend_adapter::storage_item::fields::{
    AppendingFieldsWriter, CountingFieldsWriter, FieldsReader, FieldsWriter,
};
use ab_aligned_buffer::AllocationError;
use ab_aligned_buffer::alignment::{Align16, Align4096};
use ab_aligned_buffer::reader::ReadError;
use ab_blake3::single_block_hash;
use ab_core_primitives::hashes::Blake3Hash;
use blake3::hash;
use std::fmt;

/// The minimum overhead that the storage item will have due to the way it is stored on disk
pub(crate) const fn min_segment_item_overhead() -> usize {
    // Align buffer used by storage item to 16 bytes
    let prefix_size = StorageItemContainer::<()>::prefix_size().next_multiple_of(size_of::<u128>());

    prefix_size + StorageItemContainer::<()>::suffix_size()
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum StorageItemError {
    /// Need more bytes
    #[error("Need {0} more bytes")]
    NeedMoreBytes(usize),
    /// Unknown storage item variant
    #[error("Unknown storage item variant {0}")]
    UnknownStorageItemVariant(u8),
    /// Invalid data length
    #[error("Invalid data length {data_type}: expected {expected}, actual {actual}")]
    InvalidDataLength {
        data_type: &'static str,
        expected: usize,
        actual: usize,
    },
    /// Invalid slice length, which must be a multiple of the size of a value
    #[error("Invalid slice length {data_type}: expected multiple of {value_size}, actual {actual}")]
    InvalidSliceLength {
        data_type: &'static str,
        value_size: usize,
        actual: usize,
    },
    /// Lengths of fields don't add up to the size of the storage item
    #[error(
        "Lengths of fields add up to {fields_size} bytes, while storage item has \
        {available_bytes} bytes for them"
    )]
    InvalidFieldLengths {
        fields_size: u64,
        available_bytes: usize,
    },
    /// Storage item has fewer fields than expected
    #[error("Storage item has fewer fields than expected")]
    MissingField,
    /// Storage item has more fields than expected
    #[error("Storage item has {num_fields} more fields than expected")]
    UnexpectedFields { num_fields: usize },
    /// Invalid data alignment
    #[error("Invalid data alignment {data_type}")]
    InvalidDataAlignment { data_type: &'static str },
    /// Checksum mismatch
    #[error("Checksum mismatch: expected {expected}, actual {actual}")]
    ChecksumMismatch {
        expected: Blake3Hash,
        actual: Blake3Hash,
    },
    /// Repeat checksum mismatch
    #[error("Repeat checksum mismatch: expected {expected}, actual {actual}")]
    RepeatChecksumMismatch {
        expected: Blake3Hash,
        actual: Blake3Hash,
    },
    /// Storage item checksum mismatch
    #[error("Storage item checksum mismatch: expected {expected}, actual {actual}")]
    StorageItemChecksumMismatch {
        expected: Blake3Hash,
        actual: Blake3Hash,
    },
    /// Invalid buffer contents
    #[error("Invalid buffer contents")]
    InvalidBufferContents,
    /// Storage item is too large
    #[error("Storage item is too large")]
    StorageItemTooLarge,
}

impl From<ReadError> for StorageItemError {
    #[inline(always)]
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::NotEnoughBytes { missing } => {
                Self::NeedMoreBytes(usize::try_from(missing.get()).unwrap_or(usize::MAX))
            }
            ReadError::Misaligned { alignment: _ } => Self::InvalidDataAlignment {
                data_type: "storage item data",
            },
        }
    }
}

pub(crate) trait StorageItem: fmt::Debug + Send + Sync + Sized + 'static {
    /// Write fields of the storage item, see [`fields::StorageItemFields::write_fields()`].
    ///
    /// Returns the storage item variant.
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter;

    /// The inverse of [`Self::write_fields()`], see
    /// [`fields::StorageItemFields::read_fields()`]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError>;
}

/// Storage item that maps to a unique page group kind
pub(crate) trait UniqueStorageItem: StorageItem {
    /// Unique page group for this storage item
    fn page_group_kind() -> PageGroupKind;
}

#[derive(Debug)]
pub(super) struct StorageItemContainer<SI> {
    pub(super) sequence_number: u64,
    pub(super) storage_item: SI,
}

impl<SI> StorageItemContainer<SI> {
    const fn prefix_size() -> usize {
        // Sequence number + enum variant + storage item size + checksum
        size_of::<u64>() + size_of::<u8>() + size_of::<u32>() + size_of::<Blake3Hash>()
    }

    const fn suffix_size() -> usize {
        // Storage item checksum + repeat of prefix checksum
        size_of::<Blake3Hash>() * 2
    }
}

/// What is known about a storage item before it is written, see
/// [`StorageItemContainer::layout()`]
#[derive(Debug, Copy, Clone)]
pub(super) struct StorageItemLayout {
    variant: u8,
    num_fields: u32,
    storage_item_size: u32,
    /// The number of pages necessary to write the storage item
    pub(super) num_pages: u32,
}

impl<SI> StorageItemContainer<SI>
where
    SI: StorageItem,
{
    /// Count fields of the storage item and the pages necessary to write it
    pub(super) fn layout(&self) -> Result<StorageItemLayout, StorageItemError> {
        let mut writer = CountingFieldsWriter::default();
        let variant = self.storage_item.write_fields(&mut writer)?;
        let storage_item_size = writer.storage_item_size()?;

        let num_bytes = u32::try_from(min_segment_item_overhead())
            .ok()
            .and_then(|overhead| storage_item_size.checked_add(overhead))
            .ok_or(StorageItemError::StorageItemTooLarge)?;

        Ok(StorageItemLayout {
            variant,
            num_fields: writer.num_fields(),
            storage_item_size,
            num_pages: num_bytes.div_ceil(OwnedPages::ALIGN),
        })
    }

    /// Append the storage item with `layout` from [`Self::layout()`] to `buffer` as
    /// `layout.num_pages` whole pages.
    ///
    /// `buffer` must end at a page boundary. Nothing is reallocated if the capacity of `buffer` is
    /// already sufficient.
    pub(super) fn write_to_pages(
        &self,
        layout: StorageItemLayout,
        buffer: &mut OwnedPages,
    ) -> Result<(), AllocationError> {
        debug_assert!(
            buffer.len().is_multiple_of(OwnedPages::ALIGN),
            "Storage item must start at a page boundary"
        );

        let mut prefix = [0; StorageItemContainer::<()>::prefix_size()];
        let (before_checksum, checksum_bytes) =
            prefix.split_at_mut(size_of::<u64>() + size_of::<u8>() + size_of::<u32>());
        let (sequence_number_bytes, remainder) = before_checksum.split_at_mut(size_of::<u64>());
        let (storage_item_variant_bytes, storage_item_size_bytes) =
            remainder.split_at_mut(size_of::<u8>());
        sequence_number_bytes.copy_from_slice(&self.sequence_number.to_le_bytes());
        storage_item_variant_bytes.copy_from_slice(&[layout.variant]);
        storage_item_size_bytes.copy_from_slice(&layout.storage_item_size.to_le_bytes());
        let checksum =
            single_block_hash(before_checksum).expect("Less than one block worth of data; qed");
        checksum_bytes.copy_from_slice(&checksum);

        buffer.append(&prefix)?;
        // Storage item starts at a multiple of 16 bytes after the prefix
        buffer.pad_to_alignment::<Align16>()?;
        let storage_item_offset = buffer.len();
        self.storage_item
            .write_fields(&mut AppendingFieldsWriter::new(buffer, layout.num_fields)?)?;
        debug_assert_eq!(
            buffer.len() - storage_item_offset,
            layout.storage_item_size,
            "Storage item size must match the layout"
        );

        let storage_item_checksum = *hash(
            buffer
                .as_slice()
                .get(
                    usize::try_from(storage_item_offset)
                        .expect("`u32` always fits into `usize`; qed")..,
                )
                .expect("Storage item was appended above; qed"),
        )
        .as_bytes();
        buffer.append(&storage_item_checksum)?;
        buffer.append(&checksum)?;
        buffer.pad_to_alignment::<Align4096>()
    }

    /// The inverse of [`Self::write_to_pages()`].
    ///
    /// Pages start with the storage item, which references them without copying.
    ///
    /// Returns the storage item container and the number of pages it occupies.
    pub(super) fn read_from_pages(pages: &SharedPages) -> Result<(Self, u32), StorageItemError> {
        let mut reader = pages.reader();

        let prefix_bytes =
            reader.read_bytes_array::<{ StorageItemContainer::<()>::prefix_size() }>()?;
        let (sequence_number_bytes, remainder) = prefix_bytes.split_at(size_of::<u64>());
        let (storage_item_variant_bytes, remainder) = remainder.split_at(size_of::<u8>());
        let (storage_item_size_bytes, checksum_bytes) = remainder.split_at(size_of::<u32>());
        let checksum = Blake3Hash::new(
            single_block_hash(&prefix_bytes[..prefix_bytes.len() - checksum_bytes.len()])
                .expect("Less than one block worth of data; qed"),
        );

        if checksum.as_slice() != checksum_bytes {
            return Err(StorageItemError::ChecksumMismatch {
                expected: checksum,
                actual: Blake3Hash::new(checksum_bytes.try_into().expect("Correct length; qed")),
            });
        }

        let sequence_number = u64::from_le_bytes(
            sequence_number_bytes
                .try_into()
                .expect("Correct length; qed"),
        );
        let storage_item_variant = storage_item_variant_bytes[0];
        let storage_item_size = u32::from_le_bytes(
            storage_item_size_bytes
                .try_into()
                .expect("Correct length; qed"),
        );

        // Storage item starts at a multiple of 16 bytes after the prefix
        reader.read_to_alignment::<Align16>()?;
        let storage_item = reader.read_buffer::<Align16>(storage_item_size)?;

        let suffix_bytes =
            reader.read_bytes_array::<{ StorageItemContainer::<()>::suffix_size() }>()?;
        let (storage_item_checksum_bytes, prefix_checksum_repeat_bytes) =
            suffix_bytes.split_at(size_of::<Blake3Hash>());

        if checksum.as_slice() != prefix_checksum_repeat_bytes {
            return Err(StorageItemError::RepeatChecksumMismatch {
                expected: checksum,
                actual: Blake3Hash::new(
                    prefix_checksum_repeat_bytes
                        .try_into()
                        .expect("Correct length; qed"),
                ),
            });
        }

        let storage_item_checksum = Blake3Hash::from(hash(&storage_item));
        if storage_item_checksum.as_slice() != storage_item_checksum_bytes {
            return Err(StorageItemError::StorageItemChecksumMismatch {
                expected: storage_item_checksum,
                actual: Blake3Hash::new(
                    storage_item_checksum_bytes
                        .try_into()
                        .expect("Correct length; qed"),
                ),
            });
        }

        let mut fields_reader = FieldsReader::new(&storage_item)?;
        let storage_item = SI::read_fields(storage_item_variant, &mut fields_reader)?;
        fields_reader.finish()?;
        let num_pages = reader.position().div_ceil(SharedPages::ALIGN);

        Ok((
            Self {
                sequence_number,
                storage_item,
            },
            num_pages,
        ))
    }
}
