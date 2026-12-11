//! Known answer tests of WOTS+ with SHA2 against SLH-DSA test vectors of NIST ACVP
//! (https://github.com/usnistgov/ACVP-Server):
//! * key generation (`gen-val/json-files/SLH-DSA-keyGen-FIPS205/internalProjection.json`), whose
//!   public key root is the root of the top tree of WOTS+ public keys
//! * signature generation (`gen-val/json-files/SLH-DSA-sigGen-FIPS205/internalProjection.json`),
//!   whose last WOTS+ signature is signed by a key of the top tree, see
//!   [`check_signature_vector()`]

use ab_wots::fips205::KeyAddress;
use ab_wots::sha2::Sha2Hasher;
use ab_wots::wots_plus::{SIGNATURE_BYTES, WotsPlus, WotsPlusSignature};
use ab_wots::{HASH_BYTES, HashLen, Winternitz};
use sha2::{Digest, Sha256, Sha512};

/// Address type of tree nodes (`TREE`)
const TREE: u8 = 2;

/// `H` of FIPS 205 with SHA2 for a tree node at `height` and `index` in the tree `tree` of `layer`
fn hash_node<const N: HashLen>(
    public_seed: &[u8; HASH_BYTES::<N>],
    layer: u8,
    tree: u64,
    height: u32,
    index: u32,
    children: &[[u8; HASH_BYTES::<N>]; 2],
) -> [u8; HASH_BYTES::<N>] {
    let mut address = [0; 22];
    address[0] = layer;
    address[1..9].copy_from_slice(&tree.to_be_bytes());
    address[9] = TREE;
    address[14..18].copy_from_slice(&height.to_be_bytes());
    address[18..22].copy_from_slice(&index.to_be_bytes());

    let hash = if N == HashLen::N16 {
        Sha256::new()
            .chain_update(public_seed)
            .chain_update([0; 64 - 16])
            .chain_update(address)
            .chain_update(children.as_flattened())
            .finalize()
            .to_vec()
    } else {
        Sha512::new()
            .chain_update(public_seed)
            .chain_update(vec![0; 128 - HASH_BYTES::<N>])
            .chain_update(address)
            .chain_update(children.as_flattened())
            .finalize()
            .to_vec()
    };
    hash[..HASH_BYTES::<N>].try_into().unwrap()
}

/// Root of the tree `tree` of `layer` with `2^height` WOTS+ keys
fn tree_root<const N: HashLen>(
    secret_seed: &[u8; HASH_BYTES::<N>],
    public_seed: &[u8; HASH_BYTES::<N>],
    layer: u8,
    tree: u64,
    height: u32,
) -> [u8; HASH_BYTES::<N>] {
    let wots = WotsPlus::<N, { Winternitz::W16 }, _>::new(Sha2Hasher::<N>::new(public_seed));

    let mut nodes = (0..1 << height)
        .map(|key_pair| {
            wots.public_key(
                secret_seed,
                &KeyAddress {
                    layer,
                    tree,
                    key_pair,
                },
            )
        })
        .collect::<Vec<_>>();
    for height in 1..=height {
        nodes = (0..)
            .zip(nodes.as_chunks::<2>().0)
            .map(|(index, children)| {
                hash_node::<N>(public_seed, layer, tree, height, index, children)
            })
            .collect();
    }

    nodes[0]
}

fn decode<const LEN: usize>(hex: &str) -> [u8; LEN] {
    let mut bytes = [0; LEN];
    hex::decode_to_slice(hex, &mut bytes).unwrap();
    bytes
}

/// Checks that the root of the top tree (layer `d - 1`, height `h'`) matches the public key
fn check_vector<const N: HashLen>(
    secret_seed: &str,
    public_seed: &str,
    public_key_root: &str,
    layer: u8,
    height: u32,
) {
    assert_eq!(
        tree_root::<N>(&decode(secret_seed), &decode(public_seed), layer, 0, height),
        decode::<{ HASH_BYTES::<N> }>(public_key_root)
    );
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_sha2_128f() {
    // tcId 21
    check_vector::<{ HashLen::N16 }>(
        "E5A7E79DC46B94BDE6CBFFC93ECAD53C",
        "0FE9F62E3BFE273BA8E205BF8B4D8E24",
        "87BDF348EE063567C9E4F05FBD7BD7A6",
        21,
        3,
    );
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_sha2_192f() {
    // tcId 61
    check_vector::<{ HashLen::N24 }>(
        "B27AE7A63B7A295414C67ED07A71DE294CA8B787AB3E7296",
        "0DF84829BDDE95A709996F8C9A2A8CF7AF25B8380426CF4A",
        "292B3C5F632B9AF915571CBB3C53CC0CE904336242234715",
        21,
        3,
    );
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_sha2_256f() {
    // tcId 101
    check_vector::<{ HashLen::N32 }>(
        "C4711BDE138615EA3FB84B813EEF63B512F375956FAC116688F9533128232564",
        "B3D367C8B4DF405782060F5B302FE1074A715540A5A44EE0AF79A71CE176E7A0",
        "768D3AE1DA73026E447A987DE208FF5561EB27100F23D72C9826D1BC8F33E971",
        16,
        4,
    );
}

/// Checks the last WOTS+ signature of signature generation vector `name` (the first test of each
/// deterministic group of "f" parameter sets with the internal interface), which is stored as the
/// secret seed, the public seed, the public key root and the last `(len + h') * n` bytes of the
/// SLH-DSA signature: the WOTS+ signature followed by the authentication path in the top tree.
///
/// The key at index `i` of the top tree signs the root of the tree `i` of the layer below, the
/// index is a part of the message digest that is not stored, so all of them are tried.
fn check_signature_vector<const N: HashLen>(name: &str, layer: u8, height: u32) {
    let vector = include_str!("../vectors/fips205-sig-gen.txt")
        .lines()
        .find(|line| line.split(' ').next() == Some(name))
        .unwrap();
    let [
        _name,
        _tc_id,
        secret_seed,
        public_seed,
        public_key_root,
        top_layer_hex,
    ] = vector.split(' ').collect::<Vec<_>>().try_into().unwrap();
    let secret_seed = decode::<{ HASH_BYTES::<N> }>(secret_seed);
    let public_seed = decode::<{ HASH_BYTES::<N> }>(public_seed);
    let public_key_root = decode::<{ HASH_BYTES::<N> }>(public_key_root);
    let mut top_layer = vec![0; top_layer_hex.len() / 2];
    hex::decode_to_slice(top_layer_hex, &mut top_layer).unwrap();
    let (signature, authentication_path) =
        top_layer.split_at(SIGNATURE_BYTES::<N, { Winternitz::W16 }>);
    let signature =
        *WotsPlusSignature::<N, { Winternitz::W16 }>::from_bytes(signature.try_into().unwrap());

    let wots = WotsPlus::<N, { Winternitz::W16 }, _>::new(Sha2Hasher::<N>::new(&public_seed));
    let mut matches = 0;
    for key_pair in 0..1 << height {
        let message = tree_root::<N>(
            &secret_seed,
            &public_seed,
            layer - 1,
            u64::from(key_pair),
            height,
        );
        let key = KeyAddress {
            layer,
            tree: 0,
            key_pair,
        };

        let mut node = wots.public_key_from_signature(&key, &message, &signature);
        let mut index = key_pair;
        for (height, sibling) in (1..).zip(authentication_path.as_chunks::<{ HASH_BYTES::<N> }>().0)
        {
            let children = if index % 2 == 0 {
                [node, *sibling]
            } else {
                [*sibling, node]
            };
            index /= 2;
            node = hash_node::<N>(&public_seed, layer, 0, height, index, &children);
        }

        if node == public_key_root {
            matches += 1;
            assert_eq!(
                wots.sign(&secret_seed, &key, &message),
                signature,
                "Vector: {name}"
            );
        }
    }
    assert_eq!(matches, 1, "Vector: {name}");
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_sha2_128f_signature() {
    check_signature_vector::<{ HashLen::N16 }>("SLH-DSA-SHA2-128f", 21, 3);
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_sha2_192f_signature() {
    check_signature_vector::<{ HashLen::N24 }>("SLH-DSA-SHA2-192f", 21, 3);
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_sha2_256f_signature() {
    check_signature_vector::<{ HashLen::N32 }>("SLH-DSA-SHA2-256f", 16, 4);
}

/// Signing and verification with the real hasher, with small `w` to be fast enough for Miri
#[test]
fn sign_and_verify() {
    let wots = WotsPlus::<{ HashLen::N16 }, { Winternitz::W4 }, _>::new(Sha2Hasher::new(&[1; 16]));
    let secret_seed = [2; 16];
    let key = KeyAddress {
        layer: 3,
        tree: 4,
        key_pair: 5,
    };
    let message = [6; 16];

    let public_key = wots.public_key(&secret_seed, &key);
    let signature = wots.sign(&secret_seed, &key, &message);
    assert!(wots.verify(&public_key, &key, &message, &signature));
    assert!(!wots.verify(&public_key, &key, &[7; 16], &signature));
}
