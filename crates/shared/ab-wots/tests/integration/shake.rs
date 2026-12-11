use ab_wots::fips205::KeyAddress;
use ab_wots::shake::{
    SPHINCS_C_128F, SPHINCS_C_128S, SPHINCS_C_192F, SPHINCS_C_192S, SPHINCS_C_256F, SPHINCS_C_256S,
    ShakeHasher,
};
use ab_wots::wots_plus::{WotsPlus, WotsPlusSignature};
use ab_wots::wots_plus_c::{
    HASH_LEN, SIGNATURE_BYTES, WotsCHasher, WotsPlusC, WotsPlusCParams, WotsPlusCSignature,
};
use ab_wots::{HASH_BYTES, HashLen, Winternitz, wots_plus};
use shake::{ExtendableOutput, Shake256, Update};

/// Address type of tree nodes (`TREE`)
const TREE: u8 = 2;

fn decode<const LEN: usize>(hex: &str) -> [u8; LEN] {
    let mut bytes = [0; LEN];
    hex::decode_to_slice(hex, &mut bytes).unwrap();
    bytes
}

/// `H` of FIPS 205 with SHAKE for a tree node at `height` and `index` in the tree `tree` of `layer`
fn hash_node<const N: HashLen>(
    public_seed: &[u8; HASH_BYTES::<N>],
    layer: u8,
    tree: u64,
    height: u32,
    index: u32,
    children: &[[u8; HASH_BYTES::<N>]; 2],
) -> [u8; HASH_BYTES::<N>] {
    let mut address = [0; 32];
    address[3] = layer;
    address[8..16].copy_from_slice(&tree.to_be_bytes());
    address[19] = TREE;
    address[24..28].copy_from_slice(&height.to_be_bytes());
    address[28..32].copy_from_slice(&index.to_be_bytes());

    let mut shake = Shake256::default();
    shake.update(public_seed);
    shake.update(&address);
    shake.update(children.as_flattened());
    let mut node = [0; HASH_BYTES::<N>];
    shake.finalize_xof_into(&mut node);
    node
}

/// Root of the tree `tree` of `layer` with `2^height` WOTS+ keys
fn tree_root<const N: HashLen>(
    secret_seed: &[u8; HASH_BYTES::<N>],
    public_seed: &[u8; HASH_BYTES::<N>],
    layer: u8,
    tree: u64,
    height: u32,
) -> [u8; HASH_BYTES::<N>] {
    let wots = WotsPlus::<N, { Winternitz::W16 }, _>::new(ShakeHasher::<N>::new(public_seed));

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

/// Checks that the root of the top tree (layer `d - 1`, height `h'`) of WOTS+ public keys matches
/// the public key root of SLH-DSA key generation vectors of NIST ACVP
/// (`gen-val/json-files/SLH-DSA-keyGen-FIPS205/internalProjection.json` in
/// https://github.com/usnistgov/ACVP-Server)
fn check_fips_205_vector<const N: HashLen>(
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
fn slh_dsa_shake_128f() {
    // tcId 31
    check_fips_205_vector::<{ HashLen::N16 }>(
        "F90D489F34B126B49FA16C118464C33A",
        "4DA13165D75C1AB54DE5EF827CD52E57",
        "E638B304AFE165140D9FD0934B110563",
        21,
        3,
    );
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_shake_192f() {
    // tcId 71
    check_fips_205_vector::<{ HashLen::N24 }>(
        "34CE82763FACA5C55561F7C757403F752965B3DE6A244299",
        "4BBA54E1D3EF9F8725F5147641F6EF7417B8969C3A42E82F",
        "8493848F37617A2E4C955B928F7C9475A69A4E429C412F9A",
        21,
        3,
    );
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_shake_256f() {
    // tcId 111
    check_fips_205_vector::<{ HashLen::N32 }>(
        "8D2961B709D8E78FC87292D681889C88B3A641FF2B8B7D478FD80C09560A838B",
        "D435BD344B6C021BCB24DE12B5B59857C26132FD17DD1FBC8B252A453AF3FD53",
        "D5996ACC6A94AA14E576382ECDE5A5F7D712BF94900DB608721FA450D30348F0",
        16,
        4,
    );
}

/// Checks the last WOTS+ signature of SLH-DSA signature generation vector `name` of NIST ACVP
/// (`gen-val/json-files/SLH-DSA-sigGen-FIPS205/internalProjection.json`, the first test of each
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
        top_layer.split_at(wots_plus::SIGNATURE_BYTES::<N, { Winternitz::W16 }>);
    let signature =
        *WotsPlusSignature::<N, { Winternitz::W16 }>::from_bytes(signature.try_into().unwrap());

    let wots = WotsPlus::<N, { Winternitz::W16 }, _>::new(ShakeHasher::<N>::new(&public_seed));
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
fn slh_dsa_shake_128f_signature() {
    check_signature_vector::<{ HashLen::N16 }>("SLH-DSA-SHAKE-128f", 21, 3);
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_shake_192f_signature() {
    check_signature_vector::<{ HashLen::N24 }>("SLH-DSA-SHAKE-192f", 21, 3);
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn slh_dsa_shake_256f_signature() {
    check_signature_vector::<{ HashLen::N32 }>("SLH-DSA-SHAKE-256f", 16, 4);
}

/// Checks WOTS+C against vectors of the SPHINCS+C reference implementation with parameter set
/// `name`, see `sphincsplusc-vectors/generate.sh`
fn check_sphincs_c_vectors<const PARAMS: WotsPlusCParams>(name: &str) {
    let vectors = include_str!("../vectors/sphincsplusc.txt")
        .lines()
        .filter(|line| line.split(' ').next() == Some(name))
        .collect::<Vec<_>>();
    assert_eq!(vectors.len(), 2);

    for vector in vectors {
        let [
            _name,
            layer,
            tree,
            key_pair,
            public_seed,
            secret_seed,
            message,
            counter,
            signature,
            public_key,
        ] = vector.split(' ').collect::<Vec<_>>().try_into().unwrap();
        let key = KeyAddress {
            layer: layer.parse().unwrap(),
            tree: tree.parse().unwrap(),
            key_pair: key_pair.parse().unwrap(),
        };
        let public_seed = decode::<{ HASH_BYTES::<{ HASH_LEN::<PARAMS> }> }>(public_seed);
        let secret_seed = decode::<{ HASH_BYTES::<{ HASH_LEN::<PARAMS> }> }>(secret_seed);
        let message = decode::<{ HASH_BYTES::<{ HASH_LEN::<PARAMS> }> }>(message);
        let signature =
            *WotsPlusCSignature::<PARAMS, 4>::from_bytes(
                &decode::<{ SIGNATURE_BYTES::<PARAMS, 4> }>(&format!("{counter}{signature}")),
            );
        let public_key = decode::<{ HASH_BYTES::<{ HASH_LEN::<PARAMS> }> }>(public_key);

        let wots = WotsPlusC::<PARAMS, _>::new(ShakeHasher::new(&public_seed));
        assert_eq!(
            wots.public_key(&secret_seed, &key),
            public_key,
            "Vector: {vector}"
        );
        assert_eq!(
            wots.sign(&secret_seed, &key, &message, u32::MAX),
            Some(signature),
            "Vector: {vector}"
        );
        assert!(
            wots.verify(&public_key, &key, &message, &signature),
            "Vector: {vector}"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sphincs_c_128s() {
    check_sphincs_c_vectors::<SPHINCS_C_128S>("128s");
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sphincs_c_128f() {
    check_sphincs_c_vectors::<SPHINCS_C_128F>("128f");
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sphincs_c_192s() {
    check_sphincs_c_vectors::<SPHINCS_C_192S>("192s");
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sphincs_c_192f() {
    check_sphincs_c_vectors::<SPHINCS_C_192F>("192f");
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sphincs_c_256s() {
    check_sphincs_c_vectors::<SPHINCS_C_256S>("256s");
}

#[test]
#[cfg_attr(miri, ignore = "Too slow under Miri")]
fn sphincs_c_256f() {
    check_sphincs_c_vectors::<SPHINCS_C_256F>("256f");
}

/// Counter 0 is rejected like in SPHINCS+C, it is never used for signing since attempt `u32::MAX`
/// that would wrap around to it is rejected too
#[test]
fn sphincs_c_counter_zero() {
    let hasher = ShakeHasher::<{ HashLen::N16 }>::new(&[1; 16]);
    let key = KeyAddress {
        layer: 1,
        tree: 2,
        key_pair: 3,
    };
    let message = [4; 16];

    assert_eq!(hasher.randomizer(&[5; 16], &key, &message, 0), [0, 0, 0, 1]);
    assert_eq!(
        hasher.randomizer(&[5; 16], &key, &message, u32::MAX),
        [0; 4]
    );
    assert!(hasher.message_digest(&key, &[0; 4], &message).is_none());
    assert!(
        hasher
            .message_digest(&key, &[0, 0, 0, 1], &message)
            .is_some()
    );
}
