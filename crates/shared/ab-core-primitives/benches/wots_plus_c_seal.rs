use ab_blake3::single_block_hash;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicSeed, WotsPlusCSealSecretSeed,
};
use cast_as::CastFrom;
use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;

/// Number of keys and messages that every benchmark processes.
///
/// Signing time depends on the message, and verification time depends on the smallest digit of
/// the signature's message digest as well: the 16 chains of a key fill 16 lanes, so batches of
/// chain steps last until the longest remaining chain is done. The figures assume 16-wide SIMD.
const BATCH: usize = 16;

fn criterion_benchmark(c: &mut Criterion) {
    let public_seed = WotsPlusCSealPublicSeed::new([1; _]);
    let secret_seed = WotsPlusCSealSecretSeed::new([2; _]);
    let keys = core::array::from_fn::<_, BATCH, _>(|index| {
        WotsPlusCSealKeyIndex::new(u32::try_from(index).unwrap()).unwrap()
    });
    let messages =
        keys.map(|key| Blake3Hash::new(single_block_hash(&u32::from(key).to_le_bytes()).unwrap()));

    let mut group = c.benchmark_group("wots-plus-c-seal");
    group.throughput(Throughput::Elements(u64::cast_from(BATCH)));

    group.bench_function("public-key", |b| {
        b.iter(|| {
            for &key in &keys {
                black_box(secret_seed.public_key(black_box(&public_seed), black_box(key)));
            }
        });
    });
    group.bench_function("sign", |b| {
        b.iter(|| {
            for (&key, message) in keys.iter().zip(&messages) {
                black_box(secret_seed.sign(
                    black_box(&public_seed),
                    black_box(key),
                    black_box(message),
                ));
            }
        });
    });

    let signatures = core::array::from_fn::<_, BATCH, _>(|index| {
        secret_seed
            .sign(&public_seed, keys[index], &messages[index])
            .unwrap()
    });
    group.bench_function("verify", |b| {
        b.iter(|| {
            for ((&key, message), signature) in keys.iter().zip(&messages).zip(&signatures) {
                black_box(signature.public_key(
                    black_box(&public_seed),
                    black_box(key),
                    black_box(message),
                ));
            }
        });
    });
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
