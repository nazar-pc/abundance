//! Storage items and the containers they are stored in
//!
//! A container occupies whole pages: [`StorageItemPrefix`], the fields of the storage item (see
//! [`fields`]) and zero padding to the end of the last page.
//!
//! Storage items of each page group kind form a chain: the prefix of every storage item has a
//! [`StorageItemLink`] to the previous storage item of its kind, so a storage item is only accepted
//! in the place where it was written. The prefix of a temporary storage item also has the link to
//! the last permanent storage item written in front of it, which it commits (see the crate
//! documentation). Every prefix also has the [`SessionValue`] of the opening of the database the
//! storage item was written in, so a storage item written again the same way after a crash gets a
//! different link.

pub(crate) mod fields;
#[cfg(test)]
mod tests;

use crate::storage_backend::{OwnedPages, SharedPages};
use crate::storage_item::fields::{
    AppendingFieldsWriter, CountingFieldsWriter, FieldsReader, FieldsWriter,
};
use ab_aligned_buffer::alignment::{Align16, Align4096, Alignment};
use ab_aligned_buffer::reader::ReadError;
use ab_aligned_buffer::{AllocationError, SharedAlignedBuffer};
use ab_blake3::{BLOCK_LEN, single_block_hash};
use ab_core_primitives::hashes::Blake3Hash;
use ab_io_type::trivial_type::TrivialType;
use blake3::hash;
use rand::TryRng;
use rand::rngs::{SysError, SysRng};
use std::{fmt, io};

/// Link to a storage item: the first bytes of its descriptor checksum
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemLink([u8; 16]);

impl StorageItemLink {
    /// Link of the header of the first page group of each log, which has no storage item before it
    pub(crate) const NONE: Self = Self([0; _]);

    /// Link to the storage item with `descriptor_checksum`
    fn new(descriptor_checksum: &Blake3Hash) -> Self {
        Self(
            *descriptor_checksum
                .first_chunk()
                .expect("Checksum is larger than a link; qed"),
        )
    }
}

/// Checksum of a storage item: the first bytes of its BLAKE3 hash
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemChecksum([u8; 16]);

impl fmt::Display for StorageItemChecksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }

        Ok(())
    }
}

impl StorageItemChecksum {
    /// Checksum of `storage_item` bytes
    fn new(storage_item: &[u8]) -> Self {
        Self(
            *hash(storage_item)
                .as_bytes()
                .first_chunk()
                .expect("Hash is larger than a checksum; qed"),
        )
    }
}

/// Random value chosen when the database is opened or formatted, so a storage item written again
/// after a crash never equals the one it replaces.
///
/// The same storage item may be written again in the place of one that was lost in a crash, like a
/// block that is imported again. Storage items written after the lost one link to it, so with a
/// different value they don't continue the log after the one written again.
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct SessionValue([u8; 3]);

impl SessionValue {
    /// Choose a new random value
    pub(crate) fn random() -> Result<Self, SysError> {
        let mut value = [0; _];
        SysRng.try_fill_bytes(&mut value)?;

        Ok(Self(value))
    }
}

/// Describes the storage item that follows [`StorageItemPrefix`]
#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(C)]
struct StorageItemDescriptor {
    sequence_number: u64,
    /// Size of the storage item in bytes
    storage_item_size: u32,
    /// Storage item variant, see [`StorageItem::write_fields()`]
    variant: u8,
    /// Session value of the opening of the database the storage item was written in
    session_value: SessionValue,
    /// Checksum of the storage item
    storage_item_checksum: StorageItemChecksum,
    /// Link to the storage item before this one
    previous_link: StorageItemLink,
    /// Link to the last permanent storage item written in front of a temporary storage item,
    /// [`StorageItemLink::NONE`] in a permanent storage item
    committed_link: StorageItemLink,
}

impl StorageItemDescriptor {
    /// Checksum of the descriptor
    fn checksum(&self) -> Blake3Hash {
        const {
            assert!(
                size_of::<Self>() == BLOCK_LEN,
                "Descriptor checksum is a single compression"
            );
        }

        Blake3Hash::new(
            single_block_hash(self.as_bytes()).expect("Exactly one block worth of data; qed"),
        )
    }
}

/// Prefix in front of every storage item.
///
/// The checksum of the descriptor rejects bytes that are not a prefix written by the database with
/// a single compression, before the size of the storage item is used. The checksum of the storage
/// item in the descriptor rejects a storage item other than the one the prefix was written for,
/// like the result of a torn write of several pages.
#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemPrefix {
    descriptor: StorageItemDescriptor,
    /// Checksum of the descriptor
    descriptor_checksum: Blake3Hash,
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
    /// Descriptor checksum mismatch
    #[error("Descriptor checksum mismatch: expected {expected}, actual {actual}")]
    DescriptorChecksumMismatch {
        expected: Blake3Hash,
        actual: Blake3Hash,
    },
    /// Storage item checksum mismatch
    #[error("Storage item checksum mismatch: expected {expected}, actual {actual}")]
    StorageItemChecksumMismatch {
        expected: StorageItemChecksum,
        actual: StorageItemChecksum,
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

/// What is known about a storage item before it is written
#[derive(Debug, Copy, Clone)]
pub(crate) struct StorageItemLayout {
    variant: u8,
    num_fields: u32,
    storage_item_size: u32,
    /// The number of pages necessary to write the storage item
    pub(crate) num_pages: u32,
}

impl StorageItemLayout {
    /// Count fields of `storage_item` and the pages necessary to write it
    pub(crate) fn new<SI>(storage_item: &SI) -> Result<Self, StorageItemError>
    where
        SI: StorageItem,
    {
        let mut writer = CountingFieldsWriter::default();
        let variant = storage_item.write_fields(&mut writer)?;

        Ok(Self {
            variant,
            num_fields: writer.num_fields(),
            storage_item_size: writer.storage_item_size()?,
            num_pages: writer.num_pages()?,
        })
    }
}

#[derive(Debug)]
pub(crate) struct StorageItemContainer<SI> {
    pub(crate) sequence_number: u64,
    pub(crate) storage_item: SI,
}

impl<SI> StorageItemContainer<SI>
where
    SI: StorageItem,
{
    /// Append the storage item with `layout` from [`StorageItemLayout::new()`] to `buffer` as
    /// `layout.num_pages` whole pages, linked to the storage item `previous_link` links to, with
    /// `committed_link` and `session_value`.
    ///
    /// `buffer` must end at a page boundary. Nothing is reallocated if the capacity of `buffer` is
    /// already sufficient.
    ///
    /// Returns the link to the written storage item.
    pub(crate) fn write_to_pages(
        &self,
        layout: StorageItemLayout,
        previous_link: StorageItemLink,
        committed_link: StorageItemLink,
        session_value: SessionValue,
        buffer: &mut OwnedPages,
    ) -> Result<StorageItemLink, AllocationError> {
        debug_assert!(
            buffer.len().is_multiple_of(OwnedPages::ALIGN),
            "Storage item must start at a page boundary"
        );

        const {
            assert!(
                StorageItemPrefix::SIZE.is_multiple_of(Align16::ALIGN),
                "Storage item after the prefix starts at a multiple of 16 bytes"
            );
        }

        let prefix_offset =
            usize::try_from(buffer.len()).expect("`u32` always fits into `usize`; qed");
        // The prefix is written once the checksum of the storage item is known
        buffer.append(&[0; size_of::<StorageItemPrefix>()])?;
        self.storage_item
            .write_fields(&mut AppendingFieldsWriter::new(buffer, layout.num_fields)?)?;

        let (prefix_bytes, storage_item_bytes) = buffer
            .as_mut_slice()
            .get_mut(prefix_offset..)
            .and_then(|bytes| bytes.split_at_mut_checked(size_of::<StorageItemPrefix>()))
            .expect("Prefix and storage item were appended above; qed");
        debug_assert_eq!(
            u32::try_from(storage_item_bytes.len()),
            Ok(layout.storage_item_size),
            "Storage item size must match the layout"
        );
        let descriptor = StorageItemDescriptor {
            sequence_number: self.sequence_number,
            storage_item_size: layout.storage_item_size,
            variant: layout.variant,
            session_value,
            storage_item_checksum: StorageItemChecksum::new(storage_item_bytes),
            previous_link,
            committed_link,
        };
        let prefix = StorageItemPrefix {
            descriptor,
            descriptor_checksum: descriptor.checksum(),
        };
        prefix_bytes.copy_from_slice(prefix.as_bytes());

        buffer.pad_to_alignment::<Align4096>()?;

        Ok(StorageItemLink::new(&prefix.descriptor_checksum))
    }

    /// The inverse of [`Self::write_to_pages()`], see [`EncodedStorageItem::read_from_pages()`]
    /// and [`EncodedStorageItem::decode()`].
    ///
    /// Returns the storage item container and the number of pages it occupies.
    pub(crate) fn read_from_pages(pages: &SharedPages) -> Result<(Self, u32), StorageItemError> {
        let storage_item = EncodedStorageItem::read_from_pages(pages)?;
        let num_pages = storage_item.num_pages;

        Ok((storage_item.decode()?, num_pages))
    }

    /// Write the storage item with `layout` with an optional page group header in front of it into
    /// `buffer`, replacing its contents.
    ///
    /// The first of them links to the storage item `previous_link` links to, both have
    /// `committed_link` and `session_value`.
    ///
    /// Returns the link to the storage item.
    #[inline(always)]
    pub(crate) fn write_pages_to_buffer<PageGroupHeader>(
        &self,
        layout: StorageItemLayout,
        maybe_page_group_header: Option<&StorageItemContainer<PageGroupHeader>>,
        previous_link: StorageItemLink,
        committed_link: StorageItemLink,
        session_value: SessionValue,
        buffer: &mut OwnedPages,
    ) -> io::Result<StorageItemLink>
    where
        PageGroupHeader: StorageItem,
    {
        // Content is replaced, so nothing is copied if the buffer has to grow
        buffer.truncate(0);
        let num_pages_to_write = layout.num_pages + u32::from(maybe_page_group_header.is_some());
        num_pages_to_write
            .checked_mul(OwnedPages::ALIGN)
            .ok_or(AllocationError::CapacityOverflow)
            .and_then(|length| buffer.try_ensure_capacity(length))
            .map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;

        let result = if let Some(page_group_header) = maybe_page_group_header {
            let page_group_header_layout = StorageItemLayout::new(&page_group_header.storage_item)
                .map_err(io::Error::other)?;
            page_group_header
                .write_to_pages(
                    page_group_header_layout,
                    previous_link,
                    committed_link,
                    session_value,
                    buffer,
                )
                .and_then(|page_group_header_link| {
                    self.write_to_pages(
                        layout,
                        page_group_header_link,
                        committed_link,
                        session_value,
                        buffer,
                    )
                })
        } else {
            self.write_to_pages(layout, previous_link, committed_link, session_value, buffer)
        };

        result.map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))
    }
}

/// Storage item whose checksums match, but whose fields are not decoded yet
#[derive(Debug)]
pub(crate) struct EncodedStorageItem {
    pub(crate) sequence_number: u64,
    /// Link to the storage item before this one
    pub(crate) previous_link: StorageItemLink,
    /// Link to the last permanent storage item written in front of a temporary storage item
    pub(crate) committed_link: StorageItemLink,
    /// Link to this storage item
    pub(crate) link: StorageItemLink,
    /// Storage item variant, see [`StorageItem::write_fields()`]
    pub(crate) variant: u8,
    storage_item: SharedAlignedBuffer<Align16>,
    /// The number of pages the storage item occupies
    pub(crate) num_pages: u32,
}

impl EncodedStorageItem {
    /// Read the storage item at the start of `pages` and check that it was written completely.
    ///
    /// The storage item references `pages` without copying.
    pub(crate) fn read_from_pages(pages: &SharedPages) -> Result<Self, StorageItemError> {
        let mut reader = pages.reader();

        let prefix = reader.read_trivial::<StorageItemPrefix>()?;
        let descriptor_checksum = prefix.descriptor.checksum();
        if descriptor_checksum != prefix.descriptor_checksum {
            return Err(StorageItemError::DescriptorChecksumMismatch {
                expected: descriptor_checksum,
                actual: prefix.descriptor_checksum,
            });
        }
        let StorageItemDescriptor {
            sequence_number,
            storage_item_size,
            variant,
            session_value: _,
            storage_item_checksum,
            previous_link,
            committed_link,
        } = prefix.descriptor;

        let storage_item = reader.read_buffer::<Align16>(storage_item_size)?;
        let actual_storage_item_checksum = StorageItemChecksum::new(&storage_item);
        if actual_storage_item_checksum != storage_item_checksum {
            return Err(StorageItemError::StorageItemChecksumMismatch {
                expected: actual_storage_item_checksum,
                actual: storage_item_checksum,
            });
        }

        Ok(Self {
            sequence_number,
            previous_link,
            committed_link,
            link: StorageItemLink::new(&descriptor_checksum),
            variant,
            storage_item,
            num_pages: reader.position().div_ceil(SharedPages::ALIGN),
        })
    }

    /// Decode fields of the storage item.
    ///
    /// Checksums match, so an error means the storage item was written by different code, like
    /// after a change of the format without a change of the database version.
    pub(crate) fn decode<SI>(self) -> Result<StorageItemContainer<SI>, StorageItemError>
    where
        SI: StorageItem,
    {
        let mut fields_reader = FieldsReader::new(&self.storage_item)?;
        let storage_item = SI::read_fields(self.variant, &mut fields_reader)?;
        fields_reader.finish()?;

        Ok(StorageItemContainer {
            sequence_number: self.sequence_number,
            storage_item,
        })
    }
}
