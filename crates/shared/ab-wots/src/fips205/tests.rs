use super::{AddressType, KeyAddress};

const KEY: KeyAddress = KeyAddress {
    layer: 0x12,
    tree: 0x0123_4567_89ab_cdef,
    key_pair: 0x0a0b_0c0d,
};

/// Layout of FIPS 205 section 11.2: layer (1 byte), tree (8 bytes), type (1 byte), key pair and two
/// more words (4 bytes each), all big-endian
#[cfg(feature = "sha2")]
#[test]
fn compressed_address() {
    assert_eq!(
        KEY.compressed(AddressType::ChainSecret, 0x0102_0304, 0x0506_0708),
        [
            0x12, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x05, 0x0a, 0x0b, 0x0c, 0x0d,
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08,
        ]
    );
}
