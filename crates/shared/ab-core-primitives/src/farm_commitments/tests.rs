use crate::block::BlockRoot;
use crate::block::header::BlockHeaderSealType;
use crate::farm_commitments::{
    FarmCommitmentsHashingKeys, SealKeyHashingKeys, ShardMembershipCommitmentChain,
    ShardMembershipCommitmentsSeed,
};
use crate::hashes::Blake3Hash;
use crate::solutions::{ShardMembershipCommitment, ShardRotationIndex};
use crate::wots_plus_c_seal::WotsPlusCSealPublicKey;

const SHARD_MEMBERSHIP_COMMITMENTS_SEED: ShardMembershipCommitmentsSeed =
    ShardMembershipCommitmentsSeed::new([1; _]);
const SHARD_MEMBERSHIP_COMMITMENTS_ROOT: [u8; ShardMembershipCommitment::SIZE] = [2; _];
const GENESIS_ROOT: BlockRoot = BlockRoot::new(Blake3Hash::new([6; _]));
const CHAIN_LENGTH: usize = usize::from(ShardMembershipCommitment::CHAIN_LENGTH);

/// Rotation index that reveals value `value_index` of chain `chain_index`
fn shard_rotation_index(chain_index: u8, value_index: u16) -> ShardRotationIndex {
    ShardRotationIndex::from(
        u64::from(chain_index) * u64::from(ShardMembershipCommitment::CHAIN_LENGTH)
            + u64::from(ShardMembershipCommitment::CHAIN_LENGTH - 1 - value_index),
    )
}

#[test]
fn farm_commitments_hashing_keys() {
    let hashing_keys = FarmCommitmentsHashingKeys::derive(&GENESIS_ROOT);

    // Independent derivation of all keys from the genesis root
    let key_material = GENESIS_ROOT.as_bytes();
    assert_eq!(
        hashing_keys.shard_membership_commitment_chain_key,
        ab_blake3::const_derive_key(
            "abundance 2026-12-22 shard membership commitment chain step",
            key_material
        )
    );
    assert_eq!(
        hashing_keys.shard_membership_commitments_tree_key,
        ab_blake3::const_derive_key(
            "abundance 2026-12-22 shard membership commitments tree",
            key_material
        )
    );
    assert_eq!(
        hashing_keys.farm_commitments_root_key,
        ab_blake3::const_derive_key("abundance 2026-12-22 farm commitments root", key_material)
    );

    let keys = |hashing_keys: &FarmCommitmentsHashingKeys| {
        [
            hashing_keys.shard_membership_commitment_chain_key,
            hashing_keys.shard_membership_commitments_tree_key,
            hashing_keys.farm_commitments_root_key,
        ]
    };

    // Keys are different from each other
    let all_keys = keys(&hashing_keys);
    for (index, key) in all_keys.iter().enumerate() {
        for other_key in &all_keys[index + 1..] {
            assert_ne!(key, other_key);
        }
    }

    // And different for different genesis roots
    let other_hashing_keys =
        FarmCommitmentsHashingKeys::derive(&BlockRoot::new(Blake3Hash::new([7; _])));
    for (other_key, key) in keys(&other_hashing_keys).iter().zip(&all_keys) {
        assert_ne!(other_key, key);
    }

    // The farm commitments root is the keyed hash of both roots followed by the seal type byte,
    // which is zero for WOTS+C
    let shard_membership_commitments_root = [3; ShardMembershipCommitment::SIZE];
    let seal_key_commitments_root = [4; WotsPlusCSealPublicKey::SIZE];
    let mut input = [0; ShardMembershipCommitment::SIZE + WotsPlusCSealPublicKey::SIZE + 1];
    input[..ShardMembershipCommitment::SIZE].copy_from_slice(&shard_membership_commitments_root);
    input[ShardMembershipCommitment::SIZE..][..WotsPlusCSealPublicKey::SIZE]
        .copy_from_slice(&seal_key_commitments_root);
    assert_eq!(
        hashing_keys
            .farm_commitments_root(
                &shard_membership_commitments_root,
                &seal_key_commitments_root,
                BlockHeaderSealType::WotsPlusC
            )
            .as_bytes(),
        &ab_blake3::const_keyed_hash(&hashing_keys.farm_commitments_root_key, &input)
    );
}

#[test]
fn seal_key_hashing_keys() {
    let hashing_keys =
        SealKeyHashingKeys::derive(&GENESIS_ROOT, &SHARD_MEMBERSHIP_COMMITMENTS_ROOT);

    // Independent derivation of both keys from the genesis root followed by the shard membership
    // commitments root
    let mut key_material = [0; 48];
    key_material[..32].copy_from_slice(GENESIS_ROOT.as_bytes());
    key_material[32..].copy_from_slice(&SHARD_MEMBERSHIP_COMMITMENTS_ROOT);
    let key_material = &key_material;
    assert_eq!(
        hashing_keys.wots_public_seed.as_bytes(),
        &ab_blake3::const_derive_key("abundance 2026-12-22 WOTS+C public seed", key_material)
    );
    assert_eq!(
        hashing_keys.seal_key_commitments_tree_key,
        ab_blake3::const_derive_key(
            "abundance 2026-12-22 WOTS+C seal key commitments tree",
            key_material
        )
    );
    assert_ne!(
        hashing_keys.wots_public_seed.as_bytes(),
        &hashing_keys.seal_key_commitments_tree_key
    );

    let keys = |hashing_keys: &SealKeyHashingKeys| {
        [
            *hashing_keys.wots_public_seed.as_bytes(),
            hashing_keys.seal_key_commitments_tree_key,
        ]
    };
    let all_keys = keys(&hashing_keys);

    // Different for different farms and genesis roots
    for (other_hashing_keys, description) in [
        (
            SealKeyHashingKeys::derive(&GENESIS_ROOT, &[3; ShardMembershipCommitment::SIZE]),
            "Shard membership commitments root",
        ),
        (
            SealKeyHashingKeys::derive(
                &BlockRoot::new(Blake3Hash::new([7; _])),
                &SHARD_MEMBERSHIP_COMMITMENTS_ROOT,
            ),
            "Genesis root",
        ),
    ] {
        for (other_key, key) in keys(&other_hashing_keys).iter().zip(&all_keys) {
            assert_ne!(other_key, key, "{description}");
        }
    }
}

#[test]
fn shard_membership_commitment_chain_steps() {
    let hashing_keys = &FarmCommitmentsHashingKeys::derive(&GENESIS_ROOT);
    let shard_membership_commitment_chain_key = &hashing_keys.shard_membership_commitment_chain_key;
    let chain_index = 5;

    let mut chain = ShardMembershipCommitmentChain::new(
        hashing_keys,
        &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
        chain_index,
    );
    assert_eq!(chain.len(), CHAIN_LENGTH);

    // Value 0 is derived from the seed, the chain key (which depends on the genesis root) and the
    // chain index
    let value_0 = chain.next().unwrap();
    let mut input = [chain_index; 33];
    input[..32].copy_from_slice(shard_membership_commitment_chain_key);
    assert_eq!(
        value_0.as_bytes(),
        &ab_blake3::const_keyed_hash(SHARD_MEMBERSHIP_COMMITMENTS_SEED.as_bytes(), &input)
            [..ShardMembershipCommitment::SIZE]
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
                &FarmCommitmentsHashingKeys::derive(&BlockRoot::new(Blake3Hash::new([7; _]))),
                &SHARD_MEMBERSHIP_COMMITMENTS_SEED,
                chain_index,
            ),
            "Genesis root",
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
    let hashing_keys = &FarmCommitmentsHashingKeys::derive(&GENESIS_ROOT);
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
