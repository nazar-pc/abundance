//! Farm commitments of a farm for each history size it plots at

#[cfg(test)]
mod tests;

use ab_core_primitives::farm_commitments::{
    FarmCommitmentsHashingKeys, ShardMembershipCommitmentChain, ShardMembershipCommitmentsSeed,
};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::solutions::{
    ShardCommitmentHash, ShardMembershipCommitment, ShardMembershipCommitmentProof,
    ShardRotationIndex,
};
use ab_core_primitives::trees::ShardMembershipCommitmentsMerkleTree;
use parking_lot::RwLock;
use schnellru::{ByLength, LruMap};
use triomphe::Arc;

const FARM_COMMITMENTS_CACHE_SIZE: ByLength = ByLength::new(32);

/// Farm commitments of a farm for one history size.
///
/// Holds the ends of all shard membership commitment chains, shard membership commitments
/// themselves are computed on demand from the seed.
#[derive(Debug)]
pub struct FarmCommitments {
    shard_membership_commitments_seed: ShardMembershipCommitmentsSeed,
    hashing_keys: FarmCommitmentsHashingKeys,
    chain_ends: [[u8; ShardMembershipCommitment::SIZE]; ShardMembershipCommitment::NUM_CHAINS],
    farm_commitments_root: ShardCommitmentHash,
}

impl FarmCommitments {
    /// Create farm commitments of the farm with `shard_membership_commitments_seed` and
    /// `public_key_hash` for `history_size`.
    ///
    /// Hashes all shard membership commitment chains, which is expensive.
    pub fn new(
        shard_membership_commitments_seed: &ShardMembershipCommitmentsSeed,
        public_key_hash: &Blake3Hash,
        history_size: HistorySize,
    ) -> Self {
        let hashing_keys = FarmCommitmentsHashingKeys::derive(public_key_hash, history_size);

        let mut chain_ends =
            [[0; ShardMembershipCommitment::SIZE]; ShardMembershipCommitment::NUM_CHAINS];
        for (chain_index, chain_end) in (0..=u8::MAX).zip(&mut chain_ends) {
            *chain_end = ShardMembershipCommitmentChain::new(
                &hashing_keys,
                shard_membership_commitments_seed,
                chain_index,
            )
            .chain_end();
        }

        let shard_membership_commitments_root =
            ShardMembershipCommitmentsMerkleTree::compute_root_only(
                &hashing_keys.shard_membership_commitments_tree_key,
                &chain_ends,
            );
        let farm_commitments_root =
            hashing_keys.farm_commitments_root(&shard_membership_commitments_root);

        Self {
            shard_membership_commitments_seed: *shard_membership_commitments_seed,
            hashing_keys,
            chain_ends,
            farm_commitments_root,
        }
    }

    /// Farm commitments root, which sectors plotted at this history size are bound to
    pub fn farm_commitments_root(&self) -> ShardCommitmentHash {
        self.farm_commitments_root
    }

    /// Shard membership commitment revealed in `shard_rotation_index` and its proof.
    ///
    /// Hashes the shard membership commitment chain from value 0 up to the revealed value.
    pub fn shard_membership_commitment(
        &self,
        shard_rotation_index: ShardRotationIndex,
    ) -> (ShardMembershipCommitment, ShardMembershipCommitmentProof) {
        let chain_index = shard_rotation_index.shard_membership_commitment_chain_index();

        let shard_membership_commitment = ShardMembershipCommitmentChain::new(
            &self.hashing_keys,
            &self.shard_membership_commitments_seed,
            chain_index,
        )
        .nth(usize::from(
            shard_rotation_index.shard_membership_commitment_index(),
        ))
        .expect("Value index is below the chain length; qed");

        let proof = ShardMembershipCommitmentsMerkleTree::new(
            &self.hashing_keys.shard_membership_commitments_tree_key,
            &self.chain_ends,
        )
        .all_proofs()
        .nth(usize::from(chain_index))
        .expect("Chain index is below the number of chains, which is the number of leaves; qed");

        (
            shard_membership_commitment,
            ShardMembershipCommitmentProof::from(proof),
        )
    }
}

#[derive(Debug)]
struct Inner {
    shard_membership_commitments_seed: ShardMembershipCommitmentsSeed,
    public_key_hash: Blake3Hash,
    lru: LruMap<HistorySize, Arc<FarmCommitments>, ByLength>,
}

/// Cache of farm commitments of a farm by history size to avoid recomputing them repeatedly
#[derive(Debug, Clone)]
pub struct FarmCommitmentsCache {
    inner: Arc<RwLock<Inner>>,
}

impl FarmCommitmentsCache {
    /// Create a new instance for the farm with `shard_membership_commitments_seed` and
    /// `public_key_hash`
    pub fn new(
        shard_membership_commitments_seed: ShardMembershipCommitmentsSeed,
        public_key_hash: Blake3Hash,
    ) -> Self {
        Self {
            inner: Arc::new(RwLock::new(Inner {
                shard_membership_commitments_seed,
                public_key_hash,
                lru: LruMap::new(FARM_COMMITMENTS_CACHE_SIZE),
            })),
        }
    }

    /// Get farm commitments for `history_size`.
    ///
    /// Farm commitments are created unless already cached, see [`FarmCommitments::new()`].
    pub fn get(&self, history_size: HistorySize) -> Arc<FarmCommitments> {
        if let Some(farm_commitments) = self.inner.read().lru.peek(&history_size) {
            return Arc::clone(farm_commitments);
        }

        let inner = &mut *self.inner.write();
        // NOTE: See https://github.com/koute/schnellru/issues/7 for an explanation of the
        // `Option` return type
        let farm_commitments = inner
            .lru
            .get_or_insert(history_size, || {
                Arc::new(FarmCommitments::new(
                    &inner.shard_membership_commitments_seed,
                    &inner.public_key_hash,
                    history_size,
                ))
            })
            .expect("Not limited by memory; qed");
        Arc::clone(farm_commitments)
    }
}
