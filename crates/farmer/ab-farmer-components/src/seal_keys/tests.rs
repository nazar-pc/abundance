use crate::seal_keys::{
    COMMITMENTS_OFFSET, COUNTER_COPY_SIZE, MemorySealKeysStorage, RESERVED_KEYS,
    RealSealKeySubtrees, SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES, SEAL_KEY_COMMITMENTS_TOP_LEAVES,
    SealKeyCommitmentsSubtreeMerkleTree, SealKeyCommitmentsTopMerkleTree, SealKeyCounter, SealKeys,
    SealKeysError, SealKeysStorage, SealKeysWorker, read_seal_key_commitments, subtree_public_keys,
    write_seal_key_commitments,
};
use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::block::header::BlockHeaderWotsPlusCSeal;
use ab_core_primitives::farm_commitments::FarmCommitmentsHashingKeys;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::trees::SealKeyCommitmentsMerkleTree;
use ab_core_primitives::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSecretSeed,
};
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use futures::executor::block_on;
use futures::join;
use std::{array, io, thread};

const IDENTITY_HASH: Blake3Hash = Blake3Hash::new([2; _]);
const GENESIS_ROOT: BlockRoot = BlockRoot::new(Blake3Hash::new([6; _]));
const SECRET_SEED: WotsPlusCSealSecretSeed = WotsPlusCSealSecretSeed::new([3; _]);
const PRE_SEAL_HASH: Blake3Hash = Blake3Hash::new([4; _]);
const LAST_SUBTREE_INDEX: usize = SEAL_KEY_COMMITMENTS_TOP_LEAVES - 1;
const NUM_KEYS: usize = SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES * SEAL_KEY_COMMITMENTS_TOP_LEAVES;

/// Storage whose writes always fail
#[derive(Debug)]
struct ReadOnlyStorage {
    storage: MemorySealKeysStorage,
}

impl SealKeysStorage for ReadOnlyStorage {
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()> {
        self.storage.read_exact_at(buffer, offset)
    }

    fn write_all_at(&self, _bytes: &[u8], _offset: u64) -> io::Result<()> {
        Err(io::Error::other("Read-only storage"))
    }

    fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }
}

fn latest_counter(storage: &MemorySealKeysStorage) -> Option<SealKeyCounter> {
    SealKeyCounter::read_latest(storage).unwrap()
}

fn write_counter(storage: &MemorySealKeysStorage, sequence_number: u64, next_seal_key_index: u32) {
    SealKeyCounter {
        sequence_number,
        next_seal_key_index,
    }
    .write(storage)
    .unwrap();
}

/// Flip a bit of the byte at `offset`
fn corrupt(storage: &MemorySealKeysStorage, offset: u64) {
    storage.bytes.lock()[usize::try_from(offset).unwrap()] ^= 1;
}

/// Roots of subtrees that are not roots of public keys of any seal keys, and not placeholders
fn arbitrary_subtree_roots()
-> Box<[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES]> {
    Box::new(array::from_fn(|subtree_index| {
        [u8::try_from(subtree_index % 255 + 1).unwrap(); WotsPlusCSealPublicKey::SIZE]
    }))
}

/// Store seal key commitments with `subtree_roots`, returns their root
fn store_seal_key_commitments(
    storage: &MemorySealKeysStorage,
    subtree_roots: &[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES],
) -> [u8; WotsPlusCSealPublicKey::SIZE] {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH, &GENESIS_ROOT);
    let seal_key_commitments_root = SealKeyCommitmentsTopMerkleTree::compute_root_only(
        &hashing_keys.seal_key_commitments_tree_key,
        subtree_roots,
    );
    write_seal_key_commitments(storage, subtree_roots, &seal_key_commitments_root).unwrap();
    seal_key_commitments_root
}

fn new_seal_keys<Storage>(
    storage: Storage,
    num_real_subtrees: usize,
) -> (SealKeys, SealKeysWorker<Storage>)
where
    Storage: SealKeysStorage,
{
    SealKeys::new(
        storage,
        &SECRET_SEED,
        &IDENTITY_HASH,
        &GENESIS_ROOT,
        RealSealKeySubtrees::new(num_real_subtrees).unwrap(),
    )
    .unwrap()
}

/// Seal `num_seals` times while the worker runs, then drop seal keys, returns the results of
/// sealing and of the worker
fn seal<Storage>(
    mut seal_keys: SealKeys,
    seal_keys_worker: SealKeysWorker<Storage>,
    num_seals: usize,
) -> (
    Vec<Result<BlockHeaderWotsPlusCSeal, SealKeysError>>,
    Result<(), SealKeysError>,
)
where
    Storage: SealKeysStorage,
{
    let seals_fut = async move {
        let mut seals = Vec::new();
        for _ in 0..num_seals {
            seals.push(seal_keys.seal(&PRE_SEAL_HASH).await);
        }
        seals
    };

    block_on(async { join!(seals_fut, seal_keys_worker.run()) })
}

/// Check that seals use consecutive seal keys starting at `first_key_index` and recover
/// `seal_key_commitments_root`
fn check_seals(
    seals: &[Result<BlockHeaderWotsPlusCSeal, SealKeysError>],
    first_key_index: u32,
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
) {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH, &GENESIS_ROOT);
    for (key_index, seal) in (first_key_index..).zip(seals) {
        let seal = seal.as_ref().unwrap();
        assert_eq!(u32::from(seal.key_index), key_index);
        assert_eq!(
            seal.seal_key_commitments_root(&hashing_keys, &PRE_SEAL_HASH),
            Some(seal_key_commitments_root)
        );
    }
}

#[test]
fn create_counter() {
    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();
    assert_eq!(latest_counter(&storage), Some(SealKeyCounter::default()));

    // An existing counter is kept, since seal keys handed out with it may have been used
    write_counter(&storage, 1, 10);
    SealKeys::create(&storage).unwrap();
    assert_eq!(
        latest_counter(&storage),
        Some(SealKeyCounter {
            sequence_number: 1,
            next_seal_key_index: 10,
        })
    );
}

#[test]
fn create_counter_without_valid_copies() {
    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();

    // Interrupted creation, the second copy was never written
    corrupt(&storage, 0);
    assert_eq!(latest_counter(&storage), None);
    SealKeys::create(&storage).unwrap();
    assert_eq!(latest_counter(&storage), Some(SealKeyCounter::default()));

    // Seal keys may have been handed out once the second copy was written
    write_counter(&storage, 1, 5);
    corrupt(&storage, 0);
    corrupt(&storage, SealKeyCounter::offset(1));
    assert!(matches!(
        SealKeys::create(&storage),
        Err(SealKeysError::InvalidCounter)
    ));
}

#[test]
fn counter_copies() {
    let storage = MemorySealKeysStorage::default();
    write_counter(&storage, 1, 5);
    write_counter(&storage, 2, 6);
    assert_eq!(
        SealKeyCounter::offset(1),
        u64::try_from(COUNTER_COPY_SIZE).unwrap()
    );
    assert_eq!(SealKeyCounter::offset(2), 0);
    assert_eq!(
        latest_counter(&storage),
        Some(SealKeyCounter {
            sequence_number: 2,
            next_seal_key_index: 6,
        })
    );

    // A corrupted latest copy falls back to the previous one
    corrupt(&storage, SealKeyCounter::offset(2));
    assert_eq!(
        latest_counter(&storage),
        Some(SealKeyCounter {
            sequence_number: 1,
            next_seal_key_index: 5,
        })
    );

    corrupt(&storage, SealKeyCounter::offset(1));
    assert_eq!(latest_counter(&storage), None);
    assert!(matches!(
        SealKeys::new(
            storage,
            &SECRET_SEED,
            &IDENTITY_HASH,
            &GENESIS_ROOT,
            RealSealKeySubtrees::ALL
        ),
        Err(SealKeysError::InvalidCounter)
    ));

    // A copy with an index above the number of seal keys is not valid
    let storage = MemorySealKeysStorage::default();
    write_counter(&storage, 0, WotsPlusCSealKeyIndex::NUM_KEYS);
    write_counter(&storage, 1, WotsPlusCSealKeyIndex::NUM_KEYS + 1);
    assert_eq!(
        latest_counter(&storage),
        Some(SealKeyCounter {
            sequence_number: 0,
            next_seal_key_index: WotsPlusCSealKeyIndex::NUM_KEYS,
        })
    );
}

#[test]
fn real_seal_key_subtrees() {
    assert_eq!(RealSealKeySubtrees::new(0), None);
    assert_eq!(RealSealKeySubtrees::new(1).unwrap().num_keys(), 256);
    assert_eq!(
        RealSealKeySubtrees::new(SEAL_KEY_COMMITMENTS_TOP_LEAVES),
        Some(RealSealKeySubtrees::ALL)
    );
    assert_eq!(
        RealSealKeySubtrees::ALL.num_keys(),
        WotsPlusCSealKeyIndex::NUM_KEYS
    );
    assert_eq!(
        RealSealKeySubtrees::new(SEAL_KEY_COMMITMENTS_TOP_LEAVES + 1),
        None
    );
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
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH, &GENESIS_ROOT);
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
        SealKeyCommitmentsTopMerkleTree::compute_root_only(key, &subtree_roots),
        expected_seal_key_commitments_root
    );
}

/// Seal key commitments are read back as written, and are not valid when corrupted, for another
/// identity or for another number of real subtrees
#[test]
#[cfg_attr(
    miri,
    ignore = "Hashes thousands of tree nodes, which takes minutes under Miri"
)]
fn seal_key_commitments_storage() {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH, &GENESIS_ROOT);
    let storage = MemorySealKeysStorage::default();
    // Not stored yet
    assert!(
        read_seal_key_commitments(&storage, &hashing_keys, RealSealKeySubtrees::ALL)
            .unwrap()
            .is_none()
    );

    let subtree_roots = arbitrary_subtree_roots();
    let seal_key_commitments_root = store_seal_key_commitments(&storage, &subtree_roots);
    let (read_subtree_roots, read_seal_key_commitments_root) =
        read_seal_key_commitments(&storage, &hashing_keys, RealSealKeySubtrees::ALL)
            .unwrap()
            .unwrap();
    assert_eq!(read_subtree_roots, subtree_roots);
    assert_eq!(read_seal_key_commitments_root, seal_key_commitments_root);

    // Another identity or another chain, whose seal key commitments tree is keyed differently
    assert!(
        read_seal_key_commitments(
            &storage,
            &FarmCommitmentsHashingKeys::derive(&Blake3Hash::new([5; _]), &GENESIS_ROOT),
            RealSealKeySubtrees::ALL
        )
        .unwrap()
        .is_none()
    );
    assert!(
        read_seal_key_commitments(
            &storage,
            &FarmCommitmentsHashingKeys::derive(
                &IDENTITY_HASH,
                &BlockRoot::new(Blake3Hash::new([7; _]))
            ),
            RealSealKeySubtrees::ALL
        )
        .unwrap()
        .is_none()
    );
    // Subtrees with real seal keys don't have placeholder roots and the other subtrees do
    assert!(
        read_seal_key_commitments(
            &storage,
            &hashing_keys,
            RealSealKeySubtrees::new(1).unwrap()
        )
        .unwrap()
        .is_none()
    );

    // Corrupted root of a subtree, the root and the checksum
    let storage_size = u64::try_from(SealKeys::STORAGE_SIZE).unwrap();
    let checksum_size = u64::try_from(Blake3Hash::SIZE).unwrap();
    for offset in [
        COMMITMENTS_OFFSET + 100,
        storage_size - checksum_size - 1,
        storage_size - 1,
    ] {
        store_seal_key_commitments(&storage, &subtree_roots);
        corrupt(&storage, offset);
        assert!(
            read_seal_key_commitments(&storage, &hashing_keys, RealSealKeySubtrees::ALL)
                .unwrap()
                .is_none()
        );
    }
}

/// Seals recover the root of seal key commitments, seal keys are used in order and a restart skips
/// at most the seal keys that were handed out but not used, stored seal key commitments are reused
/// and generated again with the same root when corrupted
#[test]
#[cfg_attr(miri, ignore = "Generates seal keys, which takes too long under Miri")]
fn seal_and_restart() {
    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();

    let (seal_keys, seal_keys_worker) = new_seal_keys(storage.clone(), 1);
    let seal_key_commitments_root = seal_keys.seal_key_commitments_root();
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 1);
    worker_result.unwrap();
    check_seals(&seals, 0, seal_key_commitments_root);

    // The restart below continues with the stored index, skipping seal keys that were handed out
    // but not used
    let next_seal_key_index = latest_counter(&storage).unwrap().next_seal_key_index;
    let reserved_keys = u32::try_from(RESERVED_KEYS).unwrap();
    assert!(
        (1..=1 + reserved_keys).contains(&next_seal_key_index),
        "{next_seal_key_index}"
    );

    // Corrupted seal key commitments are generated again
    corrupt(&storage, COMMITMENTS_OFFSET);
    let (seal_keys, seal_keys_worker) = new_seal_keys(storage.clone(), 1);
    assert_eq!(
        seal_keys.seal_key_commitments_root(),
        seal_key_commitments_root
    );
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 1);
    worker_result.unwrap();
    check_seals(&seals, next_seal_key_index, seal_key_commitments_root);

    // Another number of real subtrees has another root
    let (seal_keys, _seal_keys_worker) = new_seal_keys(storage, 2);
    assert_ne!(
        seal_keys.seal_key_commitments_root(),
        seal_key_commitments_root
    );
}

/// Seal keys of subtrees without real seal keys count as used, while crossing into the next subtree
/// with real seal keys works
#[test]
#[cfg_attr(miri, ignore = "Generates seal keys, which takes too long under Miri")]
fn seal_keys_of_real_subtrees() {
    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();
    write_counter(&storage, 1, 254);

    let (seal_keys, seal_keys_worker) = new_seal_keys(storage.clone(), 1);
    let seal_key_commitments_root = seal_keys.seal_key_commitments_root();
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 3);
    worker_result.unwrap();
    check_seals(&seals[..2], 254, seal_key_commitments_root);
    assert!(matches!(seals[2], Err(SealKeysError::NoSealKeys)));

    write_counter(&storage, 10, 254);
    let (seal_keys, seal_keys_worker) = new_seal_keys(storage, 2);
    let seal_key_commitments_root = seal_keys.seal_key_commitments_root();
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 4);
    worker_result.unwrap();
    check_seals(&seals, 254, seal_key_commitments_root);
}

/// The last seal keys are used without generating all seal keys: only the last subtree has real
/// public keys, roots of the other subtrees are arbitrary, so their seal keys can't be handed out
#[test]
#[cfg_attr(miri, ignore = "Generates seal keys, which takes too long under Miri")]
fn last_seal_keys_and_wrong_subtree_roots() {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH, &GENESIS_ROOT);
    let storage = MemorySealKeysStorage::default();
    let mut subtree_roots = arbitrary_subtree_roots();
    subtree_roots[LAST_SUBTREE_INDEX] = SealKeyCommitmentsSubtreeMerkleTree::compute_root_only(
        &hashing_keys.seal_key_commitments_tree_key,
        &subtree_public_keys(
            &SECRET_SEED,
            &hashing_keys.wots_public_seed,
            LAST_SUBTREE_INDEX,
        ),
    );
    let seal_key_commitments_root = store_seal_key_commitments(&storage, &subtree_roots);

    write_counter(&storage, 1, WotsPlusCSealKeyIndex::NUM_KEYS - 2);
    let (seal_keys, seal_keys_worker) = new_seal_keys(storage.clone(), LAST_SUBTREE_INDEX + 1);
    assert_eq!(
        seal_keys.seal_key_commitments_root(),
        seal_key_commitments_root
    );
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 3);
    worker_result.unwrap();
    check_seals(
        &seals[..2],
        WotsPlusCSealKeyIndex::NUM_KEYS - 2,
        seal_key_commitments_root,
    );
    assert!(matches!(seals[2], Err(SealKeysError::NoSealKeys)));
    assert_eq!(
        latest_counter(&storage).unwrap().next_seal_key_index,
        WotsPlusCSealKeyIndex::NUM_KEYS
    );

    write_counter(&storage, 10, 256);
    let (seal_keys, seal_keys_worker) = new_seal_keys(storage, LAST_SUBTREE_INDEX + 1);
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 1);
    assert!(matches!(
        worker_result,
        Err(SealKeysError::SubtreeRootMismatch { subtree_index: 1 })
    ));
    assert!(matches!(seals[0], Err(SealKeysError::NoSealKeys)));
}

/// A failed write of the counter stops the worker before the seal key is handed out
#[test]
#[cfg_attr(miri, ignore = "Generates seal keys, which takes too long under Miri")]
fn failed_write() {
    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();
    // Seal key commitments are generated, such that the seal key could be handed out without the
    // write
    drop(new_seal_keys(storage.clone(), 1));

    let (seal_keys, seal_keys_worker) = new_seal_keys(
        ReadOnlyStorage {
            storage: storage.clone(),
        },
        1,
    );
    let (seals, worker_result) = seal(seal_keys, seal_keys_worker, 1);
    assert!(matches!(worker_result, Err(SealKeysError::Io(_))));
    assert!(matches!(seals[0], Err(SealKeysError::NoSealKeys)));
    assert_eq!(latest_counter(&storage), Some(SealKeyCounter::default()));
}
