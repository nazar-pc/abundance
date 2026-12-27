use ab_aligned_buffer::{OwnedAlignedBuffer, SharedAlignedBuffer};
use ab_archiving::archiver::{Archiver, DeriveProgress, DerivedSegment, SegmentDeriver};
use ab_archiving::objects::{BlockObject, GlobalObject};
use ab_archiving::reconstructor::ReconstructedBlock;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::pieces::SegmentProof;
use ab_core_primitives::segments::SegmentHeader;
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::Rng;
#[cfg(feature = "parallel")]
use rayon::{ThreadPool, ThreadPoolBuilder};

/// Size of a block or block start segment item without block bytes: kind, header size and body
/// size
pub(crate) const BLOCK_ITEM_OVERHEAD: usize = 1 + size_of::<u32>() * 2;
/// Size of a block continuation segment item without block bytes: kind and the number of bytes
pub(crate) const BLOCK_CONTINUATION_ITEM_OVERHEAD: usize = 1 + size_of::<u32>();
/// Size of a parent segment header segment item: kind and segment header
pub(crate) const PARENT_SEGMENT_HEADER_ITEM_SIZE: usize = 1 + size_of::<SegmentHeader>();
/// Size of block headers in tests, smaller than most blocks, such that their bytes are split
/// between the header and the body. Multiple of the alignment of buffers, such that the body is
/// aligned too.
pub(crate) const HEADER_SIZE: usize = 112;

/// Limits the number of threads used by the test that created it, see [`limit_parallelism()`]
#[must_use = "Parallelism is only limited until this is dropped"]
pub(crate) struct ParallelismLimit {
    #[cfg(feature = "parallel")]
    _thread_pool: ThreadPool,
}

/// Limit the number of threads used by the current test, must be called before anything that uses
/// Rayon.
///
/// Many tests run at the same time, and with `cargo nextest` each is a separate process whose
/// default thread pool has a thread for every CPU core, which is slower due to contention and uses
/// more memory.
pub(crate) fn limit_parallelism() -> ParallelismLimit {
    ParallelismLimit {
        // The thread of the test is a part of the thread pool, so everything it calls uses that
        // thread pool rather than the global one
        #[cfg(feature = "parallel")]
        _thread_pool: ThreadPoolBuilder::new()
            .num_threads(4)
            .use_current_thread()
            .build()
            .unwrap(),
    }
}

/// Block filled with random bytes
pub(crate) fn random_block(rng: &mut ChaCha8Rng, size: usize) -> SharedAlignedBuffer {
    let mut block = OwnedAlignedBuffer::zeroed(u32::try_from(size).unwrap());
    rng.fill_bytes(block.as_mut_slice());
    block.into_shared()
}

/// Header and body of a block in tests, whose header is the first [`HEADER_SIZE`] bytes (or less if
/// the block is smaller).
///
/// Both reference the block, blocks are too large to have copies of them in every test.
pub(crate) fn header_and_body(
    block: &SharedAlignedBuffer,
) -> (SharedAlignedBuffer, SharedAlignedBuffer) {
    let header_size = u32::try_from(HEADER_SIZE).unwrap().min(block.len());
    let (header, body) = block.split_at(header_size).unwrap();
    (header, body.try_into_start_align().unwrap())
}

/// [`SegmentDeriver`] that derives all segments of a shard one after another
#[derive(Debug)]
pub(crate) struct TestSegmentDeriver {
    shard_index: ShardIndex,
    erasure_coding: ErasureCoding,
    /// Deriver of the segment that is not complete yet, always present between method calls
    segment_deriver: Option<SegmentDeriver>,
}

impl TestSegmentDeriver {
    pub(crate) fn new(shard_index: ShardIndex, erasure_coding: ErasureCoding) -> Self {
        Self {
            shard_index,
            segment_deriver: Some(SegmentDeriver::new(
                shard_index,
                erasure_coding.clone(),
                SegmentProof::default(),
            )),
            erasure_coding,
        }
    }

    /// Add a block, see [`header_and_body()`], returns segments completed by it
    pub(crate) fn add_block(&mut self, block: &SharedAlignedBuffer) -> Vec<DerivedSegment> {
        let (header, body) = header_and_body(block);
        let mut derived_segments = Vec::new();

        loop {
            let segment_deriver = self.segment_deriver.take().unwrap();
            match segment_deriver
                .add_block(header.clone(), body.clone())
                .unwrap()
            {
                DeriveProgress::NeedMoreBlocks(segment_deriver) => {
                    self.segment_deriver = Some(segment_deriver);
                    return derived_segments;
                }
                DeriveProgress::Complete(derived_segment) => {
                    let segment_header = derived_segment.segment_header;
                    derived_segments.push(derived_segment);
                    self.segment_deriver = Some(SegmentDeriver::with_parent(
                        self.shard_index,
                        self.erasure_coding.clone(),
                        segment_header,
                        SegmentProof::default(),
                    ));

                    // The next segment starts with the rest of the block if it was partially
                    // archived
                    if segment_header
                        .last_archived_block
                        .partial_archived()
                        .is_none()
                    {
                        return derived_segments;
                    }
                }
            }
        }
    }
}

/// Outcome of [`TestArchiver`]
#[derive(Debug)]
pub(crate) struct TestOutcome {
    /// Segments archived after adding the block, derived by [`SegmentDeriver`]
    pub(crate) archived_segments: Vec<DerivedSegment>,
    /// Global objects produced by [`Archiver`]
    pub(crate) global_objects: Vec<GlobalObject>,
}

/// [`Archiver`] that also derives pieces of every archived segment with [`TestSegmentDeriver`] and
/// checks that both produce the same segment headers.
///
/// Each of them has an allocation for the whole archived segment, so use just one of them in tests
/// that don't need both.
#[derive(Debug)]
pub(crate) struct TestArchiver {
    archiver: Archiver,
    segment_deriver: TestSegmentDeriver,
}

impl TestArchiver {
    pub(crate) fn new(shard_index: ShardIndex, erasure_coding: ErasureCoding) -> Self {
        Self {
            archiver: Archiver::new(shard_index, erasure_coding.clone()),
            segment_deriver: TestSegmentDeriver::new(shard_index, erasure_coding),
        }
    }

    /// Add a block to the archiver, see [`header_and_body()`]
    pub(crate) fn add_block(
        &mut self,
        block: &SharedAlignedBuffer,
        block_objects: Vec<BlockObject>,
    ) -> TestOutcome {
        let (header, body) = header_and_body(block);
        let outcome = self
            .archiver
            .add_block(header, body, block_objects)
            .unwrap();
        let archived_segments = self.segment_deriver.add_block(block);

        assert_eq!(
            archived_segments
                .iter()
                .map(|archived_segment| archived_segment.segment_header)
                .collect::<Vec<_>>(),
            outcome.segment_headers
        );

        TestOutcome {
            archived_segments,
            global_objects: outcome.global_objects,
        }
    }
}

/// Compare block numbers and sizes before contents, such that a mismatch doesn't print whole blocks
#[track_caller]
pub(crate) fn assert_blocks(actual: &[ReconstructedBlock], expected: &[(u64, &[u8])]) {
    assert_eq!(
        actual
            .iter()
            .map(|block| (block.number, block.header.len() + block.body.len()))
            .collect::<Vec<_>>(),
        expected
            .iter()
            .map(|(block_number, block)| (
                BlockNumber::from(*block_number),
                u32::try_from(block.len()).unwrap()
            ))
            .collect::<Vec<_>>()
    );
    for (actual_block, (_, expected_block)) in actual.iter().zip(expected) {
        let (header, body) = expected_block.split_at(HEADER_SIZE.min(expected_block.len()));
        assert!(
            actual_block.header.as_slice() == header && actual_block.body.as_slice() == body,
            "Contents of block {} differ",
            actual_block.number
        );
    }
}
