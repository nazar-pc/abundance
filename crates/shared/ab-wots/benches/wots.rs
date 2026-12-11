#![expect(incomplete_features, reason = "generic_const_*")]
#![feature(
    gca_const_items,
    gca_macroless_args,
    gca_min_const_items,
    generic_const_items,
    min_adt_const_params
)]

#[path = "../examples/blake3/hasher.rs"]
mod blake3_hasher;

use crate::blake3_hasher::Blake3Hasher;
#[cfg(any(feature = "sha2", feature = "shake"))]
use ab_wots::fips205::KeyAddress;
#[cfg(feature = "sha2")]
use ab_wots::sha2::Sha2Hasher;
#[cfg(feature = "shake")]
use ab_wots::shake::ShakeHasher;
use ab_wots::wots_plus::WotsPlus;
use ab_wots::wots_plus_c::{
    HASH_LEN, MIN_RANDOMIZER_BYTES, WotsCHasher, WotsPlusC, WotsPlusCParams,
};
use ab_wots::{HashLen, Winternitz, WotsHasher};
use criterion::measurement::WallTime;
use criterion::{BenchmarkGroup, Criterion, Throughput, criterion_group, criterion_main};
use std::hint::black_box;

/// Number of keys and messages that every benchmark processes, all at once in batch verification
const BATCH: usize = 16;
/// Parameters of SPHINCS+C-128f
const SPHINCS_C_128F: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W16);
/// Parameters of SPHINCS+C-128s
const SPHINCS_C_128S: WotsPlusCParams = WotsPlusCParams::new(HashLen::N16, Winternitz::W128);

fn criterion_benchmark(c: &mut Criterion) {
    // The compiler can't prove lack of panics in `blake3::Hasher` used by the BLAKE3 hasher and in
    // Keccak of the `shake` crate on some platforms
    if cfg!(feature = "no-panic") {
        return;
    }

    wots_plus_group::<{ HashLen::N16 }, { Winternitz::W16 }>(c);
    wots_plus_c_group::<SPHINCS_C_128F>(c, "sphincs-plus-c-128f");
    wots_plus_c_group::<SPHINCS_C_128S>(c, "sphincs-plus-c-128s");
}

/// Group of WOTS+ benchmarks with all available hashers
fn wots_plus_group<const N: HashLen, const W: Winternitz>(c: &mut Criterion) {
    let mut group = c.benchmark_group(format!("wots-plus/n{}/w{}", u8::from(N), u16::from(W)));
    group.throughput(Throughput::Elements(u64::try_from(BATCH).unwrap()));

    #[cfg(feature = "sha2")]
    wots_plus::<N, W, _>(
        &mut group,
        "sha2",
        Sha2Hasher::new(&[1; _]),
        &[2; _],
        &fips205_keys(),
    );
    #[cfg(feature = "shake")]
    wots_plus::<N, W, _>(
        &mut group,
        "shake",
        ShakeHasher::new(&[1; _]),
        &[2; _],
        &fips205_keys(),
    );
    // Randomizers are only used by WOTS+C
    wots_plus::<N, W, _>(
        &mut group,
        "blake3",
        Blake3Hasher::<_, 0>::new(&[1; _]),
        &[2; _],
        &blake3_keys(),
    );
}

/// Group of WOTS+C benchmarks with all available hashers
fn wots_plus_c_group<const PARAMS: WotsPlusCParams>(c: &mut Criterion, params_name: &str) {
    let mut group = c.benchmark_group(format!("wots-plus-c/{params_name}"));
    group.throughput(Throughput::Elements(u64::try_from(BATCH).unwrap()));

    #[cfg(feature = "shake")]
    wots_plus_c::<PARAMS, _, _>(
        &mut group,
        "shake",
        ShakeHasher::new(&[1; _]),
        &[2; _],
        &fips205_keys(),
    );
    wots_plus_c::<PARAMS, _, _>(
        &mut group,
        "blake3",
        Blake3Hasher::<_, { MIN_RANDOMIZER_BYTES::<PARAMS> }>::new(&[1; _]),
        &[2; _],
        &blake3_keys(),
    );
}

/// Pseudorandom message `index`, whose digits are spread like those of a message hash
fn message<const LEN: usize>(index: usize) -> [u8; LEN] {
    let mut state = u64::try_from(index).unwrap();
    core::array::from_fn(|_| {
        // SplitMix64
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)).to_le_bytes()[0]
    })
}

/// Addresses of keys of FIPS 205
#[cfg(any(feature = "sha2", feature = "shake"))]
fn fips205_keys() -> [KeyAddress; BATCH] {
    core::array::from_fn(|key_pair| KeyAddress {
        layer: 1,
        tree: 2,
        key_pair: u32::try_from(key_pair).unwrap(),
    })
}

/// Addresses of keys of the BLAKE3 hasher
fn blake3_keys() -> [blake3_hasher::KeyAddress; BATCH] {
    core::array::from_fn(|key| u64::try_from(key).unwrap())
}

fn wots_plus<const N: HashLen, const W: Winternitz, Hasher>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    hasher_name: &str,
    hasher: Hasher,
    secret_seed: &Hasher::SecretSeed,
    keys: &[Hasher::KeyAddress; BATCH],
) where
    Hasher: WotsHasher<N>,
{
    let wots = WotsPlus::<N, W, _>::new(hasher);
    let messages = core::array::from_fn::<_, BATCH, _>(message);

    group.bench_function(format!("{hasher_name}/public-key"), |b| {
        b.iter(|| {
            for key in keys {
                black_box(wots.public_key(black_box(secret_seed), black_box(key)));
            }
        });
    });
    group.bench_function(format!("{hasher_name}/sign"), |b| {
        b.iter(|| {
            for (key, message) in keys.iter().zip(&messages) {
                black_box(wots.sign(black_box(secret_seed), black_box(key), black_box(message)));
            }
        });
    });

    let public_keys = keys.each_ref().map(|key| wots.public_key(secret_seed, key));
    let signatures = core::array::from_fn::<_, BATCH, _>(|index| {
        wots.sign(secret_seed, &keys[index], &messages[index])
    });
    group.bench_function(format!("{hasher_name}/verify"), |b| {
        b.iter(|| {
            for (((public_key, key), message), signature) in
                public_keys.iter().zip(keys).zip(&messages).zip(&signatures)
            {
                black_box(wots.verify(
                    black_box(public_key),
                    black_box(key),
                    black_box(message),
                    black_box(signature),
                ));
            }
        });
    });

    let batch = core::array::from_fn::<_, BATCH, _>(|index| {
        (&keys[index], &messages[index], &signatures[index])
    });
    group.bench_function(format!("{hasher_name}/verify-batch"), |b| {
        b.iter(|| black_box(wots.public_keys_from_signatures(black_box(&batch))));
    });
}

fn wots_plus_c<const PARAMS: WotsPlusCParams, const MESSAGE_BYTES: usize, Hasher>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    hasher_name: &str,
    hasher: Hasher,
    secret_seed: &Hasher::SecretSeed,
    keys: &[Hasher::KeyAddress; BATCH],
) where
    Hasher: WotsCHasher<{ HASH_LEN::<PARAMS> }, Message = [u8; MESSAGE_BYTES]>,
{
    let wots = WotsPlusC::<PARAMS, _>::new(hasher);
    let messages = core::array::from_fn::<_, BATCH, _>(message);

    group.bench_function(format!("{hasher_name}/public-key"), |b| {
        b.iter(|| {
            for key in keys {
                black_box(wots.public_key(black_box(secret_seed), black_box(key)));
            }
        });
    });
    group.bench_function(format!("{hasher_name}/sign"), |b| {
        b.iter(|| {
            for (key, message) in keys.iter().zip(&messages) {
                black_box(wots.sign(
                    black_box(secret_seed),
                    black_box(key),
                    black_box(message),
                    u32::MAX,
                ));
            }
        });
    });

    let public_keys = keys.each_ref().map(|key| wots.public_key(secret_seed, key));
    let signatures = core::array::from_fn::<_, BATCH, _>(|index| {
        wots.sign(secret_seed, &keys[index], &messages[index], u32::MAX)
            .unwrap()
    });
    group.bench_function(format!("{hasher_name}/verify"), |b| {
        b.iter(|| {
            for (((public_key, key), message), signature) in
                public_keys.iter().zip(keys).zip(&messages).zip(&signatures)
            {
                black_box(wots.verify(
                    black_box(public_key),
                    black_box(key),
                    black_box(message),
                    black_box(signature),
                ));
            }
        });
    });

    let batch = core::array::from_fn::<_, BATCH, _>(|index| {
        (&keys[index], &messages[index], &signatures[index])
    });
    group.bench_function(format!("{hasher_name}/verify-batch"), |b| {
        b.iter(|| black_box(wots.public_keys_from_signatures(black_box(&batch))));
    });
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
