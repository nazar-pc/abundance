use crate::storage_backend_adapter::storage_item::StorageItemError;
use crate::storage_backend_adapter::storage_item::fields::{
    CountingFieldsWriter, FieldsReader, FieldsWriter,
};
use crate::test_utils::storage_item_with_fields;
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_io_type::trivial_type::TrivialType;
use std::assert_matches;

/// Lengths of fields around alignment boundaries, including no fields and empty fields
const FIELD_LENS: &[&[usize]] = &[
    &[],
    &[0],
    &[1],
    &[16],
    &[17],
    &[0, 0],
    &[15, 1, 33],
    &[16, 0, 8],
];

/// Fields of `lens` bytes, each filled with a different byte
fn fields(lens: &[usize]) -> Vec<Vec<u8>> {
    lens.iter()
        .zip(1..)
        .map(|(&len, byte)| vec![byte; len])
        .collect()
}

/// Storage item with `fields`
fn storage_item(fields: &[Vec<u8>]) -> SharedAlignedBuffer {
    storage_item_with_fields(&fields.iter().map(Vec::as_slice).collect::<Vec<_>>())
}

/// Size of the table in front of `num_fields` fields, including padding
fn table_size(num_fields: usize) -> usize {
    (size_of::<u32>() * (num_fields + 1)).next_multiple_of(16)
}

#[test]
fn written_fields_are_read_back() {
    for lens in FIELD_LENS {
        let fields = fields(lens);
        let storage_item = storage_item(&fields);

        let mut counting_writer = CountingFieldsWriter::default();
        for field in &fields {
            counting_writer.write_field(field).unwrap();
        }
        assert_eq!(
            usize::try_from(counting_writer.num_fields()).unwrap(),
            fields.len()
        );
        assert_eq!(
            counting_writer.storage_item_size().unwrap(),
            storage_item.len()
        );

        // The number of fields and their lengths, then fields at multiples of 16 bytes
        let mut expected_bytes = Vec::new();
        expected_bytes.extend_from_slice(u32::try_from(fields.len()).unwrap().as_bytes());
        for field in &fields {
            expected_bytes.extend_from_slice(u32::try_from(field.len()).unwrap().as_bytes());
        }
        for field in &fields {
            expected_bytes.resize(expected_bytes.len().next_multiple_of(16), 0);
            expected_bytes.extend_from_slice(field);
        }
        expected_bytes.resize(expected_bytes.len().max(table_size(0)), 0);
        assert_eq!(storage_item.as_slice(), expected_bytes, "{lens:?}");

        let mut reader = FieldsReader::new(&storage_item).unwrap();
        for (index, field) in fields.iter().enumerate() {
            assert_eq!(reader.num_remaining_fields(), fields.len() - index);
            if index.is_multiple_of(2) {
                let buffer = reader.read_buffer().unwrap();
                assert_eq!(buffer.as_slice(), field);
                // References the storage item without copying
                if !field.is_empty() {
                    assert!(
                        storage_item
                            .as_slice()
                            .as_ptr_range()
                            .contains(&buffer.as_slice().as_ptr())
                    );
                }
            } else {
                assert_eq!(reader.read_bytes().unwrap(), field);
            }
        }
        assert_matches!(reader.read_bytes(), Err(StorageItemError::MissingField));
        reader.finish().unwrap();

        if !fields.is_empty() {
            assert_matches!(
                FieldsReader::new(&storage_item).unwrap().finish(),
                Err(StorageItemError::UnexpectedFields { num_fields })
                    if num_fields == fields.len()
            );
        }
    }
}

#[test]
fn fields_must_take_whole_storage_item() {
    for lens in FIELD_LENS {
        let bytes = storage_item(&fields(lens)).as_slice().to_vec();
        let table_size = table_size(lens.len());
        let fields_size = bytes.len() - table_size;

        for len in 0..bytes.len() {
            let truncated_storage_item = SharedAlignedBuffer::from_bytes(&bytes[..len]);
            let result = FieldsReader::new(&truncated_storage_item);
            if len < table_size {
                assert_matches!(
                    result,
                    Err(StorageItemError::NeedMoreBytes(_)),
                    "{lens:?} {len}"
                );
            } else {
                assert_matches!(
                    result,
                    Err(StorageItemError::InvalidFieldLengths {
                        fields_size: error_fields_size,
                        available_bytes,
                    }) if error_fields_size == fields_size as u64
                        && available_bytes == len - table_size,
                    "{lens:?} {len}"
                );
            }
        }

        for num_extra_bytes in [1, 16] {
            let mut bytes = bytes.clone();
            bytes.resize(bytes.len() + num_extra_bytes, 0);
            assert_matches!(
                FieldsReader::new(&SharedAlignedBuffer::from_bytes(&bytes)),
                Err(StorageItemError::InvalidFieldLengths {
                    fields_size: error_fields_size,
                    available_bytes,
                }) if error_fields_size == fields_size as u64
                    && available_bytes == fields_size + num_extra_bytes,
                "{lens:?} {num_extra_bytes}"
            );
        }
    }
}

/// Lengths in the table are not trusted, a corrupted one doesn't result in a large allocation or
/// an overflow
#[test]
fn corrupted_table_is_rejected() {
    let mut bytes = [0; 16];
    bytes[..size_of::<u32>()].copy_from_slice(u32::MAX.as_bytes());
    assert_matches!(
        FieldsReader::new(&SharedAlignedBuffer::from_bytes(&bytes)),
        Err(StorageItemError::NeedMoreBytes(_))
    );

    let mut bytes = storage_item(&fields(&[16, 1])).as_slice().to_vec();
    for length_offset in [4, 8] {
        bytes[length_offset..][..size_of::<u32>()].copy_from_slice(u32::MAX.as_bytes());
    }
    assert_matches!(
        FieldsReader::new(&SharedAlignedBuffer::from_bytes(&bytes)),
        Err(StorageItemError::InvalidFieldLengths {
            fields_size,
            available_bytes: 17,
        }) if fields_size == u64::from(u32::MAX).next_multiple_of(16) + u64::from(u32::MAX)
    );
}

#[test]
fn trivial_fields_must_have_valid_length() {
    let value = 0x0102_0304_0506_0708_u64;
    let value_bytes = value.as_bytes();
    let values = [value; 2];
    let values_bytes = values.as_bytes();
    let storage_item = storage_item_with_fields(&[
        value_bytes,
        &value_bytes[1..],
        &[],
        values_bytes,
        &values_bytes[1..],
    ]);
    let mut reader = FieldsReader::new(&storage_item).unwrap();

    assert_eq!(*reader.read_trivial::<u64>().unwrap(), value);
    assert_matches!(
        reader.read_trivial::<u64>(),
        Err(StorageItemError::InvalidDataLength {
            data_type: "u64",
            expected: 8,
            actual: 7,
        })
    );
    assert_eq!(reader.read_trivial_slice::<u64>().unwrap(), []);
    assert_eq!(reader.read_trivial_slice::<u64>().unwrap(), [value, value]);
    assert_matches!(
        reader.read_trivial_slice::<u64>(),
        Err(StorageItemError::InvalidSliceLength {
            data_type: "u64",
            value_size: 8,
            actual: 15,
        })
    );
}
