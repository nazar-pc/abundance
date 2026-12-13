//! Merkle Mountain Range doesn't support hashers with a context, its peaks would only be meaningful
//! if every method call passed the same context

use ab_merkle_tree::mmr::MerkleMountainRange;
use ab_merkle_tree::{MerkleHasher, SizeIndependentMerkleHasher};

#[derive(Debug, Copy, Clone)]
struct ContextHasher<'a>(&'a [u8; 32]);

impl<'a> MerkleHasher for ContextHasher<'a> {
    const OUT_LEN: usize = 32;

    type Context = &'a [u8; 32];

    fn hash_pair(&self, pair: &[[u8; 32]; 2]) -> [u8; 32] {
        let Self(key) = self;
        let [mut left, _right] = *pair;
        left[0] ^= key[0];
        left
    }
}

impl SizeIndependentMerkleHasher for ContextHasher<'_> {
    fn new(context: Self::Context) -> Self {
        Self(context)
    }
}

fn main() {
    MerkleMountainRange::<4, ContextHasher<'_>>::new();
}
