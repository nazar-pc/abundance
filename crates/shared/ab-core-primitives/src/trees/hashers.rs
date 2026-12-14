use ab_blake3::{BLOCK_LEN, KEY_LEN, MAX_SIMD_DEGREE, OUT_LEN};
use ab_merkle_tree::{MerkleHasher, MerkleHasherForTreeSize, SizeIndependentMerkleHasher};
use array_reshape::FlattenEach;
use const_fn_specialization::const_fn_specialization;
use core::gca;

/// Keyed BLAKE3 hasher of inner nodes with [`Self::KEY`], which doesn't depend on the tree size.
///
/// Used for trees with a number of leaves known at compile time, the MMR and sparse trees.
#[derive(Debug, Copy, Clone, Ord, PartialOrd, Eq, PartialEq)]
pub struct Blake3StaticMerkleHasher<const KEY: [u8; KEY_LEN]>;

impl<const KEY: [u8; KEY_LEN]> MerkleHasher for Blake3StaticMerkleHasher<KEY> {
    const OUT_LEN: usize = gca!(OUT_LEN);
    const PARALLEL_PAIRS: usize = MAX_SIMD_DEGREE;

    type Context = ();

    #[inline(always)]
    fn hash_pair(&self, pair: &[[u8; OUT_LEN]; 2]) -> [u8; OUT_LEN] {
        ab_blake3::single_block_keyed_hash(self.node_key(), pair.as_flattened())
            .expect("Exactly one block worth of data; qed")
    }

    #[inline(always)]
    fn hash_pairs<const NUM_PAIRS: usize>(
        &self,
        pairs: &[[[u8; OUT_LEN]; 2]; NUM_PAIRS],
    ) -> [[u8; OUT_LEN]; NUM_PAIRS] {
        let mut hashes = [[0; _]; NUM_PAIRS];
        ab_blake3::single_block_keyed_hash_many_exact(
            self.node_key(),
            pairs.flatten_each_ref::<BLOCK_LEN>(),
            &mut hashes,
        );
        hashes
    }

    #[inline(always)]
    fn hash_single_leaf(&self, leaf: &[u8; OUT_LEN]) -> [u8; OUT_LEN] {
        self.single_leaf_root(leaf)
    }
}

const impl<const KEY: [u8; KEY_LEN]> Default for Blake3StaticMerkleHasher<KEY> {
    #[inline(always)]
    fn default() -> Self {
        Self
    }
}

impl<const KEY: [u8; KEY_LEN]> Blake3StaticMerkleHasher<KEY> {
    /// Key of keyed BLAKE3 hash
    pub const KEY: [u8; KEY_LEN] = KEY;

    #[inline(always)]
    fn node_key(&self) -> &[u8; KEY_LEN] {
        &KEY
    }

    /// The key doesn't depend on the tree size, so a single leaf is the root of the tree
    #[inline(always)]
    fn single_leaf_root(self, leaf: &[u8; OUT_LEN]) -> [u8; OUT_LEN] {
        *leaf
    }
}

/// Keyed BLAKE3 hasher of inner nodes with [`Self::key()`], which commits to the tree size.
///
/// Used for trees with a number of leaves that is only known at runtime.
#[derive(Debug, Copy, Clone, Ord, PartialOrd, Eq, PartialEq)]
pub struct Blake3SizedMerkleHasher<const BASE_KEY: [u8; KEY_LEN]> {
    key: [u8; KEY_LEN],
}

impl<const BASE_KEY: [u8; KEY_LEN]> MerkleHasher for Blake3SizedMerkleHasher<BASE_KEY> {
    const OUT_LEN: usize = gca!(OUT_LEN);
    const PARALLEL_PAIRS: usize = MAX_SIMD_DEGREE;

    type Context = ();

    #[inline(always)]
    fn hash_pair(&self, pair: &[[u8; OUT_LEN]; 2]) -> [u8; OUT_LEN] {
        ab_blake3::single_block_keyed_hash(self.node_key(), pair.as_flattened())
            .expect("Exactly one block worth of data; qed")
    }

    #[inline(always)]
    fn hash_pairs<const NUM_PAIRS: usize>(
        &self,
        pairs: &[[[u8; OUT_LEN]; 2]; NUM_PAIRS],
    ) -> [[u8; OUT_LEN]; NUM_PAIRS] {
        let mut hashes = [[0; _]; NUM_PAIRS];
        ab_blake3::single_block_keyed_hash_many_exact(
            self.node_key(),
            pairs.flatten_each_ref::<BLOCK_LEN>(),
            &mut hashes,
        );
        hashes
    }

    #[inline(always)]
    fn hash_single_leaf(&self, leaf: &[u8; OUT_LEN]) -> [u8; OUT_LEN] {
        self.single_leaf_root(leaf)
    }
}

const impl<const BASE_KEY: [u8; KEY_LEN]> MerkleHasherForTreeSize
    for Blake3SizedMerkleHasher<BASE_KEY>
{
    #[inline(always)]
    fn new_for_tree_size((): Self::Context, num_leaves: u64) -> Self {
        Self {
            key: Self::key(num_leaves),
        }
    }
}

#[const_fn_specialization]
impl<const BASE_KEY: [u8; KEY_LEN]> Blake3SizedMerkleHasher<BASE_KEY> {
    pub(super) const BASE_KEY: [u8; KEY_LEN] = BASE_KEY;

    /// Key of keyed BLAKE3 hash for a tree with `num_leaves` leaves
    #[inline(always)]
    pub const fn key(num_leaves: u64) -> [u8; KEY_LEN] {
        ab_blake3::const_keyed_hash(&BASE_KEY, &num_leaves.to_le_bytes())
    }

    /// Key of keyed BLAKE3 hash for a tree with `num_leaves` leaves
    #[inline(always)]
    pub fn key(num_leaves: u64) -> [u8; KEY_LEN] {
        ab_blake3::single_block_keyed_hash(&BASE_KEY, &num_leaves.to_le_bytes())
            .expect("Less than a single block worth of bytes; qed")
    }

    #[inline(always)]
    fn node_key(&self) -> &[u8; KEY_LEN] {
        &self.key
    }

    /// The key commits to the tree size, so a single leaf is hashed with it too
    #[inline(always)]
    fn single_leaf_root(&self, leaf: &[u8; OUT_LEN]) -> [u8; OUT_LEN] {
        ab_blake3::single_block_keyed_hash(&self.key, leaf)
            .expect("Less than a single block worth of bytes; qed")
    }
}

/// Keyed BLAKE3 hasher of inner nodes with its context as the key and nodes of
/// `TRUNCATED_OUT_LEN` bytes, which doesn't depend on the tree size.
///
/// Used for trees whose key is only known at runtime. A node is the keyed hash of a pair of nodes
/// padded with zeroes to a full BLAKE3 block, truncated to `TRUNCATED_OUT_LEN` bytes. Hashing a
/// node costs a single compression, the same as hashing a pair of 32-byte nodes, and many pairs are
/// hashed at once with SIMD.
#[derive(Debug, Copy, Clone, Ord, PartialOrd, Eq, PartialEq)]
pub struct Blake3ContextKeyMerkleHasher<'a, const TRUNCATED_OUT_LEN: usize> {
    key: &'a [u8; KEY_LEN],
}

impl<'a, const TRUNCATED_OUT_LEN: usize> MerkleHasher
    for Blake3ContextKeyMerkleHasher<'a, TRUNCATED_OUT_LEN>
{
    const OUT_LEN: usize = gca!(TRUNCATED_OUT_LEN);
    const PARALLEL_PAIRS: usize = MAX_SIMD_DEGREE;

    type Context = &'a [u8; KEY_LEN];

    #[inline(always)]
    fn hash_pair(&self, pair: &[[u8; TRUNCATED_OUT_LEN]; 2]) -> [u8; TRUNCATED_OUT_LEN] {
        let hash = ab_blake3::single_block_keyed_hash(self.key, &Self::padded_pair(pair))
            .expect("Exactly one block worth of data; qed");
        Self::truncate(&hash)
    }

    #[inline(always)]
    fn hash_pairs<const NUM_PAIRS: usize>(
        &self,
        pairs: &[[[u8; TRUNCATED_OUT_LEN]; 2]; NUM_PAIRS],
    ) -> [[u8; TRUNCATED_OUT_LEN]; NUM_PAIRS] {
        let blocks = pairs.each_ref().map(Self::padded_pair);
        let mut hashes = [[0; _]; NUM_PAIRS];
        ab_blake3::single_block_keyed_hash_many_exact(self.key, &blocks, &mut hashes);
        hashes.each_ref().map(Self::truncate)
    }
}

const impl<const TRUNCATED_OUT_LEN: usize> SizeIndependentMerkleHasher
    for Blake3ContextKeyMerkleHasher<'_, TRUNCATED_OUT_LEN>
{
    #[inline(always)]
    fn new(context: Self::Context) -> Self {
        const {
            assert!(
                TRUNCATED_OUT_LEN > 0 && TRUNCATED_OUT_LEN < OUT_LEN,
                "Nodes must be non-empty and shorter than the BLAKE3 output"
            );
        }

        Self { key: context }
    }
}

impl<const TRUNCATED_OUT_LEN: usize> Blake3ContextKeyMerkleHasher<'_, TRUNCATED_OUT_LEN> {
    /// A pair of nodes padded with zeroes to a full BLAKE3 block
    // TODO: Hash pairs without padding once `ab-blake3` can hash many inputs shorter than a block
    //  with SIMD
    #[inline(always)]
    fn padded_pair(pair: &[[u8; TRUNCATED_OUT_LEN]; 2]) -> [u8; BLOCK_LEN] {
        let mut block = [0; BLOCK_LEN];
        let (left, rest) = block
            .split_first_chunk_mut::<TRUNCATED_OUT_LEN>()
            .expect("Two nodes are shorter than two BLAKE3 outputs, which is one block; qed");
        let (right, _padding) = rest
            .split_first_chunk_mut::<TRUNCATED_OUT_LEN>()
            .expect("Two nodes are shorter than two BLAKE3 outputs, which is one block; qed");
        let [left_node, right_node] = pair;
        *left = *left_node;
        *right = *right_node;
        block
    }

    /// The beginning of a hash, which is the node
    #[inline(always)]
    fn truncate(hash: &[u8; OUT_LEN]) -> [u8; TRUNCATED_OUT_LEN] {
        *hash
            .first_chunk::<TRUNCATED_OUT_LEN>()
            .expect("Node is shorter than the BLAKE3 output; qed")
    }
}
