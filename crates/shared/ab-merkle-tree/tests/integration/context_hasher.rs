//! Trees support hashers with a context, which methods that hash take as their first argument

use crate::test_hasher::{ContextTestHasher, OUT_LEN};
use ab_merkle_tree::balanced::BalancedMerkleTree;
use ab_merkle_tree::sparse::{Leaf, SparseMerkleTree};
use ab_merkle_tree::unbalanced::UnbalancedMerkleTree;
use ab_merkle_tree::{MerkleHasher, SizeIndependentMerkleHasher};
use cast_as::CastFrom;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use core::mem::MaybeUninit;
use core::num::NonZeroU128;

type Balanced<'a, 'context, const N: usize> =
    BalancedMerkleTree<'a, N, ContextTestHasher<'context>>;
type Unbalanced<'context> = UnbalancedMerkleTree<ContextTestHasher<'context>>;
type Sparse<'context, const BITS: u8> = SparseMerkleTree<BITS, ContextTestHasher<'context>>;

/// Number of leaves, large enough for trees to hash batches of pairs and buffered leaves
const N: usize = 32;
/// [`N`] as the number of leaves in unbalanced trees
const NUM_LEAVES: u64 = 32;
/// Number of bits of a sparse tree with [`N`] leaves
const BITS: u8 = 5;

fn random_leaves() -> [[u8; OUT_LEN]; N] {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut leaves = [[0u8; OUT_LEN]; N];
    for hash in &mut leaves {
        rng.fill_bytes(hash);
    }
    leaves
}

/// Root of a balanced tree, hashing one level at a time
fn reference_root(hasher: ContextTestHasher<'_>, leaves: &[[u8; OUT_LEN]]) -> [u8; OUT_LEN] {
    let mut level = leaves.to_vec();
    while level.len() > 1 {
        level = level
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| hasher.hash_pair(pair))
            .collect();
    }
    level[0]
}

#[test]
fn context_hasher_roots() {
    let leaves = random_leaves();
    let seeds = [1u64, 2];

    let roots = seeds.each_ref().map(|seed| {
        let root = Balanced::<N>::compute_root_only(seed, &leaves);
        assert_eq!(
            reference_root(ContextTestHasher::new(seed), &leaves),
            root,
            "seed {seed}"
        );
        assert_eq!(
            Balanced::<N>::new(seed, &leaves).root(),
            root,
            "seed {seed}"
        );
        // Unbalanced trees with a power of two leaves are the same as balanced trees
        assert_eq!(
            Unbalanced::compute_root_only::<NUM_LEAVES, _, _>(seed, leaves.iter().copied()),
            Some(root),
            "seed {seed}"
        );
        assert_eq!(
            Unbalanced::compute_root_only_dynamic_len::<NUM_LEAVES, _, _>(
                seed,
                leaves.iter().copied()
            ),
            Some(root),
            "seed {seed}"
        );
        assert_eq!(
            Unbalanced::compute_root_only_array(seed, &leaves),
            root,
            "seed {seed}"
        );
        // Sparse trees without empty leaves are the same as balanced trees
        assert_eq!(
            Sparse::<BITS>::compute_root_only(seed, leaves.iter().map(Leaf::from)),
            Some(root),
            "seed {seed}"
        );
        root
    });
    assert_ne!(roots[0], roots[1]);

    // Trees that are different from balanced trees depend on the context too
    let [first_root, second_root] = seeds.each_ref().map(|seed| {
        Unbalanced::compute_root_only::<NUM_LEAVES, _, _>(seed, leaves[..5].iter().copied())
    });
    assert_ne!(first_root, second_root);
    let [first_root, second_root] = seeds.each_ref().map(|seed| {
        Sparse::<BITS>::compute_root_only(
            seed,
            [
                Leaf::from(&leaves[0]),
                Leaf::Empty {
                    skip_count: NonZeroU128::new(30).unwrap(),
                },
                Leaf::from(&leaves[31]),
            ],
        )
    });
    assert_ne!(first_root, second_root);
}

#[test]
fn context_hasher_proofs() {
    let leaves = random_leaves();
    let seed = 1u64;
    let other_seed = 2u64;

    let tree = Balanced::<N>::new(&seed, &leaves);
    let root = tree.root();

    let proof_buffer = &mut [MaybeUninit::uninit(); _];
    for (leaf_index, (proof, leaf)) in tree.all_proofs().zip(leaves).enumerate() {
        assert!(
            Balanced::<N>::verify(&seed, &root, &proof, leaf_index, leaf),
            "leaf_index {leaf_index}"
        );
        assert!(
            !Balanced::<N>::verify(&other_seed, &root, &proof, leaf_index, leaf),
            "leaf_index {leaf_index}"
        );
        assert_eq!(
            Balanced::<N>::root_from_proof(&seed, &proof, leaf_index, leaf),
            Some(root),
            "leaf_index {leaf_index}"
        );

        let (unbalanced_root, unbalanced_proof) =
            Unbalanced::compute_root_and_proof_in::<NUM_LEAVES, _, _>(
                &seed,
                leaves.iter().copied(),
                leaf_index,
                proof_buffer,
            )
            .unwrap();
        assert_eq!(unbalanced_root, root, "leaf_index {leaf_index}");
        assert_eq!(unbalanced_proof, proof, "leaf_index {leaf_index}");

        let leaf_index = u64::cast_from(leaf_index);
        assert!(
            Unbalanced::verify(&seed, &root, &proof, leaf_index, leaf, NUM_LEAVES),
            "leaf_index {leaf_index}"
        );
        assert!(
            !Unbalanced::verify(&other_seed, &root, &proof, leaf_index, leaf, NUM_LEAVES),
            "leaf_index {leaf_index}"
        );
        assert_eq!(
            Unbalanced::root_from_proof(&seed, &proof, leaf_index, leaf, NUM_LEAVES),
            Some(root),
            "leaf_index {leaf_index}"
        );

        let leaf_index = u128::from(leaf_index);
        assert!(
            Sparse::<BITS>::verify(&seed, &root, &proof, leaf_index, leaf),
            "leaf_index {leaf_index}"
        );
        assert!(
            !Sparse::<BITS>::verify(&other_seed, &root, &proof, leaf_index, leaf),
            "leaf_index {leaf_index}"
        );
    }
}
