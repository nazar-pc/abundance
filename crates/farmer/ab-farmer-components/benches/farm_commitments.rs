use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::solutions::ShardRotationIndex;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_farmer_components::farm_commitments::FarmCommitments;
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

pub fn criterion_benchmark(c: &mut Criterion) {
    let shard_membership_commitments_seed = &ShardMembershipCommitmentsSeed::new([1; _]);
    let identity_hash = &Blake3Hash::new([2; _]);
    let genesis_root = &BlockRoot::default();
    let seal_key_commitments_root = &[3; WotsPlusCSealPublicKey::SIZE];

    let mut group = c.benchmark_group("farm-commitments");

    group.bench_function("new", |b| {
        b.iter(|| {
            FarmCommitments::new(
                black_box(shard_membership_commitments_seed),
                black_box(identity_hash),
                black_box(genesis_root),
                black_box(seal_key_commitments_root),
            )
        });
    });

    let farm_commitments = FarmCommitments::new(
        shard_membership_commitments_seed,
        identity_hash,
        genesis_root,
        seal_key_commitments_root,
    );
    // Rotation 0 reveals the last value of the chain, which takes the most hashing
    group.bench_function("shard-membership-commitment/rotation-0", |b| {
        b.iter(|| {
            farm_commitments.shard_membership_commitment(black_box(ShardRotationIndex::ZERO))
        });
    });

    group.finish();
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
