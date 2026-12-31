//! Farm commitments.
//!
//! Every farm commits once to
//! [`ShardMembershipCommitment::NUM_CHAINS`] shard membership commitment chains of
//! [`ShardMembershipCommitment::CHAIN_LENGTH`] values each, derived from a secret
//! [`ShardMembershipCommitmentsSeed`] of the farm. The values are the shard membership commitments,
//! which are revealed one per shard rotation in reverse order, so a revealed shard membership
//! commitment doesn't allow predicting the next one, see [`ShardMembershipCommitmentChain`] for
//! details. The ends of the chains are the leaves of the shard membership commitments tree.
//!
//! Every farm also has [`WotsPlusCSealKeyIndex::NUM_KEYS`] WOTS+C seal keys, their public keys are
//! the leaves of the seal key commitments tree, see [`SealKeyCommitmentsMerkleTree`]. Their hashes
//! are keyed with [`SealKeyHashingKeys`], which are derived from the root of the shard membership
//! commitments tree, so hash functions of seal keys differ between farms with different shard
//! membership commitments.
//!
//! The roots of the shard membership commitments tree and the seal key commitments tree are in turn
//! committed to by the farm commitments root, together with the seal type, see
//! [`FarmCommitmentsRoot::derive()`]. All sectors of the farm, whatever history size they are
//! plotted at, are bound to the farm commitments root through [`SectorId`], and it keys the
//! derivation of the shard the farm is assigned to in every shard rotation, see
//! [`NumShards::derive_shard_index()`].
//!
//! Shard membership commitment chains, their tree and the farm commitments root are hashed with
//! fixed keys. [`SealKeyHashingKeys`] are derived from the genesis root, which binds seal keys to
//! the chain, and so the farm commitments root and everything derived from it: sector IDs and
//! proofs of space, replot points and shard assignment. With a genesis block that commits to
//! entropy only known at launch, nothing can be plotted before the chain starts.
//!
//! A verifier computes everything here from the block: the root of the shard membership
//! commitments tree from the revealed shard membership commitment, then [`SealKeyHashingKeys`]
//! from that root and the genesis root, the root of the seal key commitments tree from the seal,
//! and finally the farm commitments root. There is no separate identifier of a farm, the root of
//! the shard membership commitments tree is the first per-farm value in that order.
//!
//! Everything here is computed either from public data, which is what verifiers do, or from the
//! seed, which is private to the farm and the node it trusts.
//!
//! [`SectorId`]: crate::sectors::SectorId
//! [`FarmCommitmentsRoot::derive()`]: crate::solutions::FarmCommitmentsRoot::derive
//! [`WotsPlusCSealKeyIndex::NUM_KEYS`]: crate::wots_plus_c_seal::WotsPlusCSealKeyIndex::NUM_KEYS
//! [`SealKeyCommitmentsMerkleTree`]: crate::trees::SealKeyCommitmentsMerkleTree
//! [`NumShards::derive_shard_index()`]: crate::shard::NumShards::derive_shard_index

#[cfg(test)]
mod tests;

use crate::block::BlockRoot;
use crate::sectors::SectorId;
use crate::solutions::{
    FarmCommitmentsRoot, ShardMembershipCommitment, ShardMembershipCommitmentsRoot,
    ShardRotationIndex,
};
use crate::wots_plus_c_seal::WotsPlusCSealPublicSeed;
use ab_blake3::{KEY_LEN, OUT_LEN, single_block_derive_key, single_block_keyed_hash};
use ab_io_type::trivial_type::TrivialType;
use core::fmt;
use core::iter::{FusedIterator, TrustedLen};
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, MaxEncodedLen};
#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const {
    assert!(
        ShardMembershipCommitment::SIZE < OUT_LEN,
        "Shard membership commitments are truncated BLAKE3 hashes"
    );
    assert!(
        ShardMembershipCommitment::NUM_CHAINS.is_power_of_two(),
        "Chain ends are leaves of a balanced Merkle Tree"
    );
    assert!(
        ShardMembershipCommitment::NUM_CHAINS <= usize::from(u8::MAX) + 1,
        "Chain index is a single byte"
    );
}

/// Secret seed of shard membership commitment chains of a farm, see
/// [`ShardMembershipCommitmentChain`]
#[derive(Copy, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct ShardMembershipCommitmentsSeed([u8; ShardMembershipCommitmentsSeed::SIZE]);

impl fmt::Debug for ShardMembershipCommitmentsSeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The seed is secret, so it is redacted to not end up in logs
        f.debug_tuple("ShardMembershipCommitmentsSeed")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentsSeedBinary([u8; ShardMembershipCommitmentsSeed::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentsSeedHex(
    #[serde(with = "hex")] [u8; ShardMembershipCommitmentsSeed::SIZE],
);

#[cfg(feature = "serde")]
impl Serialize for ShardMembershipCommitmentsSeed {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            ShardMembershipCommitmentsSeedHex(self.0).serialize(serializer)
        } else {
            ShardMembershipCommitmentsSeedBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ShardMembershipCommitmentsSeed {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            ShardMembershipCommitmentsSeedHex::deserialize(deserializer)?.0
        } else {
            ShardMembershipCommitmentsSeedBinary::deserialize(deserializer)?.0
        }))
    }
}

impl ShardMembershipCommitmentsSeed {
    /// Size in bytes
    pub const SIZE: usize = KEY_LEN;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// BLAKE3 keys of seal key commitments of a farm.
///
/// Derived from the genesis root of the chain and the root of the shard membership commitments
/// tree of the farm, see [`Self::derive()`]. The verifier computes that root from the solution
/// before it recovers the public key of a seal, so it is available without sending anything else.
///
/// The root differs between farms with different shard membership commitments, so do the hash
/// functions of their seal keys. Farms that share the root, such as farms of one operator created
/// with one shard membership commitments seed, share these hash functions too. With keys shared
/// by all farms, one search would target public keys and tree nodes of all farms at once, and a
/// seal key forged for any farm could seal all of its solutions.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct SealKeyHashingKeys {
    /// Public seed of WOTS+C seal keys
    pub mut(self) wots_public_seed: WotsPlusCSealPublicSeed,
    /// Key of the seal key commitments tree, see [`SealKeyCommitmentsMerkleTree`].
    ///
    /// Its context names WOTS+C, so the tree only commits to public keys of WOTS+C seal keys.
    ///
    /// [`SealKeyCommitmentsMerkleTree`]: crate::trees::SealKeyCommitmentsMerkleTree
    pub mut(self) seal_key_commitments_tree_key: [u8; KEY_LEN],
}

impl SealKeyHashingKeys {
    /// Context of [`Self::wots_public_seed`]
    const WOTS_PUBLIC_SEED_CONTEXT: &'static str = "abundance 2026-12-22 WOTS+C public seed";
    /// Context of [`Self::seal_key_commitments_tree_key`]
    const SEAL_KEY_COMMITMENTS_TREE_KEY_CONTEXT: &'static str =
        "abundance 2026-12-22 WOTS+C seal key commitments tree";

    /// Derive keys of the farm with `shard_membership_commitments_root` on the chain with
    /// `genesis_root`
    #[inline]
    pub fn derive(
        genesis_root: &BlockRoot,
        shard_membership_commitments_root: &ShardMembershipCommitmentsRoot,
    ) -> Self {
        let mut key_material = [0; BlockRoot::SIZE + ShardMembershipCommitmentsRoot::SIZE];
        let (genesis_root_bytes, shard_membership_commitments_root_bytes) =
            key_material.split_at_mut(BlockRoot::SIZE);
        genesis_root_bytes.copy_from_slice(genesis_root.as_bytes());
        shard_membership_commitments_root_bytes
            .copy_from_slice(shard_membership_commitments_root.as_bytes());
        let key_material = &key_material;

        Self {
            wots_public_seed: WotsPlusCSealPublicSeed::new(
                single_block_derive_key(Self::WOTS_PUBLIC_SEED_CONTEXT, key_material)
                    .expect("Context and key material fit into a single block each; qed"),
            ),
            seal_key_commitments_tree_key: single_block_derive_key(
                Self::SEAL_KEY_COMMITMENTS_TREE_KEY_CONTEXT,
                key_material,
            )
            .expect("Context and key material fit into a single block each; qed"),
        }
    }
}

// Keys derived from the same key material are distinct only if their contexts are
const {
    let contexts = [
        SealKeyHashingKeys::WOTS_PUBLIC_SEED_CONTEXT.as_bytes(),
        SealKeyHashingKeys::SEAL_KEY_COMMITMENTS_TREE_KEY_CONTEXT.as_bytes(),
    ];

    let mut i = 0;
    while i < contexts.len() {
        let mut j = i + 1;
        while j < contexts.len() {
            assert!(
                contexts[i] != contexts[j],
                "Contexts of seal key hashing keys must be distinct"
            );
            j += 1;
        }
        i += 1;
    }
}

// Fixed keys are hashes of distinct names
const {
    let keys = [
        ShardMembershipCommitmentChain::STEP_KEY,
        FarmCommitmentsRoot::KEY,
        SectorId::KEY,
    ];

    let mut i = 0;
    while i < keys.len() {
        let mut j = i + 1;
        while j < keys.len() {
            assert!(keys[i] != keys[j], "Fixed keys must be distinct");
            j += 1;
        }
        i += 1;
    }
}

/// Shard membership commitment chain of a farm.
///
/// A chain is a BLAKE3 hash chain of [`ShardMembershipCommitment::CHAIN_LENGTH`] values followed by
/// its chain end. Value 0 is the hash of the chain index keyed with the
/// [`ShardMembershipCommitmentsSeed`] of the farm. Every next value is the hash of the chain index,
/// the index of the step (the index of the previous value) and the previous value, keyed with a
/// fixed key. All of them are truncated to [`ShardMembershipCommitment::SIZE`] bytes. The value
/// after the last one is the chain end, which is never revealed as a shard membership commitment
/// and is a leaf of the shard membership commitments tree.
///
/// Values are revealed as shard membership commitments, one per shard rotation and in reverse
/// order: [`ShardRotationIndex::shard_membership_commitment_chain_index()`] is the chain of a
/// rotation and [`ShardRotationIndex::shard_membership_commitment_index()`] is the index of the
/// value of it revealed in that rotation. A revealed value is a preimage of the values revealed
/// before it, so anyone can hash it forward to the chain end, while values to be revealed in future
/// rotations stay private to the farm and the node it trusts. After `NUM_CHAINS * CHAIN_LENGTH`
/// rotations the first chain is used again, revealing the same values once more.
///
/// Hashing the chain index and the step index into every step makes each step a distinct function.
/// Without them every step would be the same function, so a single preimage search would target
/// all values revealed by the farm at once, and two chains reaching the same value would merge from
/// there on. This is the same idea as hash addresses in WOTS+ and SPHINCS+.
///
/// The key of steps is the same for all farms, which reveal values at the same chain index and step
/// index in a shard rotation, so a preimage search targets the values of all farms at once. A
/// preimage only predicts the next shard of one farm, which the search doesn't choose, for one
/// shard rotation, so this costs privacy of the shard assignment, not safety. Per-farm keys would
/// need a per-farm value in every solution, since the root of the shard membership commitments
/// tree is the first per-farm value a verifier computes.
///
/// As an iterator, it yields values in chain order from the current one up to value
/// `CHAIN_LENGTH - 1` and stops right before the chain end, which [`Self::chain_end()`] returns.
#[derive(Clone)]
pub struct ShardMembershipCommitmentChain {
    chain_index: u8,
    /// Index of `next_value` in the chain, the chain end is at `CHAIN_LENGTH`
    next_value_index: u16,
    next_value: ShardMembershipCommitment,
}

impl fmt::Debug for ShardMembershipCommitmentChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The next value is secret in a chain created from the seed, so it is redacted to not end
        // up in logs
        f.debug_struct("ShardMembershipCommitmentChain")
            .field("chain_index", &self.chain_index)
            .field("next_value_index", &self.next_value_index)
            .finish_non_exhaustive()
    }
}

impl Iterator for ShardMembershipCommitmentChain {
    type Item = ShardMembershipCommitment;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.next_value_index == ShardMembershipCommitment::CHAIN_LENGTH {
            return None;
        }

        let value = self.next_value;
        self.step();
        Some(value)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = usize::from(
            ShardMembershipCommitment::CHAIN_LENGTH
                .checked_sub(self.next_value_index)
                .expect("Index of the next value is at most the chain length; qed"),
        );
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for ShardMembershipCommitmentChain {}

impl FusedIterator for ShardMembershipCommitmentChain {}

// SAFETY: `size_hint()` returns the exact number of values left before the chain end
unsafe impl TrustedLen for ShardMembershipCommitmentChain {}

impl ShardMembershipCommitmentChain {
    /// Key of steps
    const STEP_KEY: [u8; KEY_LEN] =
        ab_blake3::const_hash(b"shard-membership-commitment-chain-step");

    /// Chain `chain_index` of the farm with `seed`, starting from value 0
    #[inline]
    pub fn new(seed: &ShardMembershipCommitmentsSeed, chain_index: u8) -> Self {
        let hash = single_block_keyed_hash(seed.as_bytes(), &[chain_index])
            .expect("Less than a single block worth of bytes; qed");

        Self {
            chain_index,
            next_value_index: 0,
            next_value: Self::truncate(&hash),
        }
    }

    /// Rest of the chain, starting from the shard membership commitment revealed at
    /// `shard_rotation_index`
    #[inline]
    pub fn from_revealed(
        shard_membership_commitment: ShardMembershipCommitment,
        shard_rotation_index: ShardRotationIndex,
    ) -> Self {
        Self {
            chain_index: shard_rotation_index.shard_membership_commitment_chain_index(),
            next_value_index: shard_rotation_index.shard_membership_commitment_index(),
            next_value: shard_membership_commitment,
        }
    }

    /// Hashes the remaining steps and returns the chain end, which is never revealed as a shard
    /// membership commitment and is a leaf of the shard membership commitments tree
    #[inline]
    pub fn chain_end(mut self) -> [u8; ShardMembershipCommitment::SIZE] {
        while self.next_value_index < ShardMembershipCommitment::CHAIN_LENGTH {
            self.step();
        }

        *self.next_value.as_bytes()
    }

    /// Replace the next value with the value after it
    #[inline(always)]
    fn step(&mut self) {
        let mut input = [0; size_of::<u8>() + size_of::<u16>() + ShardMembershipCommitment::SIZE];
        input[0] = self.chain_index;
        input[size_of::<u8>()..][..size_of::<u16>()]
            .copy_from_slice(&self.next_value_index.to_le_bytes());
        input[size_of::<u8>() + size_of::<u16>()..].copy_from_slice(self.next_value.as_bytes());

        let hash = single_block_keyed_hash(&Self::STEP_KEY, &input)
            .expect("Less than a single block worth of bytes; qed");

        self.next_value = Self::truncate(&hash);
        self.next_value_index = self
            .next_value_index
            .checked_add(1)
            .expect("Only called before the chain end, whose index is `u16`; qed");
    }

    /// The beginning of a hash, which is the value
    #[inline(always)]
    fn truncate(hash: &[u8; OUT_LEN]) -> ShardMembershipCommitment {
        ShardMembershipCommitment::new(
            *hash
                .first_chunk::<{ ShardMembershipCommitment::SIZE }>()
                .expect("Shorter than the BLAKE3 output; qed"),
        )
    }
}
