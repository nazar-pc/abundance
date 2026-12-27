use crate::test_hasher::{
    BalancedMerkleTree, MerkleMountainRange, OUT_LEN, ParallelTestHasher, UnbalancedMerkleTree,
};
use ab_merkle_tree::balanced::PROOF_ELEMENTS;
use ab_merkle_tree::{MerkleHasherForTreeSize, balanced};
use cast_as::CastFrom;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use core::mem::MaybeUninit;

#[test]
fn mt_balanced_2_leaves() {
    test_basic::<2, 2>();
}

#[test]
fn mt_balanced_4_leaves() {
    test_basic::<4, 4>();
}

#[test]
fn mt_balanced_8_leaves() {
    test_basic::<8, 8>();
}

#[test]
fn mt_balanced_16_leaves() {
    test_basic::<16, 16>();
}

#[test]
fn mt_balanced_32_leaves() {
    test_basic::<32, 32>();
}

#[test]
#[cfg(not(feature = "no-panic"))]
#[cfg_attr(miri, ignore)]
fn mt_balanced_64_leaves() {
    test_basic::<64, 64>();
}

#[test]
fn mt_balanced_parallel_pairs() {
    test_parallel_pairs::<2>();
    test_parallel_pairs::<4>();
    test_parallel_pairs::<8>();
    test_parallel_pairs::<16>();
    test_parallel_pairs::<32>();
}

/// Trees are the same regardless of how many pairs the hasher hashes in parallel
fn test_parallel_pairs<const N: usize>() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());

    let leaves = {
        let mut leaves = [[0u8; OUT_LEN]; N];
        for hash in &mut leaves {
            rng.fill_bytes(hash);
        }
        leaves
    };

    let expected_tree = BalancedMerkleTree::new((), &leaves);

    test_parallel_pairs_hasher::<N, ParallelTestHasher<8>>(&leaves, &expected_tree);
    test_parallel_pairs_hasher::<N, ParallelTestHasher<32>>(&leaves, &expected_tree);
}

fn test_parallel_pairs_hasher<const N: usize, H>(
    leaves: &[[u8; H::OUT_LEN]; N],
    expected_tree: &BalancedMerkleTree<'_, N>,
) where
    H: MerkleHasherForTreeSize<Context = ()>,
{
    let parallel_pairs = H::PARALLEL_PAIRS;
    let expected_root = expected_tree.root();
    let tree = balanced::BalancedMerkleTree::<N, H>::new((), leaves);

    assert_eq!(
        tree.root().as_slice(),
        expected_root.as_slice(),
        "N {N} PARALLEL_PAIRS {parallel_pairs}"
    );
    assert_eq!(
        balanced::BalancedMerkleTree::<N, H>::compute_root_only((), leaves).as_slice(),
        expected_root.as_slice(),
        "N {N} PARALLEL_PAIRS {parallel_pairs}"
    );
    assert!(
        tree.all_proofs()
            .map(|proof| proof.as_flattened().to_vec())
            .eq(expected_tree
                .all_proofs()
                .map(|proof| proof.as_flattened().to_vec())),
        "N {N} PARALLEL_PAIRS {parallel_pairs}"
    );
}

fn test_basic<const N: usize, const N_U64: u64>() {
    assert_eq!(u64::cast_from(N), N_U64);

    let mut rng = ChaCha8Rng::from_seed(Default::default());

    let leaves = {
        let mut leaves = [[0u8; OUT_LEN]; N];
        for hash in &mut leaves {
            rng.fill_bytes(hash);
        }
        leaves
    };

    let tree = BalancedMerkleTree::new((), &leaves);
    let root = tree.root();
    #[cfg(feature = "alloc")]
    assert_eq!(BalancedMerkleTree::new_boxed((), &leaves).root(), root);

    assert_eq!(BalancedMerkleTree::compute_root_only((), &leaves), root);
    assert_eq!(
        UnbalancedMerkleTree::compute_root_only::<N_U64, _, _>((), leaves.iter().copied()).unwrap(),
        root
    );
    {
        let mut mmr = MerkleMountainRange::<N_U64>::new();
        assert!(mmr.add_leaves(leaves.iter().copied()));
        assert_eq!(mmr.root().unwrap(), root);
    }

    let random_hash = {
        let mut hash = [0u8; OUT_LEN];
        rng.fill_bytes(&mut hash);
        hash
    };
    let random_proof = {
        let mut proof = [[0u8; OUT_LEN]; PROOF_ELEMENTS::<N>];
        for hash in &mut proof {
            rng.fill_bytes(hash);
        }
        proof
    };

    // Ensure the number of proofs (declared and actual) is what it is expected to be
    assert_eq!(tree.all_proofs().len(), N);
    assert_eq!(tree.all_proofs().count(), N);
    // Above methods are overridden with more efficient implementation, below is an honest iteration
    // over all elements
    assert_eq!(
        {
            let mut count = 0usize;
            for _proof in tree.all_proofs() {
                count += 1;
            }
            count
        },
        N
    );

    let mut mmr = MerkleMountainRange::<N_U64>::new();
    assert_eq!(
        mmr.peaks(),
        MerkleMountainRange::from_peaks(&mmr.peaks())
            .unwrap()
            .peaks()
    );
    let proof_buffer_unbalanced = &mut [MaybeUninit::uninit(); _];
    let proof_buffer_mmr = &mut [MaybeUninit::uninit(); _];

    assert_eq!(
        BalancedMerkleTree::<N>::root_from_proof((), &random_proof, N, random_hash),
        None,
        "N {N}"
    );

    for (leaf_index, (proof, leaf)) in tree.all_proofs().zip(leaves).enumerate() {
        assert!(
            BalancedMerkleTree::<N>::verify((), &root, &proof, leaf_index, leaf),
            "N {N} leaf_index {leaf_index}"
        );
        assert_eq!(
            BalancedMerkleTree::<N>::root_from_proof((), &proof, leaf_index, leaf),
            Some(root),
            "N {N} leaf_index {leaf_index}"
        );
        // Proof is empty for a single leaf and will never fail
        if N > 1 {
            assert!(
                !BalancedMerkleTree::<N>::verify((), &root, &random_proof, leaf_index, leaf),
                "N {N} leaf_index {leaf_index}"
            );
        }
        if let Some(bad_leaf_index) = leaf_index.checked_sub(1) {
            assert!(
                !BalancedMerkleTree::<N>::verify((), &root, &proof, bad_leaf_index, leaf),
                "N {N} leaf_index {leaf_index}"
            );
        }
        assert!(
            !BalancedMerkleTree::<N>::verify((), &root, &proof, leaf_index + 1, leaf),
            "N {N} leaf_index {leaf_index}"
        );
        assert!(
            !BalancedMerkleTree::<N>::verify((), &root, &proof, leaf_index, random_hash),
            "N {N} leaf_index {leaf_index}"
        );

        // Ensure unbalanced implementation produces the same proofs and can verify them
        // successfully
        let (unbalanced_root, unbalanced_proof) =
            UnbalancedMerkleTree::compute_root_and_proof_in::<N_U64, _, _>(
                (),
                leaves.iter().copied(),
                leaf_index,
                proof_buffer_unbalanced,
            )
            .unwrap();
        assert_eq!(unbalanced_root, root, "N {N} leaf_index {leaf_index}");
        assert_eq!(
            proof.as_slice(),
            unbalanced_proof,
            "N {N} leaf_index {leaf_index}"
        );
        #[cfg(feature = "alloc")]
        {
            let (unbalanced_root, unbalanced_proof) =
                UnbalancedMerkleTree::compute_root_and_proof::<N_U64, _, _>(
                    (),
                    leaves.iter().copied(),
                    leaf_index,
                )
                .unwrap();
            assert_eq!(unbalanced_root, root, "N {N} leaf_index {leaf_index}");
            assert_eq!(
                proof.as_slice(),
                unbalanced_proof.as_slice(),
                "N {N} leaf_index {leaf_index}"
            );
        }
        assert!(
            UnbalancedMerkleTree::verify(
                (),
                &root,
                &proof,
                u64::cast_from(leaf_index),
                leaf,
                N_U64
            ),
            "N {N} leaf_index {leaf_index}"
        );
        // Proof is empty for a single leaf and will never fail
        if N > 1 {
            assert!(
                !UnbalancedMerkleTree::verify(
                    (),
                    &root,
                    &random_proof,
                    u64::cast_from(leaf_index),
                    leaf,
                    N_U64
                ),
                "N {N} leaf_index {leaf_index}"
            );
        }
        if let Some(bad_leaf_index) = leaf_index.checked_sub(1) {
            assert!(
                !UnbalancedMerkleTree::verify(
                    (),
                    &root,
                    &proof,
                    u64::cast_from(bad_leaf_index),
                    leaf,
                    N_U64
                ),
                "N {N} leaf_index {leaf_index}"
            );
        }
        assert!(
            !UnbalancedMerkleTree::verify(
                (),
                &root,
                &proof,
                u64::cast_from(leaf_index) + 1,
                leaf,
                N_U64
            ),
            "N {N} leaf_index {leaf_index}"
        );
        assert!(
            !UnbalancedMerkleTree::verify(
                (),
                &root,
                &proof,
                u64::cast_from(leaf_index),
                random_hash,
                N_U64
            ),
            "N {N} leaf_index {leaf_index}"
        );

        // Ensure MMR implementation produces the same proofs and can verify them successfully
        let mmr_before = mmr;

        // Add leaves individually with proof generation
        let (expected_mmr_root, expected_mmr_proof) = mmr
            .add_leaf_and_compute_proof_in(&leaf, proof_buffer_mmr)
            .unwrap();
        assert_eq!(
            mmr.peaks(),
            MerkleMountainRange::from_peaks(&mmr.peaks())
                .unwrap()
                .peaks(),
            "N {N} leaf_index {leaf_index}"
        );
        assert_eq!(
            mmr.num_leaves(),
            u64::cast_from(leaf_index) + 1,
            "N {N} leaf_index {leaf_index}"
        );
        assert_eq!(
            mmr.root().unwrap(),
            expected_mmr_root,
            "N {N} leaf_index {leaf_index}"
        );
        assert!(
            UnbalancedMerkleTree::verify(
                (),
                &expected_mmr_root,
                expected_mmr_proof,
                u64::cast_from(leaf_index),
                leaf,
                u64::cast_from(leaf_index) + 1
            ),
            "N {N} leaf_index {leaf_index}"
        );
        assert!(
            MerkleMountainRange::<N_U64>::verify(
                &expected_mmr_root,
                expected_mmr_proof,
                u64::cast_from(leaf_index),
                leaf,
                u64::cast_from(leaf_index) + 1
            ),
            "N {N} leaf_index {leaf_index}"
        );

        // Add leaves individually without proof generation
        {
            let mut mmr = mmr_before;
            assert!(mmr.add_leaf(&leaf));
            assert_eq!(
                mmr.num_leaves(),
                u64::cast_from(leaf_index) + 1,
                "N {N} leaf_index {leaf_index}"
            );
            assert_eq!(
                mmr.root().unwrap(),
                expected_mmr_root,
                "N {N} leaf_index {leaf_index}"
            );
        }

        // Add leaves individually with proof generation and `alloc`
        #[cfg(feature = "alloc")]
        {
            let mut mmr = mmr_before;
            let (mmr_root, mmr_proof) = mmr.add_leaf_and_compute_proof(&leaf).unwrap();
            assert_eq!(
                mmr.num_leaves(),
                u64::cast_from(leaf_index) + 1,
                "N {N} leaf_index {leaf_index}"
            );
            assert_eq!(mmr_root, expected_mmr_root, "N {N} leaf_index {leaf_index}");
            assert_eq!(
                mmr_proof.as_slice(),
                expected_mmr_proof,
                "N {N} leaf_index {leaf_index}"
            );
        }

        // Add leaves in bulk without proof generation
        {
            let mut mmr = MerkleMountainRange::<N_U64>::new();
            assert!(mmr.add_leaves(leaves.iter().copied().take(leaf_index + 1)));
            assert_eq!(
                mmr.num_leaves(),
                u64::cast_from(leaf_index) + 1,
                "N {N} leaf_index {leaf_index}"
            );
            assert_eq!(
                mmr.root().unwrap(),
                expected_mmr_root,
                "N {N} leaf_index {leaf_index}"
            );
        }

        // Add leaves after incremental in bulk without proof generation
        {
            // Add all but last incrementally, then the last in bulk
            {
                let mut mmr = MerkleMountainRange::<N_U64>::new();
                for leaf in leaves.iter().take(leaf_index) {
                    assert!(mmr.add_leaf(leaf), "N {N} leaf_index {leaf_index}");
                }
                assert!(mmr.add_leaves(leaves.iter().copied().skip(leaf_index).take(1)));
                assert_eq!(
                    mmr.num_leaves(),
                    u64::cast_from(leaf_index) + 1,
                    "N {N} leaf_index {leaf_index}"
                );
                assert_eq!(
                    mmr.root().unwrap(),
                    expected_mmr_root,
                    "N {N} leaf_index {leaf_index}"
                );
            }
            // Add one incrementally, then the rest in bulk
            {
                let mut mmr = MerkleMountainRange::<N_U64>::new();
                for leaf in leaves.iter().take(1) {
                    assert!(mmr.add_leaf(leaf), "N {N} leaf_index {leaf_index}");
                }
                assert!(mmr.add_leaves(leaves.iter().copied().skip(1).take(leaf_index)));
                assert_eq!(
                    mmr.num_leaves(),
                    u64::cast_from(leaf_index) + 1,
                    "N {N} leaf_index {leaf_index}"
                );
                assert_eq!(
                    mmr.root().unwrap(),
                    expected_mmr_root,
                    "N {N} leaf_index {leaf_index}"
                );
            }
        }

        assert!(
            MerkleMountainRange::<N_U64>::verify(
                &root,
                &proof,
                u64::cast_from(leaf_index),
                leaf,
                N_U64
            ),
            "N {N} leaf_index {leaf_index}"
        );
        // Proof is empty for a single leaf and will never fail
        if N > 1 {
            assert!(
                !MerkleMountainRange::<N_U64>::verify(
                    &root,
                    &random_proof,
                    u64::cast_from(leaf_index),
                    leaf,
                    u64::cast_from(leaf_index) + 1
                ),
                "N {N} leaf_index {leaf_index}"
            );
        }
        if let Some(bad_leaf_index) = leaf_index.checked_sub(1) {
            assert!(
                !MerkleMountainRange::<N_U64>::verify(
                    &root,
                    &proof,
                    u64::cast_from(bad_leaf_index),
                    leaf,
                    u64::cast_from(leaf_index) + 1
                ),
                "N {N} leaf_index {leaf_index}"
            );
        }
        assert!(
            !MerkleMountainRange::<N_U64>::verify(
                &root,
                &proof,
                u64::cast_from(leaf_index) + 1,
                leaf,
                u64::cast_from(leaf_index) + 1
            ),
            "N {N} leaf_index {leaf_index}"
        );
        assert!(
            !MerkleMountainRange::<N_U64>::verify(
                &root,
                &proof,
                u64::cast_from(leaf_index),
                random_hash,
                u64::cast_from(leaf_index) + 1
            ),
            "N {N} leaf_index {leaf_index}"
        );

        if leaf_index == leaves.len() - 1 {
            assert_eq!(root, expected_mmr_root, "N {N} leaf_index {leaf_index}");
            assert_eq!(proof, expected_mmr_proof, "N {N} leaf_index {leaf_index}");
        }
    }
}
