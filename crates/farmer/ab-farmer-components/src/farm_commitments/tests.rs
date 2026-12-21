// Hashing all shard membership commitment chains takes too long under Miri
#![cfg(not(miri))]

use crate::farm_commitments::FarmCommitments;
use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::block::header::BlockHeaderSealType;
use ab_core_primitives::farm_commitments::{
    FarmCommitmentsHashingKeys, ShardMembershipCommitmentChain, ShardMembershipCommitmentsSeed,
};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::solutions::{ShardMembershipCommitment, ShardRotationIndex};
use ab_core_primitives::trees::ShardMembershipCommitmentsMerkleTree;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;

const SHARD_MEMBERSHIP_COMMITMENTS_SEED: ShardMembershipCommitmentsSeed =
    ShardMembershipCommitmentsSeed::new([1; _]);
const IDENTITY_HASH: Blake3Hash = Blake3Hash::new([2; _]);
const GENESIS_ROOT: BlockRoot = BlockRoot::new(Blake3Hash::new([6; _]));
/// Verifiers recover the seal key commitments root from seals, which is tested separately
const SEAL_KEY_COMMITMENTS_ROOT: [u8; WotsPlusCSealPublicKey::SIZE] = [4; _];

#[test]
fn farmer_and_verifier_compute_the_same_farm_commitments_root() {
    let chain_length = u64::from(ShardMembershipCommitment::CHAIN_LENGTH);
    let num_chains = u64::try_from(ShardMembershipCommitment::NUM_CHAINS).unwrap();
    let farm_commitments = FarmCommitments::new(
        &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
        &IDENTITY_HASH,
        &GENESIS_ROOT,
        &SEAL_KEY_COMMITMENTS_ROOT,
    );
    let farm_commitments_root = farm_commitments.farm_commitments_root();

    let hashing_keys = FarmCommitmentsHashingKeys::derive(&IDENTITY_HASH, &GENESIS_ROOT);
    let mut shard_membership_commitments = Vec::new();
    for shard_rotation_index in [
        0,
        1,
        chain_length - 1,
        chain_length,
        chain_length * 7 + 100,
        chain_length * num_chains - 1,
        // Wraps around after all chains are used, revealing the same shard membership
        // commitment again
        chain_length * num_chains,
    ]
    .map(ShardRotationIndex::from)
    {
        let (shard_membership_commitment, proof) =
            farm_commitments.shard_membership_commitment(shard_rotation_index);

        // Verifier side
        let chain_end = ShardMembershipCommitmentChain::from_revealed(
            &hashing_keys,
            shard_membership_commitment,
            shard_rotation_index,
        )
        .chain_end();
        let shard_membership_commitments_root =
            ShardMembershipCommitmentsMerkleTree::root_from_proof(
                &hashing_keys.shard_membership_commitments_tree_key,
                &proof,
                usize::from(shard_rotation_index.shard_membership_commitment_chain_index()),
                chain_end,
            )
            .unwrap();
        assert_eq!(
            hashing_keys.farm_commitments_root(
                &shard_membership_commitments_root,
                &SEAL_KEY_COMMITMENTS_ROOT,
                BlockHeaderSealType::WotsPlusC
            ),
            farm_commitments_root,
            "Shard rotation index {shard_rotation_index}"
        );

        // A shard membership commitment of another rotation doesn't result in the same root
        let other_shard_rotation_index =
            ShardRotationIndex::from(u64::from(shard_rotation_index) + 1);
        let other_chain_end = ShardMembershipCommitmentChain::from_revealed(
            &hashing_keys,
            shard_membership_commitment,
            other_shard_rotation_index,
        )
        .chain_end();
        assert_ne!(
            ShardMembershipCommitmentsMerkleTree::root_from_proof(
                &hashing_keys.shard_membership_commitments_tree_key,
                &proof,
                usize::from(other_shard_rotation_index.shard_membership_commitment_chain_index()),
                other_chain_end,
            )
            .unwrap(),
            shard_membership_commitments_root,
            "Shard rotation index {shard_rotation_index}"
        );

        shard_membership_commitments.push(shard_membership_commitment);
    }

    assert_eq!(
        shard_membership_commitments.first(),
        shard_membership_commitments.last()
    );
    assert_ne!(
        shard_membership_commitments[0],
        shard_membership_commitments[1]
    );

    // A different identity hash, genesis root or seal key commitments root results in a different
    // root
    assert_ne!(
        FarmCommitments::new(
            &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
            &Blake3Hash::new([3; _]),
            &GENESIS_ROOT,
            &SEAL_KEY_COMMITMENTS_ROOT
        )
        .farm_commitments_root(),
        farm_commitments_root
    );
    assert_ne!(
        FarmCommitments::new(
            &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
            &IDENTITY_HASH,
            &BlockRoot::new(Blake3Hash::new([7; _])),
            &SEAL_KEY_COMMITMENTS_ROOT
        )
        .farm_commitments_root(),
        farm_commitments_root
    );
    assert_ne!(
        FarmCommitments::new(
            &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
            &IDENTITY_HASH,
            &GENESIS_ROOT,
            &[5; _]
        )
        .farm_commitments_root(),
        farm_commitments_root
    );
}
