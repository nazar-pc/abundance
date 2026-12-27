use crate::nano_u256::NanoU256;
use crate::shard::{NumShards, ShardIndex, ShardKind};
use crate::solutions::{FarmCommitmentsRoot, ShardMembershipCommitment, ShardMembershipEntropy};
use cast_as::CastFrom;
use core::array;
use core::num::NonZeroU16;

fn num_shards(intermediate_shards: u16, leaf_shards_per_intermediate_shard: u16) -> NumShards {
    NumShards::new(
        NonZeroU16::new(intermediate_shards).unwrap(),
        NonZeroU16::new(leaf_shards_per_intermediate_shard).unwrap(),
    )
    .unwrap()
}

fn leaf_shard_index(intermediate_shard: u32, position: u32) -> ShardIndex {
    ShardIndex::new(intermediate_shard | (position << 10)).unwrap()
}

#[test]
fn iter_leaf_shards() {
    assert_eq!(
        num_shards(1, 1).iter_leaf_shards().collect::<Vec<_>>(),
        [leaf_shard_index(1, 1)]
    );
    assert_eq!(
        num_shards(2, 3).iter_leaf_shards().collect::<Vec<_>>(),
        [
            leaf_shard_index(1, 1),
            leaf_shard_index(1, 2),
            leaf_shard_index(1, 3),
            leaf_shard_index(2, 1),
            leaf_shard_index(2, 2),
            leaf_shard_index(2, 3),
        ]
    );

    // The last leaf shards of the largest intermediate shard and the largest number of leaf shards
    for (num_shards, last_leaf_shard_index) in [
        (num_shards(1023, 1), leaf_shard_index(1023, 1)),
        (num_shards(1, 1023), leaf_shard_index(1, 1023)),
    ] {
        let leaf_shards = num_shards.iter_leaf_shards().collect::<Vec<_>>();
        assert_eq!(
            leaf_shards.len(),
            usize::cast_from(num_shards.leaf_shards().get())
        );
        assert!(
            leaf_shards
                .iter()
                .all(|shard_index| shard_index.shard_kind() == Some(ShardKind::LeafShard))
        );
        assert_eq!(leaf_shards.last(), Some(&last_leaf_shard_index));
    }
}

#[test]
fn derive_shard_index() {
    // With a single leaf shard it is always that shard
    assert_eq!(
        num_shards(1, 1).derive_shard_index(
            &FarmCommitmentsRoot::default(),
            &ShardMembershipCommitment::default(),
            &ShardMembershipEntropy::default(),
        ),
        leaf_shard_index(1, 1)
    );

    let num_shards = num_shards(2, 3);
    let farm_commitments_root = FarmCommitmentsRoot::new([1; _]);
    let shard_membership_entropy = ShardMembershipEntropy::new([2; _]);

    let derive_shard_indices =
        |farm_commitments_root: &FarmCommitmentsRoot,
         shard_membership_entropy: &ShardMembershipEntropy| {
            array::from_fn::<_, 16, _>(|shard_membership_commitment| {
                let shard_membership_commitment = ShardMembershipCommitment::new(
                    [u8::try_from(shard_membership_commitment).unwrap(); _],
                );
                let shard_index = num_shards.derive_shard_index(
                    farm_commitments_root,
                    &shard_membership_commitment,
                    shard_membership_entropy,
                );

                // Independent derivation
                let mut input = [0; 32];
                input[..16].copy_from_slice(shard_membership_commitment.as_bytes());
                input[16..].copy_from_slice(shard_membership_entropy.as_bytes());
                let hash = ab_blake3::const_keyed_hash(farm_commitments_root.as_bytes(), &input);
                let shard_index_offset =
                    NanoU256::from_le_bytes(hash) % u64::from(num_shards.leaf_shards().get());
                assert_eq!(
                    Some(shard_index),
                    num_shards
                        .iter_leaf_shards()
                        .nth(usize::try_from(shard_index_offset).unwrap()),
                    "{shard_membership_commitment:?}"
                );

                shard_index
            })
        };

    let shard_indices = derive_shard_indices(&farm_commitments_root, &shard_membership_entropy);
    // Different shard membership commitments result in different shards
    assert!(
        shard_indices
            .iter()
            .any(|shard_index| *shard_index != shard_indices[0])
    );
    // And so do different shard membership entropy and farm commitments root
    assert_ne!(
        derive_shard_indices(&farm_commitments_root, &ShardMembershipEntropy::new([3; _])),
        shard_indices
    );
    assert_ne!(
        derive_shard_indices(&FarmCommitmentsRoot::new([3; _]), &shard_membership_entropy),
        shard_indices
    );
}

#[test]
fn numbers_of_shards_fit_into_shard_indices() {
    let new = |intermediate_shards, leaf_shards_per_intermediate_shard| {
        NumShards::new(
            NonZeroU16::new(intermediate_shards).unwrap(),
            NonZeroU16::new(leaf_shards_per_intermediate_shard).unwrap(),
        )
    };

    let num_shards = new(1023, 1023).unwrap();
    assert!(num_shards.leaf_shards() < ShardIndex::MAX_SHARDS);
    assert_eq!(new(1024, 1), None);
    assert_eq!(new(1, 1024), None);
    assert_eq!(new(1, u16::MAX), None);
}
