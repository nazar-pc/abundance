use ab_archiving::archiver::Archiver;
use ab_core_primitives::segments::RecordedHistorySegment;
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;

const AMOUNT_OF_DATA: usize = RecordedHistorySegment::SIZE;
const SMALL_BLOCK_SIZE: usize = 500;

fn criterion_benchmark(c: &mut Criterion) {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut input = vec![0u8; AMOUNT_OF_DATA];
    rng.fill_bytes(input.as_mut_slice());
    let erasure_coding = ErasureCoding::new();
    // Not the beacon chain, whose genesis block is followed by padding
    let shard_index = ShardIndex::new(ShardIndex::MAX_SHARD_INDEX).unwrap();
    let archiver = Archiver::new(shard_index, erasure_coding);

    c.bench_function("segment-archiving-whole-segment", |b| {
        b.iter(|| {
            archiver
                .clone()
                .add_block(black_box(input.clone()), black_box(Vec::new()));
        });
    });

    c.bench_function("segment-archiving-small-blocks", |b| {
        b.iter(|| {
            let mut archiver = archiver.clone();
            for chunk in input.chunks(SMALL_BLOCK_SIZE) {
                archiver.add_block(black_box(chunk.to_vec()), black_box(Vec::new()));
            }
        });
    });
}

criterion_group!(benches, criterion_benchmark);
criterion_main!(benches);
