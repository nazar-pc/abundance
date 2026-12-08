//! Encoding of storage items as a sequence of byte fields.
//!
//! The layout is as follows:
//! * the number of fields: `u32`
//! * the length of each field in bytes: `u32`
//! * padding to the 16-bytes boundary
//! * each field, with padding to the 16-bytes boundary in front of every field but the first one
//!
//! Every field starts at a multiple of 16 bytes from the beginning of the storage item, which is
//! aligned to 16 bytes in memory, so fields can be mapped onto trivial types directly. The last
//! field is not followed by padding, the size of the storage item ends where the last field ends.

#[cfg(test)]
mod tests;

use crate::storage_backend::OwnedPages;
use crate::storage_item::{StorageItemError, StorageItemPrefix};
use ab_aligned_buffer::alignment::{Align16, Alignment};
use ab_aligned_buffer::reader::SharedAlignedBufferReader;
use ab_aligned_buffer::{AllocationError, SharedAlignedBuffer};
use ab_io_type::trivial_type::{AnyBitPattern, TrivialType};
use std::any::type_name;
use std::slice;

/// Size of the table of `num_fields` field lengths in front of the fields, including padding
pub(crate) const fn table_size(num_fields: u32) -> Option<u32> {
    let Some(table_size) = num_fields.checked_add(1) else {
        return None;
    };
    let Some(table_size) = table_size.checked_mul(u32::SIZE) else {
        return None;
    };
    table_size.checked_next_multiple_of(Align16::ALIGN)
}

/// Size of the table in front of a single field, which is the overhead of a storage item that
/// consists of one field
pub(crate) const SINGLE_FIELD_TABLE_SIZE: u32 = table_size(1).expect("Small number; qed");

/// Writes fields of a storage item, see [`StorageItemFields::write_fields()`]
pub(crate) trait FieldsWriter {
    /// Error of a write
    type Error;

    /// Write a field with `bytes`
    fn write_field(&mut self, bytes: &[u8]) -> Result<(), Self::Error>;

    /// Write a field with the bytes of `value`, see [`FieldsReader::read_trivial()`]
    #[inline(always)]
    fn write_trivial<T>(&mut self, value: &T) -> Result<(), Self::Error>
    where
        T: TrivialType,
    {
        self.write_field(T::slice_as_bytes(slice::from_ref(value)))
    }

    /// Write a field with the bytes of `values`, see [`FieldsReader::read_trivial_slice()`]
    #[inline(always)]
    fn write_trivial_slice<T>(&mut self, values: &[T]) -> Result<(), Self::Error>
    where
        T: TrivialType,
    {
        self.write_field(T::slice_as_bytes(values))
    }
}

/// Fields of a storage item
pub(crate) trait StorageItemFields: Sized {
    /// Write fields of the storage item.
    ///
    /// Fields are counted and their sizes are added up before they are written, so the same fields
    /// must be written every time.
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter;

    /// The inverse of [`Self::write_fields()`].
    ///
    /// Buffers returned by [`FieldsReader::read_buffer()`] reference the memory of the storage
    /// item, which may be large. Those that are kept in memory for a long time should be made
    /// standalone.
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError>;
}

/// Counts fields and adds up their sizes without writing them
#[derive(Debug, Default)]
pub(crate) struct CountingFieldsWriter {
    num_fields: u32,
    /// Size from the beginning of the first field to the end of the last field
    fields_size: u32,
}

impl FieldsWriter for CountingFieldsWriter {
    type Error = StorageItemError;

    #[inline(always)]
    fn write_field(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.fields_size = u32::try_from(bytes.len())
            .ok()
            .and_then(|field_size| {
                self.fields_size
                    .checked_next_multiple_of(Align16::ALIGN)?
                    .checked_add(field_size)
            })
            .ok_or(StorageItemError::StorageItemTooLarge)?;
        self.num_fields = self
            .num_fields
            .checked_add(1)
            .ok_or(StorageItemError::StorageItemTooLarge)?;

        Ok(())
    }
}

impl CountingFieldsWriter {
    /// The number of fields written so far
    #[inline(always)]
    pub(crate) fn num_fields(&self) -> u32 {
        self.num_fields
    }

    /// Size of the storage item with the fields written so far
    #[inline(always)]
    pub(crate) fn storage_item_size(&self) -> Result<u32, StorageItemError> {
        table_size(self.num_fields)
            .and_then(|table_size| table_size.checked_add(self.fields_size))
            .ok_or(StorageItemError::StorageItemTooLarge)
    }

    /// The number of pages of a container with the fields written so far, see [`StorageItemPrefix`]
    #[inline(always)]
    pub(crate) fn num_pages(&self) -> Result<u32, StorageItemError> {
        self.storage_item_size()?
            .checked_add(StorageItemPrefix::SIZE)
            .map(|num_bytes| num_bytes.div_ceil(OwnedPages::ALIGN))
            .ok_or(StorageItemError::StorageItemTooLarge)
    }
}

/// Appends fields to pages
#[derive(Debug)]
pub(crate) struct AppendingFieldsWriter<'a> {
    buffer: &'a mut OwnedPages,
    /// Offset of the length of the next field in the table
    next_length_offset: usize,
    /// The number of fields in the table that were not written yet
    num_remaining_fields: u32,
}

impl FieldsWriter for AppendingFieldsWriter<'_> {
    type Error = AllocationError;

    #[inline(always)]
    fn write_field(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        let field_size =
            u32::try_from(bytes.len()).map_err(|_error| AllocationError::CapacityOverflow)?;
        self.num_remaining_fields = self.num_remaining_fields.checked_sub(1).expect(
            "Fields are the same as when they were counted for the table in the constructor; qed",
        );
        self.buffer
            .as_mut_slice()
            .get_mut(self.next_length_offset..)
            .and_then(|bytes| bytes.first_chunk_mut::<{ size_of::<u32>() }>())
            .expect("Not all fields in the table were written, so the offset is within it; qed")
            .copy_from_slice(field_size.as_bytes());
        self.next_length_offset = self
            .next_length_offset
            .checked_add(size_of::<u32>())
            .expect("Within the table that was appended in the constructor; qed");

        self.buffer.pad_to_alignment::<Align16>()?;
        self.buffer.append(bytes)
    }
}

impl<'a> AppendingFieldsWriter<'a> {
    /// Append the table for `num_fields` fields to `buffer`, whose length must be a multiple of 16
    /// bytes. Lengths in the table are filled as fields are written.
    #[inline(always)]
    pub(crate) fn new(
        buffer: &'a mut OwnedPages,
        num_fields: u32,
    ) -> Result<Self, AllocationError> {
        debug_assert!(
            buffer.len().is_multiple_of(Align16::ALIGN),
            "Storage item must start at a multiple of 16 bytes"
        );

        buffer.append(num_fields.as_bytes())?;
        let next_length_offset =
            usize::try_from(buffer.len()).expect("`u32` always fits into `usize`; qed");
        for _ in 0..num_fields {
            buffer.append(0_u32.as_bytes())?;
        }
        buffer.pad_to_alignment::<Align16>()?;

        Ok(Self {
            buffer,
            next_length_offset,
            num_remaining_fields: num_fields,
        })
    }
}

/// Reads fields of a storage item, see [`StorageItemFields::read_fields()`]
#[derive(Debug)]
pub(crate) struct FieldsReader<'a> {
    reader: SharedAlignedBufferReader<'a, Align16>,
    /// Lengths of fields that were not read yet, they add up to the remaining bytes of the reader
    /// with padding in front of every field
    lengths: &'a [u32],
}

impl<'a> FieldsReader<'a> {
    /// Create a reader of the fields of `storage_item`.
    ///
    /// Lengths of all fields are checked against the size of the storage item here, so reads of
    /// fields only check what the field is supposed to contain.
    #[inline]
    pub(crate) fn new(
        storage_item: &'a SharedAlignedBuffer<Align16>,
    ) -> Result<Self, StorageItemError> {
        let mut reader = storage_item.reader();
        let num_fields = *reader.read_trivial::<u32>()?;
        let lengths = reader.read_trivial_slice::<u32>(num_fields)?;
        reader.read_to_alignment::<Align16>()?;

        let fields_size = lengths
            .iter()
            .try_fold(0_u64, |fields_size, &length| {
                fields_size
                    .checked_next_multiple_of(u64::from(Align16::ALIGN))?
                    .checked_add(u64::from(length))
            })
            .expect("At most `u32::MAX / 4` fields of at most `u32::MAX` bytes each; qed");
        let available_bytes = reader.remaining().len();
        if usize::try_from(fields_size) != Ok(available_bytes) {
            return Err(StorageItemError::InvalidFieldLengths {
                fields_size,
                available_bytes,
            });
        }

        Ok(Self { reader, lengths })
    }

    /// The number of fields that were not read yet
    #[inline(always)]
    pub(crate) fn num_remaining_fields(&self) -> usize {
        self.lengths.len()
    }

    /// The number of bytes of fields that were not read yet, including padding
    #[inline(always)]
    pub(crate) fn num_remaining_bytes(&self) -> usize {
        self.reader.remaining().len()
    }

    /// Check that all fields were read
    #[inline(always)]
    pub(crate) fn finish(self) -> Result<(), StorageItemError> {
        if self.lengths.is_empty() {
            Ok(())
        } else {
            Err(StorageItemError::UnexpectedFields {
                num_fields: self.lengths.len(),
            })
        }
    }

    /// Read the next field as a buffer that references the memory of the storage item
    #[inline]
    pub(crate) fn read_buffer(&mut self) -> Result<SharedAlignedBuffer<Align16>, StorageItemError> {
        let length = self.next_length()?;
        Ok(self
            .reader
            .read_buffer(length)
            .expect("Lengths were checked in the constructor, padding was read; qed"))
    }

    /// Read the next field as bytes
    #[inline]
    pub(crate) fn read_bytes(&mut self) -> Result<&'a [u8], StorageItemError> {
        let length = self.next_length()?;
        Ok(self
            .reader
            .read_bytes(length)
            .expect("Lengths were checked in the constructor; qed"))
    }

    /// Read the next field as a value of a trivial type
    #[inline]
    pub(crate) fn read_trivial<T>(&mut self) -> Result<&'a T, StorageItemError>
    where
        T: TrivialType,
    {
        const {
            assert!(T::ALIGNMENT.get() <= 16, "Fields are aligned to 16 bytes");
        }

        let bytes = self.read_bytes()?;
        if bytes.len() != size_of::<T>() {
            return Err(StorageItemError::InvalidDataLength {
                data_type: type_name::<T>(),
                expected: size_of::<T>(),
                actual: bytes.len(),
            });
        }

        T::try_from_bytes_exact(bytes).ok_or(StorageItemError::InvalidBufferContents)
    }

    /// Read the next field as a slice of values of a trivial type, their number follows from the
    /// length of the field
    #[inline]
    pub(crate) fn read_trivial_slice<T>(&mut self) -> Result<&'a [T], StorageItemError>
    where
        T: AnyBitPattern,
    {
        const {
            assert!(T::ALIGNMENT.get() <= 16, "Fields are aligned to 16 bytes");
            assert!(
                size_of::<T>() > 0,
                "Number of values follows from the length"
            );
        }

        let bytes = self.read_bytes()?;
        if !bytes.len().is_multiple_of(size_of::<T>()) {
            return Err(StorageItemError::InvalidSliceLength {
                data_type: type_name::<T>(),
                value_size: size_of::<T>(),
                actual: bytes.len(),
            });
        }

        let (values, _remainder) = T::slice_from_bytes(bytes, bytes.len() / size_of::<T>())
            .expect("Field is aligned to 16 bytes and contains whole values of `T`; qed");
        Ok(values)
    }

    /// Length of the next field, the reader is moved to its beginning
    #[inline(always)]
    fn next_length(&mut self) -> Result<u32, StorageItemError> {
        let (&length, lengths) = self
            .lengths
            .split_first()
            .ok_or(StorageItemError::MissingField)?;
        self.lengths = lengths;
        self.reader
            .read_to_alignment::<Align16>()
            .expect("Lengths were checked in the constructor; qed");

        Ok(length)
    }
}
