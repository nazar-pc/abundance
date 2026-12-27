//! Addresses of WOTS+ keys in FIPS 205 (SLH-DSA)

#[cfg(test)]
mod tests;

/// Size of the compressed address `ADRSc` of SHA2 instantiations in bytes
#[cfg(feature = "sha2")]
pub(crate) const COMPRESSED_ADDRESS_BYTES: usize = 22;

/// Size of the address `ADRS` of SHAKE instantiations in bytes
#[cfg(feature = "shake")]
pub(crate) const ADDRESS_BYTES: usize = 32;

/// Type of hash call that an address is used for
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
pub(crate) enum AddressType {
    /// Chain steps (`WOTS_HASH`)
    ChainStep = 0,
    /// Public key compression (`WOTS_PK`)
    PublicKey = 1,
    /// Chain secrets (`WOTS_PRF`)
    ChainSecret = 5,
    /// Message digest of WOTS+C in SPHINCS+C (`SPX_ADDR_TYPE_COMPRESS_WOTS`)
    #[cfg(feature = "shake")]
    MessageDigest = 7,
}

const impl From<AddressType> for u8 {
    #[inline(always)]
    #[expect(clippy::as_conversions, reason = "Discriminant of the enum")]
    fn from(value: AddressType) -> Self {
        value as u8
    }
}

/// Address of a WOTS+ key in SLH-DSA
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyAddress {
    /// Layer of the hypertree
    pub layer: u8,
    /// Index of the tree within the layer
    pub tree: u64,
    /// Index of the key within the tree
    pub key_pair: u32,
}

impl KeyAddress {
    /// Compressed address `ADRSc` of SHA2 instantiations of type `address_type` with the last two
    /// words set to `word1` and `word2`
    #[cfg(feature = "sha2")]
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(crate) fn compressed(
        &self,
        address_type: AddressType,
        word1: u32,
        word2: u32,
    ) -> [u8; COMPRESSED_ADDRESS_BYTES] {
        let [t0, t1, t2, t3, t4, t5, t6, t7] = self.tree.to_be_bytes();
        let [k0, k1, k2, k3] = self.key_pair.to_be_bytes();
        let [a0, a1, a2, a3] = word1.to_be_bytes();
        let [b0, b1, b2, b3] = word2.to_be_bytes();
        [
            self.layer,
            t0,
            t1,
            t2,
            t3,
            t4,
            t5,
            t6,
            t7,
            u8::from(address_type),
            k0,
            k1,
            k2,
            k3,
            a0,
            a1,
            a2,
            a3,
            b0,
            b1,
            b2,
            b3,
        ]
    }

    /// Address `ADRS` of SHAKE instantiations of type `address_type` with the last two words set
    /// to `word1` and `word2`
    #[cfg(feature = "shake")]
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(crate) fn full(
        &self,
        address_type: AddressType,
        word1: u32,
        word2: u32,
    ) -> [u8; ADDRESS_BYTES] {
        let [t0, t1, t2, t3, t4, t5, t6, t7] = self.tree.to_be_bytes();
        let [k0, k1, k2, k3] = self.key_pair.to_be_bytes();
        let [a0, a1, a2, a3] = word1.to_be_bytes();
        let [b0, b1, b2, b3] = word2.to_be_bytes();
        [
            0,
            0,
            0,
            self.layer,
            0,
            0,
            0,
            0,
            t0,
            t1,
            t2,
            t3,
            t4,
            t5,
            t6,
            t7,
            0,
            0,
            0,
            u8::from(address_type),
            k0,
            k1,
            k2,
            k3,
            a0,
            a1,
            a2,
            a3,
            b0,
            b1,
            b2,
            b3,
        ]
    }
}
