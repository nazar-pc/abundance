use crate::farm_commitments::{
    FarmCommitmentsHashingKeys, ShardMembershipCommitmentChain, ShardMembershipCommitmentsSeed,
};
use crate::hashes::Blake3Hash;
use crate::segments::HistorySize;
use crate::solutions::{ShardMembershipCommitment, ShardRotationIndex};
use core::num::NonZeroU64;

const SHARD_MEMBERSHIP_COMMITMENTS_SEED: ShardMembershipCommitmentsSeed =
    ShardMembershipCommitmentsSeed::new([1; _]);
const PUBLIC_KEY_HASH: Blake3Hash = Blake3Hash::new([2; _]);
const CHAIN_LENGTH: usize = usize::from(ShardMembershipCommitment::CHAIN_LENGTH);

fn history_size(history_size: u64) -> HistorySize {
    HistorySize::new(NonZeroU64::new(history_size).unwrap())
}

/// Rotation index that reveals value `value_index` of chain `chain_index`
fn shard_rotation_index(chain_index: u8, value_index: u16) -> ShardRotationIndex {
    ShardRotationIndex::from(
        u64::from(chain_index) * u64::from(ShardMembershipCommitment::CHAIN_LENGTH)
            + u64::from(ShardMembershipCommitment::CHAIN_LENGTH - 1 - value_index),
    )
}

#[test]
fn farm_commitments_hashing_keys() {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&PUBLIC_KEY_HASH, history_size(1));

    // Independent derivation of all keys
    let mut key_material = [0; 40];
    key_material[..32].copy_from_slice(PUBLIC_KEY_HASH.as_bytes());
    key_material[32..].copy_from_slice(&1u64.to_le_bytes());
    assert_eq!(
        hashing_keys.shard_membership_commitment_chain_key,
        ab_blake3::const_derive_key(
            FarmCommitmentsHashingKeys::SHARD_MEMBERSHIP_COMMITMENT_CHAIN_KEY_CONTEXT,
            &key_material
        )
    );
    assert_eq!(
        hashing_keys.shard_membership_commitments_tree_key,
        ab_blake3::const_derive_key(
            FarmCommitmentsHashingKeys::SHARD_MEMBERSHIP_COMMITMENTS_TREE_KEY_CONTEXT,
            &key_material
        )
    );
    assert_eq!(
        hashing_keys.farm_commitments_root_key,
        ab_blake3::const_derive_key(
            FarmCommitmentsHashingKeys::FARM_COMMITMENTS_ROOT_KEY_CONTEXT,
            &key_material
        )
    );

    // Keys are different from each other
    assert_ne!(
        hashing_keys.shard_membership_commitment_chain_key,
        hashing_keys.shard_membership_commitments_tree_key
    );
    assert_ne!(
        hashing_keys.shard_membership_commitment_chain_key,
        hashing_keys.farm_commitments_root_key
    );
    assert_ne!(
        hashing_keys.shard_membership_commitments_tree_key,
        hashing_keys.farm_commitments_root_key
    );

    // And different for different public key hashes and history sizes
    for other_hashing_keys in [
        FarmCommitmentsHashingKeys::derive(&Blake3Hash::new([3; _]), history_size(1)),
        FarmCommitmentsHashingKeys::derive(&PUBLIC_KEY_HASH, history_size(2)),
    ] {
        assert_ne!(
            other_hashing_keys.shard_membership_commitment_chain_key,
            hashing_keys.shard_membership_commitment_chain_key
        );
        assert_ne!(
            other_hashing_keys.shard_membership_commitments_tree_key,
            hashing_keys.shard_membership_commitments_tree_key
        );
        assert_ne!(
            other_hashing_keys.farm_commitments_root_key,
            hashing_keys.farm_commitments_root_key
        );
    }

    let shard_membership_commitments_root = [3; ShardMembershipCommitment::SIZE];
    assert_eq!(
        hashing_keys
            .farm_commitments_root(&shard_membership_commitments_root)
            .as_bytes(),
        &ab_blake3::const_keyed_hash(
            &hashing_keys.farm_commitments_root_key,
            &shard_membership_commitments_root
        )
    );
}

#[test]
fn shard_membership_commitment_chain_steps() {
    let hashing_keys = &FarmCommitmentsHashingKeys::derive(&PUBLIC_KEY_HASH, history_size(1));
    let shard_membership_commitment_chain_key = &hashing_keys.shard_membership_commitment_chain_key;
    let chain_index = 5;

    let mut chain = ShardMembershipCommitmentChain::new(
        hashing_keys,
        &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
        chain_index,
    );
    assert_eq!(chain.len(), CHAIN_LENGTH);

    // Value 0 is derived from the seed, the history size and the chain index
    let value_0 = chain.next().unwrap();
    assert_eq!(
        value_0.as_bytes(),
        &ab_blake3::const_keyed_hash(
            SHARD_MEMBERSHIP_COMMITMENTS_SEED.as_bytes(),
            &[1, 0, 0, 0, 0, 0, 0, 0, 5]
        )[..ShardMembershipCommitment::SIZE]
    );
    for (mut other_chain, description) in [
        (
            ShardMembershipCommitmentChain::new(
                hashing_keys,
                &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
                chain_index + 1,
            ),
            "Chain index",
        ),
        (
            ShardMembershipCommitmentChain::new(
                &FarmCommitmentsHashingKeys::derive(&PUBLIC_KEY_HASH, history_size(2)),
                &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
                chain_index,
            ),
            "History size",
        ),
        (
            ShardMembershipCommitmentChain::new(
                hashing_keys,
                &ShardMembershipCommitmentsSeed::new([3; _]),
                chain_index,
            ),
            "Seed",
        ),
    ] {
        assert_ne!(other_chain.next(), Some(value_0), "{description}");
    }

    // Value 1 is the first step from value 0
    let mut input = [0; 19];
    input[0] = chain_index;
    input[3..].copy_from_slice(value_0.as_bytes());
    assert_eq!(
        chain.next().unwrap().as_bytes(),
        &ab_blake3::const_keyed_hash(shard_membership_commitment_chain_key, &input)
            [..ShardMembershipCommitment::SIZE]
    );
    assert_eq!(chain.len(), CHAIN_LENGTH - 2);

    // The step after revealed value `0x0102` hashes its index
    let value = ShardMembershipCommitment::new([4; _]);
    let mut chain = ShardMembershipCommitmentChain::from_revealed(
        hashing_keys,
        value,
        shard_rotation_index(chain_index, 0x0102),
    );
    assert_eq!(chain.len(), CHAIN_LENGTH - 0x0102);
    assert_eq!(chain.next(), Some(value));
    let mut input = [0; 19];
    input[0] = chain_index;
    input[1..3].copy_from_slice(&[0x02, 0x01]);
    input[3..].copy_from_slice(value.as_bytes());
    assert_eq!(
        chain.next().unwrap().as_bytes(),
        &ab_blake3::const_keyed_hash(shard_membership_commitment_chain_key, &input)
            [..ShardMembershipCommitment::SIZE]
    );
}

#[test]
fn shard_membership_commitment_chain_end() {
    let hashing_keys = &FarmCommitmentsHashingKeys::derive(&PUBLIC_KEY_HASH, history_size(1));
    let chain_index = 7;
    let new_chain = || {
        ShardMembershipCommitmentChain::new(
            hashing_keys,
            &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
            chain_index,
        )
    };

    // Chains are consumed instead of cloned below, so every value is hashed as few times as
    // possible, which matters under Miri
    let mut chain = new_chain();
    let mut values = [ShardMembershipCommitment::default(); CHAIN_LENGTH];
    for value in &mut values {
        *value = chain.next().unwrap();
    }
    // The iterator stops right before the chain end
    assert_eq!(chain.len(), 0);
    assert_eq!(chain.next(), None);
    let chain_end = chain.chain_end();
    assert_eq!(new_chain().nth(100), Some(values[100]));

    for value_index in [
        ShardMembershipCommitment::CHAIN_LENGTH - 1,
        ShardMembershipCommitment::CHAIN_LENGTH - 2,
        100,
        0,
    ] {
        let mut chain = ShardMembershipCommitmentChain::from_revealed(
            hashing_keys,
            values[usize::from(value_index)],
            shard_rotation_index(chain_index, value_index),
        );
        // The rest of the chain starts from the revealed value
        assert_eq!(
            chain.len(),
            CHAIN_LENGTH - usize::from(value_index),
            "Value index {value_index}"
        );
        assert!(
            chain
                .by_ref()
                .eq(values[usize::from(value_index)..].iter().copied()),
            "Value index {value_index}"
        );
        assert_eq!(chain.chain_end(), chain_end, "Value index {value_index}");
    }

    // Wrong value index or chain index results in a different chain end
    let last_value = values[CHAIN_LENGTH - 1];
    assert_ne!(
        ShardMembershipCommitmentChain::from_revealed(
            hashing_keys,
            last_value,
            shard_rotation_index(chain_index, ShardMembershipCommitment::CHAIN_LENGTH - 2)
        )
        .chain_end(),
        chain_end
    );
    assert_ne!(
        ShardMembershipCommitmentChain::from_revealed(
            hashing_keys,
            last_value,
            shard_rotation_index(chain_index + 1, ShardMembershipCommitment::CHAIN_LENGTH - 1)
        )
        .chain_end(),
        chain_end
    );
}
