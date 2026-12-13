//! Hashers without a context that implement `Default` don't depend on the tree size, so they can't
//! implement `MerkleHasherForTreeSize` themselves

#![feature(const_trait_impl)]

use ab_merkle_tree::{MerkleHasher, MerkleHasherForTreeSize};

#[derive(Debug, Default)]
struct TreeSizeHasher;

impl MerkleHasher for TreeSizeHasher {
    const OUT_LEN: usize = 32;

    type Context = ();

    fn hash_pair(&self, pair: &[[u8; 32]; 2]) -> [u8; 32] {
        let [left, _right] = *pair;
        left
    }
}

const impl MerkleHasherForTreeSize for TreeSizeHasher {
    fn new_for_tree_size((): Self::Context, _num_leaves: u64) -> Self {
        Self
    }
}

fn main() {}
