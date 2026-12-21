use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealSecretSeed;
use ab_farmer_components::seal_keys::{MemorySealKeysStorage, RealSealKeySubtrees, SealKeys};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use futures::executor::block_on;
use std::hint::black_box;
use std::thread;

pub fn criterion_benchmark(c: &mut Criterion) {
    let secret_seed = &WotsPlusCSealSecretSeed::new([1; _]);
    let identity_hash = &Blake3Hash::new([2; _]);
    let genesis_root = &BlockRoot::default();
    let pre_seal_hash = &Blake3Hash::new([3; _]);

    let storage = MemorySealKeysStorage::default();
    SealKeys::create(&storage).unwrap();
    let (mut seal_keys, seal_keys_worker) = SealKeys::new(
        storage,
        secret_seed,
        identity_hash,
        genesis_root,
        RealSealKeySubtrees::ALL,
    )
    .unwrap();
    // Seal keys are prepared ahead of their use on another thread, like in a farm
    let seal_keys_worker_thread = thread::spawn(move || block_on(seal_keys_worker.run()));

    {
        let mut group = c.benchmark_group("seal-keys");

        group.bench_function("seal", |b| {
            b.iter(|| block_on(seal_keys.seal(black_box(pre_seal_hash))).unwrap());
        });

        // Generates all seal keys, which takes long
        group.sample_size(10);
        group.bench_function("new", |b| {
            b.iter_batched(
                || {
                    let storage = MemorySealKeysStorage::default();
                    SealKeys::create(&storage).unwrap();
                    storage
                },
                |storage| {
                    SealKeys::new(
                        storage,
                        black_box(secret_seed),
                        black_box(identity_hash),
                        black_box(genesis_root),
                        RealSealKeySubtrees::ALL,
                    )
                    .unwrap()
                },
                BatchSize::PerIteration,
            );
        });
    }

    drop(seal_keys);
    seal_keys_worker_thread.join().unwrap().unwrap();
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
