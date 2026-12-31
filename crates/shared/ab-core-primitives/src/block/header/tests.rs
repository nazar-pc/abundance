use crate::block::BlockRoot;
use crate::block::header::{BlockHeaderSeal, BlockHeaderWotsPlusCSeal, SealKeyCommitmentProof};
use crate::farm_commitments::SealKeyHashingKeys;
use crate::hashes::Blake3Hash;
use crate::solutions::ShardMembershipCommitmentsRoot;
use crate::trees::SealKeyCommitmentsMerkleTree;
use crate::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSecretSeed, WotsPlusCSealSignature,
};
use ab_io_type::trivial_type::TrivialType;
use cast_as::CastFrom;
use core::array;
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, MaxEncodedLen};

const SECRET_SEED: WotsPlusCSealSecretSeed = WotsPlusCSealSecretSeed::new([1; _]);
const PRE_SEAL_HASH: Blake3Hash = Blake3Hash::new([2; _]);

fn derive_hashing_keys(shard_membership_commitments_root: u8) -> SealKeyHashingKeys {
    SealKeyHashingKeys::derive(
        &BlockRoot::default(),
        &ShardMembershipCommitmentsRoot::new([shard_membership_commitments_root; _]),
    )
}

#[test]
fn wots_plus_c_seal_size() {
    assert_eq!(
        usize::cast_from(BlockHeaderWotsPlusCSeal::SIZE),
        WotsPlusCSealKeyIndex::SIZE + SealKeyCommitmentProof::SIZE + WotsPlusCSealSignature::SIZE
    );
    assert_eq!(
        SealKeyCommitmentProof::SIZE,
        20 * WotsPlusCSealPublicKey::SIZE
    );
    assert_eq!(BlockHeaderWotsPlusCSeal::SIZE, 588);
}

/// An encoded seal is the seal type followed by the seal, parsing rejects other seal types
#[test]
fn seal_parsing() {
    // WOTS+C is the only seal type
    assert_eq!(BlockHeaderSeal::MIN_SIZE, 589);
    assert_eq!(BlockHeaderSeal::MAX_SIZE, 589);

    let wots_plus_c_seal = BlockHeaderWotsPlusCSeal {
        key_index: WotsPlusCSealKeyIndex::new(1).unwrap(),
        ..BlockHeaderWotsPlusCSeal::default()
    };
    // Seal type, seal and one more byte
    let mut bytes = [0; 590];
    bytes[1..589].copy_from_slice(wots_plus_c_seal.as_bytes());
    bytes[589] = 3;
    let (seal, remainder) = BlockHeaderSeal::try_from_bytes(&bytes).unwrap();
    assert!(matches!(seal, BlockHeaderSeal::WotsPlusC(seal) if *seal == wots_plus_c_seal));
    assert_eq!(remainder, [3]);

    bytes[0] = 1;
    assert!(BlockHeaderSeal::try_from_bytes(&bytes).is_none());
}

/// Parsing rejects seals with key indices that are out of range
#[test]
fn wots_plus_c_seal_parsing() {
    let mut bytes = BlockHeaderWotsPlusCSeal::default().as_bytes().to_vec();
    assert_eq!(
        BlockHeaderWotsPlusCSeal::try_from_bytes_exact(&bytes),
        Some(&BlockHeaderWotsPlusCSeal::default())
    );

    // The key index comes first, this is index `NUM_KEYS`
    bytes[..WotsPlusCSealKeyIndex::SIZE].copy_from_slice(&[0x00, 0x00, 0x10]);
    assert_eq!(BlockHeaderWotsPlusCSeal::try_from_bytes_exact(&bytes), None);
}

/// SCALE encoding is the same as the bytes of the seal, decoding rejects seals with key indices
/// that are out of range
#[cfg(feature = "scale-codec")]
#[test]
fn wots_plus_c_seal_scale_codec() {
    let seal = BlockHeaderWotsPlusCSeal {
        key_index: WotsPlusCSealKeyIndex::new(WotsPlusCSealKeyIndex::NUM_KEYS - 1).unwrap(),
        ..BlockHeaderWotsPlusCSeal::default()
    };
    let mut bytes = seal.encode();
    assert_eq!(bytes, seal.as_bytes());
    assert_eq!(
        BlockHeaderWotsPlusCSeal::max_encoded_len(),
        usize::cast_from(BlockHeaderWotsPlusCSeal::SIZE)
    );
    assert_eq!(
        BlockHeaderWotsPlusCSeal::decode(&mut bytes.as_slice()),
        Ok(seal)
    );

    // The key index comes first, this is index `NUM_KEYS`
    bytes[..WotsPlusCSealKeyIndex::SIZE].copy_from_slice(&[0x00, 0x00, 0x10]);
    BlockHeaderWotsPlusCSeal::decode(&mut bytes.as_slice()).unwrap_err();
}

/// The seal recovers the root its path leads to from the public key of the seal key, and anything
/// that differs leads elsewhere
#[test]
#[cfg_attr(
    miri,
    ignore = "Generates keys and signs, which takes minutes under Miri"
)]
fn wots_plus_c_seal_key_commitments_root() {
    let hashing_keys = derive_hashing_keys(3);
    let key_index = WotsPlusCSealKeyIndex::new(0x0a_bc_de).unwrap();
    let path = SealKeyCommitmentProof::from(array::from_fn(|index| {
        [u8::try_from(index).unwrap(); WotsPlusCSealPublicKey::SIZE]
    }));
    let seal = BlockHeaderWotsPlusCSeal {
        key_index,
        path,
        signature: SECRET_SEED
            .sign(&hashing_keys.wots_public_seed, key_index, &PRE_SEAL_HASH)
            .unwrap(),
    };

    let public_key = SECRET_SEED.public_key(&hashing_keys.wots_public_seed, key_index);
    let seal_key_commitments_root = SealKeyCommitmentsMerkleTree::root_from_proof(
        &hashing_keys.seal_key_commitments_tree_key,
        &path,
        usize::from(key_index),
        *public_key.as_bytes(),
    )
    .unwrap();
    assert_eq!(
        seal.seal_key_commitments_root(&hashing_keys, &PRE_SEAL_HASH),
        Some(seal_key_commitments_root)
    );

    let mut other_path = path;
    other_path[19][0] ^= 1;
    let mut other_signature = *seal.signature.as_bytes();
    other_signature[WotsPlusCSealSignature::SIZE - 1] ^= 1;
    for (seal, hashing_keys, pre_seal_hash) in [
        (
            BlockHeaderWotsPlusCSeal {
                key_index: WotsPlusCSealKeyIndex::new(0x0a_bc_dd).unwrap(),
                ..seal
            },
            hashing_keys,
            PRE_SEAL_HASH,
        ),
        (
            BlockHeaderWotsPlusCSeal {
                path: other_path,
                ..seal
            },
            hashing_keys,
            PRE_SEAL_HASH,
        ),
        (
            BlockHeaderWotsPlusCSeal {
                signature: WotsPlusCSealSignature::new(other_signature),
                ..seal
            },
            hashing_keys,
            PRE_SEAL_HASH,
        ),
        (seal, hashing_keys, Blake3Hash::new([4; _])),
        (seal, derive_hashing_keys(5), PRE_SEAL_HASH),
    ] {
        assert_ne!(
            seal.seal_key_commitments_root(&hashing_keys, &pre_seal_hash),
            Some(seal_key_commitments_root)
        );
    }
}
