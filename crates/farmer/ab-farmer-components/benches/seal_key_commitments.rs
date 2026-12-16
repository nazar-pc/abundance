use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::wots_plus_c_seal::{WotsPlusCSealKeyIndex, WotsPlusCSealSecretSeed};
use ab_farmer_components::seal_key_commitments::SealKeyCommitments;
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

pub fn criterion_benchmark(c: &mut Criterion) {
    let secret_seed = &WotsPlusCSealSecretSeed::new([1; _]);
    let identity_hash = &Blake3Hash::new([2; _]);

    let seal_key_commitments = SealKeyCommitments::new(secret_seed, identity_hash);
    let key_index = WotsPlusCSealKeyIndex::default();
    let prepared_subtree = seal_key_commitments.prepare_subtree(key_index).unwrap();
    let pre_seal_hash = &Blake3Hash::new([3; _]);

    {
        let mut group = c.benchmark_group("seal-key-commitments");

        group.bench_function("prepare-subtree", |b| {
            b.iter(|| seal_key_commitments.prepare_subtree(black_box(key_index)));
        });

        group.bench_function("seal", |b| {
            b.iter(|| {
                seal_key_commitments.seal(
                    prepared_subtree.prepare(black_box(key_index)).unwrap(),
                    black_box(pre_seal_hash),
                )
            });
        });

        // Generates all seal keys, which takes long
        group.sample_size(10);
        group.bench_function("new", |b| {
            b.iter(|| SealKeyCommitments::new(black_box(secret_seed), black_box(identity_hash)));
        });
    }
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
