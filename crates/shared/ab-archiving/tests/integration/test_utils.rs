use ab_aligned_buffer::SharedAlignedBuffer;
use ab_archiving::archiver::{
    Archiver, ArchiverInstantiationError, DeriveProgress, DerivedSegment, SegmentDeriver,
};
use ab_archiving::objects::{BlockObject, GlobalObject};
use ab_archiving::reconstructor::ReconstructedBlock;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::pieces::SegmentProof;
use ab_core_primitives::segments::SegmentHeader;
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;

/// Size of a block or block start segment item without block bytes: kind, header size and body
/// size
pub(crate) const BLOCK_ITEM_OVERHEAD: usize = 1 + size_of::<u32>() * 2;
/// Size of a block continuation segment item without block bytes: kind and the number of bytes
pub(crate) const BLOCK_CONTINUATION_ITEM_OVERHEAD: usize = 1 + size_of::<u32>();
/// Size of a parent segment header segment item: kind and segment header
pub(crate) const PARENT_SEGMENT_HEADER_ITEM_SIZE: usize = 1 + size_of::<SegmentHeader>();
/// Size of block headers in tests, smaller than most blocks, such that their bytes are split
/// between the header and the body
pub(crate) const HEADER_SIZE: usize = 100;

/// Header and body of a block in tests, whose header is the first [`HEADER_SIZE`] bytes (or less if
/// the block is smaller)
pub(crate) fn header_and_body(block: &[u8]) -> (SharedAlignedBuffer, SharedAlignedBuffer) {
    let (header, body) = block.split_at(HEADER_SIZE.min(block.len()));
    (
        SharedAlignedBuffer::from_bytes(header),
        SharedAlignedBuffer::from_bytes(body),
    )
}

/// Outcome of [`TestArchiver`]
#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub(crate) struct TestOutcome {
    /// Segments archived after adding the block, derived by [`SegmentDeriver`]
    pub(crate) archived_segments: Vec<DerivedSegment>,
    /// Global objects produced by [`Archiver`]
    pub(crate) global_objects: Vec<GlobalObject>,
}

/// [`Archiver`] that also derives pieces of every archived segment with [`SegmentDeriver`] and
/// checks that both produce the same segment header
#[derive(Debug, Clone)]
pub(crate) struct TestArchiver {
    archiver: Archiver,
    shard_index: ShardIndex,
    erasure_coding: ErasureCoding,
    /// Header of the last archived segment
    last_segment_header: Option<SegmentHeader>,
    /// Number of the first block in `blocks`
    first_block_number: u64,
    /// Headers and bodies of blocks starting with the last archived block of the last archived
    /// segment, or with the genesis block
    blocks: Vec<(SharedAlignedBuffer, SharedAlignedBuffer)>,
}

impl TestArchiver {
    pub(crate) fn new(shard_index: ShardIndex, erasure_coding: ErasureCoding) -> Self {
        Self {
            archiver: Archiver::new(shard_index, erasure_coding.clone()),
            shard_index,
            erasure_coding,
            last_segment_header: None,
            first_block_number: 0,
            blocks: Vec::new(),
        }
    }

    pub(crate) fn with_initial_state(
        shard_index: ShardIndex,
        erasure_coding: ErasureCoding,
        segment_header: SegmentHeader,
        header: SharedAlignedBuffer,
        body: SharedAlignedBuffer,
        block_objects: Vec<BlockObject>,
    ) -> Result<(Self, TestOutcome), ArchiverInstantiationError> {
        let (archiver, outcome) = Archiver::with_initial_state(
            shard_index,
            erasure_coding.clone(),
            segment_header,
            header.clone(),
            body.clone(),
            block_objects,
        )?;
        let mut test_archiver = Self {
            archiver,
            shard_index,
            erasure_coding,
            last_segment_header: Some(segment_header),
            first_block_number: u64::from(segment_header.last_archived_block.number()),
            blocks: vec![(header, body)],
        };

        let archived_segments = test_archiver.derive_segments(&outcome.segment_headers);
        let outcome = TestOutcome {
            archived_segments,
            global_objects: outcome.global_objects,
        };

        Ok((test_archiver, outcome))
    }

    /// Add a block to the archiver, see [`header_and_body()`]
    pub(crate) fn add_block(
        &mut self,
        block: &[u8],
        block_objects: Vec<BlockObject>,
    ) -> TestOutcome {
        let (header, body) = header_and_body(block);
        self.blocks.push((header.clone(), body.clone()));
        let outcome = self
            .archiver
            .add_block(header, body, block_objects)
            .unwrap();

        TestOutcome {
            archived_segments: self.derive_segments(&outcome.segment_headers),
            global_objects: outcome.global_objects,
        }
    }

    /// Derive segments with `segment_headers` that follow the last archived segment
    fn derive_segments(&mut self, segment_headers: &[SegmentHeader]) -> Vec<DerivedSegment> {
        segment_headers
            .iter()
            .map(|segment_header| {
                let (mut segment_deriver, mut block_number) = match self.last_segment_header {
                    Some(parent_segment_header) => {
                        let last_archived_block = parent_segment_header.last_archived_block;
                        let segment_deriver = SegmentDeriver::with_parent(
                            self.shard_index,
                            self.erasure_coding.clone(),
                            parent_segment_header,
                            SegmentProof::default(),
                        );
                        // The segment starts with the rest of the last archived block of the parent
                        // segment if it was partially archived
                        let block_number = u64::from(last_archived_block.number())
                            + u64::from(last_archived_block.partial_archived().is_none());

                        (segment_deriver, block_number)
                    }
                    None => (
                        SegmentDeriver::new(
                            self.shard_index,
                            self.erasure_coding.clone(),
                            SegmentProof::default(),
                        ),
                        0,
                    ),
                };

                let derived_segment = loop {
                    let (header, body) =
                        self.blocks[(block_number - self.first_block_number) as usize].clone();
                    match segment_deriver.add_block(header, body).unwrap() {
                        DeriveProgress::NeedMoreBlocks(next_segment_deriver) => {
                            segment_deriver = next_segment_deriver;
                            block_number += 1;
                        }
                        DeriveProgress::Complete(derived_segment) => {
                            break derived_segment;
                        }
                    }
                };

                assert_eq!(&derived_segment.segment_header, segment_header);

                // Only blocks starting with the last archived block are needed for the following
                // segments
                let last_archived_block_number =
                    u64::from(segment_header.last_archived_block.number());
                self.blocks
                    .drain(..(last_archived_block_number - self.first_block_number) as usize);
                self.first_block_number = last_archived_block_number;
                self.last_segment_header = Some(*segment_header);

                derived_segment
            })
            .collect()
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
        let (header, body) = header_and_body(expected_block);
        assert!(
            actual_block.header.as_slice() == header.as_slice()
                && actual_block.body.as_slice() == body.as_slice(),
            "Contents of block {} differ",
            actual_block.number
        );
    }
}
