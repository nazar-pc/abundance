//! Farm commitments of a farm

#[cfg(test)]
mod tests;

use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::block::header::BlockHeaderSealType;
use ab_core_primitives::farm_commitments::{
    FarmCommitmentsHashingKeys, SealKeyHashingKeys, ShardMembershipCommitmentChain,
    ShardMembershipCommitmentsSeed,
};
use ab_core_primitives::solutions::{
    FarmCommitmentsRoot, ShardMembershipCommitment, ShardMembershipCommitmentProof,
    ShardRotationIndex,
};
use ab_core_primitives::trees::ShardMembershipCommitmentsMerkleTree;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;

/// Shard membership commitments of a farm.
///
/// Holds the ends of all shard membership commitment chains, shard membership commitments
/// themselves are computed on demand from the seed. Its root identifies the farm, and keys of seal
/// key commitments are derived from it, see [`Self::seal_key_hashing_keys()`], so seal keys are
/// generated after it.
#[derive(Debug)]
pub struct ShardMembershipCommitments {
    seed: ShardMembershipCommitmentsSeed,
    genesis_root: BlockRoot,
    hashing_keys: FarmCommitmentsHashingKeys,
    chain_ends: [[u8; ShardMembershipCommitment::SIZE]; ShardMembershipCommitment::NUM_CHAINS],
    root: [u8; ShardMembershipCommitment::SIZE],
}

impl ShardMembershipCommitments {
    /// Create shard membership commitments of the farm with `seed` on the chain with
    /// `genesis_root`.
    ///
    /// Hashes all shard membership commitment chains, which is expensive.
    pub fn new(seed: &ShardMembershipCommitmentsSeed, genesis_root: &BlockRoot) -> Self {
        let hashing_keys = FarmCommitmentsHashingKeys::derive(genesis_root);

        let mut chain_ends =
            [[0; ShardMembershipCommitment::SIZE]; ShardMembershipCommitment::NUM_CHAINS];
        for (chain_index, chain_end) in (0..=u8::MAX).zip(&mut chain_ends) {
            *chain_end =
                ShardMembershipCommitmentChain::new(&hashing_keys, seed, chain_index).chain_end();
        }

        let root = ShardMembershipCommitmentsMerkleTree::compute_root_only(
            &hashing_keys.shard_membership_commitments_tree_key,
            &chain_ends,
        );

        Self {
            seed: *seed,
            genesis_root: *genesis_root,
            hashing_keys,
            chain_ends,
            root,
        }
    }

    /// Root of the shard membership commitments tree, which identifies the farm
    pub fn root(&self) -> [u8; ShardMembershipCommitment::SIZE] {
        self.root
    }

    /// Keys of seal key commitments of the farm
    pub fn seal_key_hashing_keys(&self) -> SealKeyHashingKeys {
        SealKeyHashingKeys::derive(&self.genesis_root, &self.root)
    }

    /// Shard membership commitment revealed in `shard_rotation_index` and its proof.
    ///
    /// Hashes the shard membership commitment chain from value 0 up to the revealed value.
    pub fn shard_membership_commitment(
        &self,
        shard_rotation_index: ShardRotationIndex,
    ) -> (ShardMembershipCommitment, ShardMembershipCommitmentProof) {
        let chain_index = shard_rotation_index.shard_membership_commitment_chain_index();

        let shard_membership_commitment =
            ShardMembershipCommitmentChain::new(&self.hashing_keys, &self.seed, chain_index)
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

/// Farm commitments of a farm.
///
/// Shard membership commitments together with the root of seal key commitments, which are kept
/// separately, see [`SealKeys`].
///
/// [`SealKeys`]: crate::seal_keys::SealKeys
#[derive(Debug)]
pub struct FarmCommitments {
    shard_membership_commitments: ShardMembershipCommitments,
    farm_commitments_root: FarmCommitmentsRoot,
}

impl FarmCommitments {
    /// Create farm commitments from `shard_membership_commitments` and WOTS+C seal keys with
    /// `seal_key_commitments_root`
    pub fn new(
        shard_membership_commitments: ShardMembershipCommitments,
        seal_key_commitments_root: &[u8; WotsPlusCSealPublicKey::SIZE],
    ) -> Self {
        let farm_commitments_root = shard_membership_commitments
            .hashing_keys
            .farm_commitments_root(
                &shard_membership_commitments.root,
                seal_key_commitments_root,
                BlockHeaderSealType::WotsPlusC,
            );

        Self {
            shard_membership_commitments,
            farm_commitments_root,
        }
    }

    /// Farm commitments root, which all sectors of the farm are bound to
    pub fn farm_commitments_root(&self) -> FarmCommitmentsRoot {
        self.farm_commitments_root
    }

    /// Root of the shard membership commitments tree, which identifies the farm
    pub fn shard_membership_commitments_root(&self) -> [u8; ShardMembershipCommitment::SIZE] {
        self.shard_membership_commitments.root
    }

    /// Shard membership commitment revealed in `shard_rotation_index` and its proof, see
    /// [`ShardMembershipCommitments::shard_membership_commitment()`]
    pub fn shard_membership_commitment(
        &self,
        shard_rotation_index: ShardRotationIndex,
    ) -> (ShardMembershipCommitment, ShardMembershipCommitmentProof) {
        self.shard_membership_commitments
            .shard_membership_commitment(shard_rotation_index)
    }
}
