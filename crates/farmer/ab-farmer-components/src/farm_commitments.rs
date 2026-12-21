//! Farm commitments of a farm

#[cfg(test)]
mod tests;

use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::block::header::BlockHeaderSealType;
use ab_core_primitives::farm_commitments::{
    FarmCommitmentsHashingKeys, ShardMembershipCommitmentChain, ShardMembershipCommitmentsSeed,
};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::solutions::{
    FarmCommitmentsRoot, ShardMembershipCommitment, ShardMembershipCommitmentProof,
    ShardRotationIndex,
};
use ab_core_primitives::trees::ShardMembershipCommitmentsMerkleTree;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;

/// Farm commitments of a farm.
///
/// Holds the ends of all shard membership commitment chains, shard membership commitments
/// themselves are computed on demand from the seed. Seal key commitments are kept separately, see
/// [`SealKeys`], only their root is committed to here.
///
/// [`SealKeys`]: crate::seal_keys::SealKeys
#[derive(Debug)]
pub struct FarmCommitments {
    shard_membership_commitments_seed: ShardMembershipCommitmentsSeed,
    hashing_keys: FarmCommitmentsHashingKeys,
    chain_ends: [[u8; ShardMembershipCommitment::SIZE]; ShardMembershipCommitment::NUM_CHAINS],
    farm_commitments_root: FarmCommitmentsRoot,
}

impl FarmCommitments {
    /// Create farm commitments of the farm with `shard_membership_commitments_seed`,
    /// `identity_hash` and WOTS+C seal keys with `seal_key_commitments_root` on the chain with
    /// `genesis_root`.
    ///
    /// Hashes all shard membership commitment chains, which is expensive.
    pub fn new(
        shard_membership_commitments_seed: &ShardMembershipCommitmentsSeed,
        identity_hash: &Blake3Hash,
        genesis_root: &BlockRoot,
        seal_key_commitments_root: &[u8; WotsPlusCSealPublicKey::SIZE],
    ) -> Self {
        let hashing_keys = FarmCommitmentsHashingKeys::derive(identity_hash, genesis_root);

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
        let farm_commitments_root = hashing_keys.farm_commitments_root(
            &shard_membership_commitments_root,
            seal_key_commitments_root,
            BlockHeaderSealType::WotsPlusC,
        );

        Self {
            shard_membership_commitments_seed: *shard_membership_commitments_seed,
            hashing_keys,
            chain_ends,
            farm_commitments_root,
        }
    }

    /// Farm commitments root, which all sectors of the farm are bound to
    pub fn farm_commitments_root(&self) -> FarmCommitmentsRoot {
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
