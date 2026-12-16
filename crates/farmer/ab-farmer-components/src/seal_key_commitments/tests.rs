use crate::seal_key_commitments::{
    SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES, SEAL_KEY_COMMITMENTS_TOP_LEAVES, SealKeyCommitments,
    SealKeyCommitmentsError, SealKeyCommitmentsFileError, SealKeyCommitmentsSubtreeMerkleTree,
    SealKeyCommitmentsTopMerkleTree,
};
use ab_core_primitives::farm_commitments::FarmCommitmentsHashingKeys;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::trees::SealKeyCommitmentsMerkleTree;
use ab_core_primitives::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSecretSeed,
};
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use std::{array, fs, thread};

const IDENTITY_HASH: Blake3Hash = Blake3Hash::new([2; _]);
const SECRET_SEED: WotsPlusCSealSecretSeed = WotsPlusCSealSecretSeed::new([3; _]);
const LAST_SUBTREE_INDEX: usize = SEAL_KEY_COMMITMENTS_TOP_LEAVES - 1;
const NUM_KEYS: usize = SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES * SEAL_KEY_COMMITMENTS_TOP_LEAVES;

/// Roots of subtrees that are not roots of public keys of any seal keys
fn arbitrary_subtree_roots()
-> Box<[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES]> {
    Box::new(array::from_fn(|subtree_index| {
        [u8::try_from(subtree_index % 256).unwrap(); WotsPlusCSealPublicKey::SIZE]
    }))
}

/// Root of the subtree `subtree_index` computed from public keys of its seal keys
fn subtree_root(
    hashing_keys: &FarmCommitmentsHashingKeys,
    subtree_index: usize,
) -> [u8; WotsPlusCSealPublicKey::SIZE] {
    let public_keys = array::from_fn::<_, SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES, _>(|index| {
        let key_index = subtree_index * SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES + index;
        let key_index = WotsPlusCSealKeyIndex::new(u32::try_from(key_index).unwrap()).unwrap();
        *SECRET_SEED
            .public_key(&hashing_keys.wots_public_seed, key_index)
            .as_bytes()
    });
    SealKeyCommitmentsSubtreeMerkleTree::compute_root_only(
        &hashing_keys.seal_key_commitments_tree_key,
        &public_keys,
    )
}

/// The seal key commitments tree is the same as its top levels over the roots of its subtrees, so a
/// path in it is a path in a subtree followed by the path of the subtree root in the top levels
#[test]
#[cfg_attr(
    miri,
    ignore = "Hashes thousands of tree nodes, which takes minutes under Miri"
)]
fn seal_key_commitments_tree_of_subtrees() {
    let key = [5; _];
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut subtree_leaves =
        [[0; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES];
    let mut top_leaves = [[0; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES];
    for leaf in subtree_leaves.iter_mut().chain(top_leaves.iter_mut()) {
        rng.fill_bytes(leaf);
    }
    let subtree_index = 3;
    let leaf_index_in_subtree = 5;

    let subtree = SealKeyCommitmentsSubtreeMerkleTree::new(&key, &subtree_leaves);
    top_leaves[subtree_index] = subtree.root();
    let top = SealKeyCommitmentsTopMerkleTree::new_boxed(&key, &top_leaves);

    let mut proof = [[0; WotsPlusCSealPublicKey::SIZE]; 20];
    let (subtree_proof, top_proof) = proof.split_at_mut(8);
    subtree_proof.copy_from_slice(&subtree.all_proofs().nth(leaf_index_in_subtree).unwrap());
    top_proof.copy_from_slice(&top.all_proofs().nth(subtree_index).unwrap());

    let leaf_index = subtree_index * SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES + leaf_index_in_subtree;
    let leaf = subtree_leaves[leaf_index_in_subtree];
    assert_eq!(
        SealKeyCommitmentsMerkleTree::root_from_proof(&key, &proof, leaf_index, leaf),
        Some(top.root())
    );
    assert_ne!(
        SealKeyCommitmentsMerkleTree::root_from_proof(&key, &proof, leaf_index + 1, leaf),
        Some(top.root())
    );
}

/// The root computed from the roots of subtrees is the root of the whole seal key commitments
/// tree
#[test]
#[cfg_attr(
    miri,
    ignore = "Hashes the whole tree, which takes too long under Miri"
)]
fn seal_key_commitments_root_from_subtree_roots() {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH);
    let key = &hashing_keys.seal_key_commitments_tree_key;
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut leaves = vec![[0; WotsPlusCSealPublicKey::SIZE]; NUM_KEYS];
    for leaf in &mut leaves {
        rng.fill_bytes(leaf);
    }

    let mut subtree_roots = Box::new([[0; WotsPlusCSealPublicKey::SIZE]; _]);
    for (subtree_root, subtree_leaves) in subtree_roots
        .iter_mut()
        .zip(leaves.as_chunks::<SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES>().0)
    {
        *subtree_root = SealKeyCommitmentsSubtreeMerkleTree::compute_root_only(key, subtree_leaves);
    }

    let leaves = <Box<[_; NUM_KEYS]>>::try_from(leaves.into_boxed_slice()).unwrap();
    let seal_key_commitments_root =
        SealKeyCommitments::from_subtree_roots(&SECRET_SEED, &IDENTITY_HASH, subtree_roots)
            .seal_key_commitments_root();
    // Without optimizations, hashing the whole tree reserves stack space for a copy of all leaves,
    // which needs a larger stack than test threads have
    let expected_seal_key_commitments_root = thread::scope(|scope| {
        thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn_scoped(scope, || {
                SealKeyCommitmentsMerkleTree::compute_root_only(key, &leaves)
            })
            .unwrap()
            .join()
            .unwrap()
    });
    assert_eq!(
        seal_key_commitments_root,
        expected_seal_key_commitments_root
    );
}

/// Seals produced by the farmer recover the seal key commitments root, without generating all seal
/// keys: only the first and the last subtrees have real public keys, roots of other subtrees are
/// arbitrary
#[test]
#[cfg_attr(
    miri,
    ignore = "Generates and signs with seal keys, which takes too long under Miri"
)]
fn farmer_and_verifier_compute_the_same_seal_key_commitments_root() {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH);

    let mut subtree_roots = arbitrary_subtree_roots();
    subtree_roots[0] = subtree_root(&hashing_keys, 0);
    subtree_roots[LAST_SUBTREE_INDEX] = subtree_root(&hashing_keys, LAST_SUBTREE_INDEX);
    let expected_seal_key_commitments_root = SealKeyCommitmentsTopMerkleTree::compute_root_only(
        &hashing_keys.seal_key_commitments_tree_key,
        &subtree_roots,
    );

    let seal_key_commitments =
        SealKeyCommitments::from_subtree_roots(&SECRET_SEED, &IDENTITY_HASH, subtree_roots);
    assert_eq!(
        seal_key_commitments.seal_key_commitments_root(),
        expected_seal_key_commitments_root
    );

    let first_subtree = seal_key_commitments
        .prepare_subtree(WotsPlusCSealKeyIndex::new(7).unwrap())
        .unwrap();
    let last_subtree = seal_key_commitments
        .prepare_subtree(WotsPlusCSealKeyIndex::new(WotsPlusCSealKeyIndex::NUM_KEYS - 1).unwrap())
        .unwrap();

    let last_subtree_first_key_index =
        u32::try_from(LAST_SUBTREE_INDEX * SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES).unwrap();
    // Seal keys of another subtree can't be prepared with a subtree
    assert!(
        first_subtree
            .prepare(WotsPlusCSealKeyIndex::new(last_subtree_first_key_index).unwrap())
            .is_none()
    );
    assert!(
        last_subtree
            .prepare(WotsPlusCSealKeyIndex::new(255).unwrap())
            .is_none()
    );

    let pre_seal_hash = Blake3Hash::new([4; _]);
    for (prepared_subtree, key_index) in [
        (&first_subtree, 0),
        (&first_subtree, 255),
        (&last_subtree, last_subtree_first_key_index),
        (&last_subtree, WotsPlusCSealKeyIndex::NUM_KEYS - 1),
    ] {
        let key_index = WotsPlusCSealKeyIndex::new(key_index).unwrap();
        let prepared_seal_key = prepared_subtree.prepare(key_index).unwrap();
        assert_eq!(prepared_seal_key.key_index(), key_index);

        let seal = seal_key_commitments
            .seal(prepared_seal_key, &pre_seal_hash)
            .unwrap();
        assert_eq!(seal.key_index, key_index);

        // Verifier side
        assert_eq!(
            seal.seal_key_commitments_root(&hashing_keys, &pre_seal_hash),
            Some(expected_seal_key_commitments_root)
        );
    }

    // A seal key prepared for another farm is not used to seal
    let other_seal_key_commitments = SealKeyCommitments::from_subtree_roots(
        &SECRET_SEED,
        &Blake3Hash::new([5; _]),
        arbitrary_subtree_roots(),
    );
    let key_index = WotsPlusCSealKeyIndex::new(1).unwrap();
    assert!(matches!(
        other_seal_key_commitments.seal(first_subtree.prepare(key_index).unwrap(), &pre_seal_hash),
        Err(SealKeyCommitmentsError::PreparedForOtherSealKeyCommitments {
            key_index: error_key_index
        }) if error_key_index == key_index
    ));
}

/// A stored root of a subtree that doesn't match the public keys of its seal keys is detected
/// before the subtree is used for sealing
#[test]
#[cfg_attr(miri, ignore = "Generates seal keys, which takes too long under Miri")]
fn wrong_subtree_root_is_detected() {
    let seal_key_commitments = SealKeyCommitments::from_subtree_roots(
        &SECRET_SEED,
        &IDENTITY_HASH,
        arbitrary_subtree_roots(),
    );

    let result = seal_key_commitments.prepare_subtree(WotsPlusCSealKeyIndex::new(256).unwrap());
    assert!(matches!(
        result,
        Err(SealKeyCommitmentsError::SubtreeRootMismatch { subtree_index: 1 })
    ));
}

/// Seal key commitments are read back as written, and missing, partially written, corrupted files
/// and files of another identity are detected
#[test]
#[cfg_attr(
    miri,
    ignore = "Hashes thousands of tree nodes, which takes minutes under Miri"
)]
fn seal_key_commitments_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = &directory.path().join(SealKeyCommitments::FILE_NAME);

    assert!(
        SealKeyCommitments::read_from(path, &SECRET_SEED, &IDENTITY_HASH)
            .unwrap()
            .is_none()
    );

    let seal_key_commitments = SealKeyCommitments::from_subtree_roots(
        &SECRET_SEED,
        &IDENTITY_HASH,
        arbitrary_subtree_roots(),
    );
    seal_key_commitments.write_to(path).unwrap();
    assert_eq!(
        fs::metadata(path).unwrap().len(),
        u64::try_from(SealKeyCommitments::FILE_SIZE).unwrap()
    );

    let read_seal_key_commitments =
        SealKeyCommitments::read_from(path, &SECRET_SEED, &IDENTITY_HASH)
            .unwrap()
            .unwrap();
    assert_eq!(
        read_seal_key_commitments.subtree_roots,
        seal_key_commitments.subtree_roots
    );
    assert_eq!(
        read_seal_key_commitments.seal_key_commitments_root(),
        seal_key_commitments.seal_key_commitments_root()
    );

    // The file of another identity, whose seal key commitments tree is keyed differently
    assert!(matches!(
        SealKeyCommitments::read_from(path, &SECRET_SEED, &Blake3Hash::new([5; _])),
        Err(SealKeyCommitmentsFileError::RootMismatch)
    ));

    let bytes = fs::read(path).unwrap();

    // Partially written file
    fs::write(path, &bytes[..bytes.len() / 2]).unwrap();
    assert!(matches!(
        SealKeyCommitments::read_from(path, &SECRET_SEED, &IDENTITY_HASH),
        Err(SealKeyCommitmentsFileError::WrongSize { size, expected })
            if size == SealKeyCommitments::FILE_SIZE / 2 && expected == SealKeyCommitments::FILE_SIZE
    ));

    // Corrupted root of a subtree, the root of the seal key commitments tree and the checksum
    for byte_index in [
        100,
        SealKeyCommitments::FILE_SIZE - Blake3Hash::SIZE - 1,
        SealKeyCommitments::FILE_SIZE - 1,
    ] {
        let mut bytes = bytes.clone();
        bytes[byte_index] ^= 1;
        fs::write(path, &bytes).unwrap();
        assert!(matches!(
            SealKeyCommitments::read_from(path, &SECRET_SEED, &IDENTITY_HASH),
            Err(SealKeyCommitmentsFileError::ChecksumMismatch)
        ));
    }
}
