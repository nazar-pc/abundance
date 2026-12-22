use crate::solutions::ShardMembershipCommitment;
use crate::trees::hashers::Blake3ContextKeyMerkleHasher;
use crate::trees::{
    BlockMerkleMountainRangeHasher, ShardMembershipCommitmentsMerkleHasher,
    ShardMembershipCommitmentsMerkleTree, TransactionsMerkleHasher,
};
use ab_blake3::{BLOCK_LEN, KEY_LEN, OUT_LEN};
use ab_merkle_tree::balanced::BalancedMerkleTree;
use ab_merkle_tree::{MerkleHasher, MerkleHasherForTreeSize, SizeIndependentMerkleHasher};
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};

type ContextKeyMerkleTree<'a, 'key, const NUM_LEAVES: usize> = BalancedMerkleTree<
    'a,
    NUM_LEAVES,
    Blake3ContextKeyMerkleHasher<'key, { ShardMembershipCommitment::SIZE }>,
>;

fn random_pairs<const NODE_LEN: usize, const NUM_PAIRS: usize>() -> [[[u8; NODE_LEN]; 2]; NUM_PAIRS]
{
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut pairs = [[[0u8; NODE_LEN]; 2]; NUM_PAIRS];
    for node in pairs.as_flattened_mut() {
        rng.fill_bytes(node);
    }
    pairs
}

fn test_hasher<const NUM_PAIRS: usize, Hasher>(hasher: &Hasher, key: &[u8; KEY_LEN])
where
    Hasher: MerkleHasher<OUT_LEN = { OUT_LEN }>,
{
    let pairs = random_pairs::<OUT_LEN, NUM_PAIRS>();
    let hashes = pairs.each_ref().map(|pair| hasher.hash_pair(pair));

    for (pair, hash) in pairs.iter().zip(&hashes) {
        assert_eq!(
            *hash,
            ab_blake3::const_keyed_hash(key, pair.as_flattened()),
            "NUM_PAIRS {NUM_PAIRS}"
        );
    }
    assert_eq!(hasher.hash_pairs(&pairs), hashes, "NUM_PAIRS {NUM_PAIRS}");
}

#[test]
fn static_hasher() {
    let hasher = BlockMerkleMountainRangeHasher::default();
    let key = &BlockMerkleMountainRangeHasher::KEY;
    test_hasher::<1, _>(&hasher, key);
    test_hasher::<3, _>(&hasher, key);
    test_hasher::<16, _>(&hasher, key);
    test_hasher::<17, _>(&hasher, key);

    // Doesn't depend on the tree size, so a single leaf is the root as is
    let [[leaf, _]] = random_pairs::<OUT_LEN, 1>();
    assert_eq!(
        BlockMerkleMountainRangeHasher::default().hash_single_leaf(&leaf),
        leaf
    );
}

#[test]
fn sized_hasher() {
    const KEY: [u8; KEY_LEN] = TransactionsMerkleHasher::key(5);

    // The key computed in `const` context and at runtime must be the same
    assert_eq!(KEY, TransactionsMerkleHasher::key(5));
    assert_eq!(
        KEY,
        ab_blake3::const_keyed_hash(&TransactionsMerkleHasher::BASE_KEY, &5u64.to_le_bytes())
    );
    assert_ne!(KEY, TransactionsMerkleHasher::key(6));

    let hasher = TransactionsMerkleHasher::new_for_tree_size((), 5);
    test_hasher::<1, _>(&hasher, &KEY);
    test_hasher::<3, _>(&hasher, &KEY);
    test_hasher::<16, _>(&hasher, &KEY);
    test_hasher::<17, _>(&hasher, &KEY);

    // Commits to the tree size, so a single leaf is hashed with the key for one leaf
    let [[leaf, _]] = random_pairs::<OUT_LEN, 1>();
    assert_eq!(
        TransactionsMerkleHasher::new_for_tree_size((), 1).hash_single_leaf(&leaf),
        ab_blake3::const_keyed_hash(&TransactionsMerkleHasher::key(1), &leaf)
    );
}

fn test_context_key_hasher<const NODE_LEN: usize, const NUM_PAIRS: usize>(key: &[u8; KEY_LEN]) {
    let hasher = Blake3ContextKeyMerkleHasher::<NODE_LEN>::new(key);
    let pairs = random_pairs::<NODE_LEN, NUM_PAIRS>();
    let hashes = pairs.each_ref().map(|pair| hasher.hash_pair(pair));

    for (pair, hash) in pairs.iter().zip(&hashes) {
        // The pair is padded with zeroes to a full block and the hash is truncated
        let mut block = [0u8; BLOCK_LEN];
        block[..NODE_LEN * 2].copy_from_slice(pair.as_flattened());
        assert_eq!(
            hash.as_slice(),
            &ab_blake3::const_keyed_hash(key, &block)[..NODE_LEN],
            "NODE_LEN {NODE_LEN} NUM_PAIRS {NUM_PAIRS}"
        );
    }
    assert_eq!(
        hasher.hash_pairs(&pairs),
        hashes,
        "NODE_LEN {NODE_LEN} NUM_PAIRS {NUM_PAIRS}"
    );
}

#[test]
fn context_key_hasher() {
    let key = ab_blake3::const_hash(b"context-key");
    test_context_key_hasher::<16, 1>(&key);
    test_context_key_hasher::<16, 3>(&key);
    test_context_key_hasher::<16, 16>(&key);
    test_context_key_hasher::<16, 17>(&key);
    test_context_key_hasher::<20, 1>(&key);
    test_context_key_hasher::<20, 3>(&key);
    test_context_key_hasher::<20, 16>(&key);
    test_context_key_hasher::<20, 17>(&key);

    // Doesn't depend on the tree size, so a single leaf is the root as is
    let [[leaf, _]] = random_pairs::<16, 1>();
    assert_eq!(
        Blake3ContextKeyMerkleHasher::new(&key).hash_single_leaf(&leaf),
        leaf
    );
}

#[test]
fn context_key_hasher_roots() {
    let key = ab_blake3::const_hash(b"context-key");
    let other_key = ab_blake3::const_hash(b"other-context-key");
    let leaves = *random_pairs::<
        { ShardMembershipCommitment::SIZE },
        { ShardMembershipCommitment::NUM_CHAINS / 2 },
    >()
    .as_flattened()
    .as_array::<{ ShardMembershipCommitment::NUM_CHAINS }>()
    .unwrap();

    let tree =
        ContextKeyMerkleTree::<{ ShardMembershipCommitment::NUM_CHAINS }>::new(&key, &leaves);
    let root = tree.root();
    assert_eq!(
        ContextKeyMerkleTree::<{ ShardMembershipCommitment::NUM_CHAINS }>::compute_root_only(
            &key, &leaves
        ),
        root
    );
    assert_ne!(
        ContextKeyMerkleTree::<{ ShardMembershipCommitment::NUM_CHAINS }>::compute_root_only(
            &other_key, &leaves
        ),
        root
    );

    for (leaf_index, (leaf, proof)) in leaves.iter().zip(tree.all_proofs()).enumerate() {
        // Only leaves at the edges of the tree and of its halves under Miri, all of them take too
        // long there
        if cfg!(miri) && ![0, 1, 127, 128, 254, 255].contains(&leaf_index) {
            continue;
        }
        assert_eq!(
            ContextKeyMerkleTree::<{ ShardMembershipCommitment::NUM_CHAINS }>::root_from_proof(
                &key, &proof, leaf_index, *leaf
            ),
            Some(root),
            "Leaf {leaf_index}"
        );
        assert_ne!(
            ContextKeyMerkleTree::<{ ShardMembershipCommitment::NUM_CHAINS }>::root_from_proof(
                &other_key, &proof, leaf_index, *leaf
            ),
            Some(root),
            "Leaf {leaf_index}"
        );
    }

    // A tree of trees is the same as one larger tree
    let mut subtree_roots = [[0; ShardMembershipCommitment::SIZE]; 16];
    for (subtree_root, subtree_leaves) in subtree_roots.iter_mut().zip(leaves.as_chunks().0) {
        *subtree_root = ContextKeyMerkleTree::<16>::compute_root_only(&key, subtree_leaves);
    }
    assert_eq!(
        ContextKeyMerkleTree::<16>::compute_root_only(&key, &subtree_roots),
        root
    );

    // The shard membership commitments tree hashes like the context key hasher with its fixed key,
    // which is the hash of its name like the keys of other trees
    assert_eq!(
        ShardMembershipCommitmentsMerkleHasher::KEY,
        ab_blake3::const_hash(b"shard-membership-commitments-merkle-tree")
    );
    assert_eq!(
        ShardMembershipCommitmentsMerkleTree::compute_root_only((), &leaves),
        ContextKeyMerkleTree::<{ ShardMembershipCommitment::NUM_CHAINS }>::compute_root_only(
            &ShardMembershipCommitmentsMerkleHasher::KEY,
            &leaves
        )
    );
}
