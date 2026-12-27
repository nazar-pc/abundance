use crate::test_utils::{
    BLOCK_CONTINUATION_ITEM_OVERHEAD, BLOCK_ITEM_OVERHEAD, PARENT_SEGMENT_HEADER_ITEM_SIZE,
    TestArchiver, header_and_body, limit_parallelism, random_block,
};
use ab_aligned_buffer::{OwnedAlignedBuffer, SharedAlignedBuffer};
use ab_archiving::archiver::{
    ArchiveBlockOutcome, Archiver, ArchiverInstantiationError, DerivedSegment,
};
use ab_archiving::objects::{BlockObject, GlobalObject};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{Piece, PieceIndex, PiecePosition, Record};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, ArchivedHistorySegment, LastArchivedBlock, LocalSegmentIndex,
    RecordedHistorySegment, SegmentHeader, SegmentIndex, SegmentPosition, SegmentRoot,
    ShardSegmentRootWithPosition, SuperSegment, SuperSegmentHeader, SuperSegmentIndex,
    SuperSegmentRoot,
};
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use cast_as::CastFrom;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
#[cfg(feature = "parallel")]
use rayon::prelude::*;
use std::io::Write;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::{assert_matches, iter};

const TEST_SHARD_INDEX: ShardIndex = ShardIndex::new(ShardIndex::MAX_SHARD_INDEX - 1).unwrap();
const PLACEHOLDER_SUPER_SEGMENT_HEADER: SuperSegmentHeader = SuperSegmentHeader {
    index: SuperSegmentIndex::ZERO.into(),
    root: SuperSegmentRoot::default(),
    prev_super_segment_header_hash: Blake3Hash::default(),
    max_segment_index: SegmentIndex::ZERO.into(),
    target_beacon_chain_block_number: BlockNumber::ZERO.into(),
    num_segments: 0,
};

/// Data prefixed with little-endian `u32` length at `offset` in `data`
fn extract_data<O>(data: &[u8], offset: O) -> &[u8]
where
    O: Into<u32>,
{
    let offset: u32 = offset.into();
    let (size, data) = data[usize::cast_from(offset)..]
        .split_first_chunk()
        .unwrap();
    &data[..usize::cast_from(u32::from_le_bytes(*size))]
}

fn extract_data_from_source_record<O>(record: &Record, offset: O) -> &[u8]
where
    O: Into<u32>,
{
    extract_data(record.as_flattened(), offset)
}

#[track_caller]
fn compare_block_objects_to_global_objects<'a>(
    block_objects: impl Iterator<Item = (&'a [u8], &'a BlockObject)>,
    global_objects: impl Iterator<Item = (Piece, GlobalObject)>,
) {
    block_objects.zip(global_objects).for_each(
        |((block, block_object_mapping), (piece, global_object_mapping))| {
            assert_eq!(
                extract_data_from_source_record(&piece.record, global_object_mapping.offset),
                extract_data(block, block_object_mapping.offset)
            );
        },
    );
}

/// Check that all pieces of the segment at `segment_position` of `super_segment`, which follows
/// [`PLACEHOLDER_SUPER_SEGMENT_HEADER`], are valid
#[track_caller]
fn assert_pieces_valid(
    archived_segment: &DerivedSegment,
    super_segment: &SuperSegment,
    segment_position: SegmentPosition,
) {
    let segment_proof = super_segment.proof_for_segment(segment_position).unwrap();
    let segment_index = PLACEHOLDER_SUPER_SEGMENT_HEADER
        .max_segment_index
        .as_inner()
        + SegmentIndex::ONE
        + SegmentIndex::from(u64::from(segment_position));

    #[cfg(not(feature = "parallel"))]
    let iter = archived_segment.pieces.iter().enumerate();
    #[cfg(feature = "parallel")]
    let iter = archived_segment.pieces.par_iter().enumerate();
    let results = iter
        .map(|(position, piece)| {
            // Pieces are updated one by one to not have a copy of the whole segment
            let mut piece = Piece::from(piece);
            piece.header.segment_proof = segment_proof;

            (
                position,
                piece.is_valid(
                    &super_segment.header.root,
                    u32::try_from(super_segment.segment_roots.len()).unwrap(),
                    super_segment.header.max_segment_index.as_inner(),
                    segment_index.first_piece_index() + PieceIndex::from(u64::cast_from(position)),
                ),
            )
        })
        .collect::<Vec<_>>();
    for (position, valid) in results {
        assert!(valid, "Piece at position {position} is valid");
    }
}

#[test]
fn archiver() {
    let _parallelism_limit = limit_parallelism();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());

    let (block_0, block_0_block_objects) = {
        let mut block = random_block(&mut rng, RecordedHistorySegment::SIZE / 2)
            .try_into_owned()
            .unwrap();

        block[0..]
            .as_mut()
            .write_all(&100_u32.to_le_bytes())
            .unwrap();
        block[RecordedHistorySegment::SIZE / 3..]
            .as_mut()
            .write_all(&128_u32.to_le_bytes())
            .unwrap();
        let block_objects = vec![
            BlockObject {
                hash: Blake3Hash::default(),
                offset: 0u32,
            },
            BlockObject {
                hash: Blake3Hash::default(),
                offset: u32::try_from(RecordedHistorySegment::SIZE).unwrap() / 3,
            },
        ];

        (block.into_shared(), block_objects)
    };
    let block_0_outcome = archiver.add_block(&block_0, block_0_block_objects.clone());
    let archived_segments = block_0_outcome.archived_segments;
    let object_mapping = block_0_outcome.global_objects.clone();
    // There is not enough data to produce archived segment yet
    assert!(archived_segments.is_empty());
    // All block mappings must appear in the global object mapping
    assert_eq!(object_mapping.len(), block_0_block_objects.len());

    let (block_1, block_1_block_objects) = {
        let mut block = random_block(&mut rng, RecordedHistorySegment::SIZE / 3 * 2)
            .try_into_owned()
            .unwrap();

        block[RecordedHistorySegment::SIZE / 6..]
            .as_mut()
            .write_all(&100_u32.to_le_bytes())
            .unwrap();
        block[RecordedHistorySegment::SIZE / 5..]
            .as_mut()
            .write_all(&2048_u32.to_le_bytes())
            .unwrap();
        block[RecordedHistorySegment::SIZE / 3 * 2 - 200..]
            .as_mut()
            .write_all(&100_u32.to_le_bytes())
            .unwrap();
        let block_objects = vec![
            BlockObject {
                hash: Blake3Hash::default(),
                offset: u32::try_from(RecordedHistorySegment::SIZE).unwrap() / 6,
            },
            BlockObject {
                hash: Blake3Hash::default(),
                offset: u32::try_from(RecordedHistorySegment::SIZE).unwrap() / 5,
            },
            BlockObject {
                hash: Blake3Hash::default(),
                offset: u32::try_from(RecordedHistorySegment::SIZE).unwrap() / 3 * 2 - 200,
            },
        ];
        (block.into_shared(), block_objects)
    };
    // This should produce 1 archived segment
    let block_1_outcome = archiver.add_block(&block_1, block_1_block_objects.clone());
    let archived_segments = block_1_outcome.archived_segments;
    let object_mapping = block_1_outcome.global_objects.clone();
    assert_eq!(archived_segments.len(), 1);

    let first_archived_segment = archived_segments.into_iter().next().unwrap();
    assert_eq!(
        first_archived_segment.pieces.len(),
        ArchivedHistorySegment::NUM_PIECES
    );
    assert_eq!(
        first_archived_segment.segment_header.index.as_inner(),
        LocalSegmentIndex::ZERO
    );
    assert_eq!(
        first_archived_segment
            .segment_header
            .prev_segment_header_hash,
        Blake3Hash::default(),
    );
    {
        let last_archived_block = first_archived_segment.segment_header.last_archived_block;
        assert_eq!(last_archived_block.number(), BlockNumber::ONE);
        assert_eq!(
            last_archived_block.partial_archived(),
            Some(NonZeroU32::new(67_108_846).unwrap())
        );
    }
    assert!(
        first_archived_segment
            .pieces
            .iter()
            .all(|piece| piece.header.shard_index.as_inner() == TEST_SHARD_INDEX)
    );
    assert!(first_archived_segment.pieces.iter().all(|piece| {
        piece.header.local_segment_index.as_inner()
            == first_archived_segment.segment_header.index.as_inner()
    }));

    // All block mappings must appear in the global object mapping
    assert_eq!(object_mapping.len(), block_1_block_objects.len());
    {
        // 4 objects fit into the first segment, 2 from block 0 and 2 from block 1
        let block_objects = iter::repeat(block_0.as_slice())
            .zip(&block_0_block_objects)
            .chain(iter::repeat(block_1.as_slice()).zip(&block_1_block_objects))
            .take(4);
        let global_objects = block_0_outcome
            .global_objects
            .into_iter()
            .chain(object_mapping)
            .take(4)
            .map(|object_mapping| {
                (
                    Piece::from(&first_archived_segment.pieces[object_mapping.piece_position]),
                    object_mapping,
                )
            });

        compare_block_objects_to_global_objects(block_objects, global_objects);
    }

    {
        let shard_segment_root = ShardSegmentRootWithPosition {
            shard_index: TEST_SHARD_INDEX,
            segment_position: SegmentPosition::from(0),
            local_segment_index: LocalSegmentIndex::ZERO,
            segment_root: first_archived_segment.segment_header.root,
        };
        let super_segment = SuperSegment::new(
            &PLACEHOLDER_SUPER_SEGMENT_HEADER,
            BlockNumber::ONE,
            Arc::new([shard_segment_root]),
        )
        .unwrap();
        assert_pieces_valid(
            &first_archived_segment,
            &super_segment,
            SegmentPosition::ZERO,
        );
    }
    // Segments are dropped as soon as they are checked, they are too large to have all of them in
    // memory at the same time
    let first_segment_header = first_archived_segment.segment_header;
    drop(first_archived_segment);
    drop(block_0);

    let block_2 = random_block(&mut rng, RecordedHistorySegment::SIZE * 2);
    // This should be big enough to produce two archived segments in one go
    let block_2_outcome = archiver.add_block(&block_2, Vec::new());
    let archived_segments = block_2_outcome.archived_segments;
    let object_mapping = block_2_outcome.global_objects;
    assert_eq!(archived_segments.len(), 2);

    // No block mappings should appear in the global object mapping
    assert_eq!(object_mapping.len(), 0);

    // Check archived bytes for block with index `2` in each archived segment
    {
        let archived_segment = archived_segments.first().unwrap();
        let last_archived_block = archived_segment.segment_header.last_archived_block;
        assert_eq!(last_archived_block.number(), BlockNumber::from(2));
        assert_eq!(
            last_archived_block.partial_archived(),
            Some(NonZeroU32::new(111_847_991).unwrap())
        );
        assert!(
            archived_segment
                .pieces
                .iter()
                .all(|piece| piece.header.shard_index.as_inner() == TEST_SHARD_INDEX)
        );
        assert!(
            archived_segment
                .pieces
                .iter()
                .all(|piece| piece.header.local_segment_index.as_inner()
                    == archived_segment.segment_header.index.as_inner())
        );
    }
    {
        let archived_segment = &archived_segments[1];
        let last_archived_block = archived_segment.segment_header.last_archived_block;
        assert_eq!(last_archived_block.number(), BlockNumber::from(2));
        assert_eq!(
            last_archived_block.partial_archived(),
            Some(NonZeroU32::new(246_065_629).unwrap())
        );
        assert!(
            archived_segment
                .pieces
                .iter()
                .all(|piece| piece.header.shard_index.as_inner() == TEST_SHARD_INDEX)
        );
        assert!(
            archived_segment
                .pieces
                .iter()
                .all(|piece| piece.header.local_segment_index.as_inner()
                    == archived_segment.segment_header.index.as_inner())
        );
    }

    let block_2_segment_headers = archived_segments
        .iter()
        .map(|archived_segment| archived_segment.segment_header)
        .collect::<Vec<_>>();
    {
        let super_segment = SuperSegment::new(
            &PLACEHOLDER_SUPER_SEGMENT_HEADER,
            BlockNumber::ONE,
            archived_segments
                .iter()
                .enumerate()
                .map(
                    |(segment_position, archived_segment)| ShardSegmentRootWithPosition {
                        shard_index: TEST_SHARD_INDEX,
                        segment_position: SegmentPosition::from(
                            u32::try_from(segment_position).unwrap(),
                        ),
                        local_segment_index: archived_segment.segment_header.index.as_inner(),
                        segment_root: archived_segment.segment_header.root,
                    },
                )
                .collect(),
        )
        .unwrap();

        // Check that both archived segments have expected content and valid pieces in them
        let mut expected_segment_index = LocalSegmentIndex::ONE;
        let mut previous_segment_header_hash = first_segment_header.hash();
        for (segment_position, archived_segment) in archived_segments.iter().enumerate() {
            let segment_position = SegmentPosition::from(u32::try_from(segment_position).unwrap());

            assert_eq!(
                archived_segment.pieces.len(),
                ArchivedHistorySegment::NUM_PIECES
            );
            assert_eq!(
                archived_segment.segment_header.index.as_inner(),
                expected_segment_index
            );
            assert_eq!(
                archived_segment.segment_header.prev_segment_header_hash,
                previous_segment_header_hash
            );

            assert_pieces_valid(archived_segment, &super_segment, segment_position);

            expected_segment_index += LocalSegmentIndex::ONE;
            previous_segment_header_hash = archived_segment.segment_header.hash();
        }
    }

    drop(archived_segments);

    // Check that initializing archiver with initial state before last block results in the same
    // archived segments once last block is added.
    {
        let (header, body) = header_and_body(&block_1);
        let (mut archiver_with_initial_state, initial_outcome) = Archiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding.clone(),
            first_segment_header,
            header,
            body,
            block_1_block_objects,
        )
        .unwrap();

        // The rest of block 1 doesn't create any segments, but it does have the final block 1
        // object mapping
        assert_eq!(initial_outcome.segment_headers, []);
        assert_eq!(
            initial_outcome.global_objects,
            [block_1_outcome.global_objects[2]]
        );

        let (header, body) = header_and_body(&block_2);
        let initial_block_2_outcome = archiver_with_initial_state
            .add_block(header, body, Vec::new())
            .unwrap();

        // There are no mappings in block 2
        assert_eq!(
            initial_block_2_outcome,
            ArchiveBlockOutcome {
                segment_headers: block_2_segment_headers.clone(),
                global_objects: Vec::new(),
            }
        );
    }
    drop(block_1);

    // Add a block such that it fits in the next segment exactly
    let block_3 = random_block(&mut rng, RecordedHistorySegment::SIZE - 22_369_926);
    let block_3_outcome = archiver.add_block(&block_3, Vec::new());
    let archived_segments = block_3_outcome.archived_segments;
    let object_mapping = block_3_outcome.global_objects;
    assert_eq!(archived_segments.len(), 1);

    // There are no objects left for the fourth segment
    assert_eq!(object_mapping.len(), 0);

    // Block should fit exactly into the last archived segment (rare case)
    {
        let archived_segment = archived_segments.first().unwrap();
        let last_archived_block = archived_segment.segment_header.last_archived_block;
        assert_eq!(last_archived_block.number(), BlockNumber::from(3));
        assert_eq!(last_archived_block.partial_archived(), None);

        let shard_segment_root = ShardSegmentRootWithPosition {
            shard_index: TEST_SHARD_INDEX,
            segment_position: SegmentPosition::from(0),
            local_segment_index: LocalSegmentIndex::from(3),
            segment_root: archived_segment.segment_header.root,
        };
        let super_segment = SuperSegment::new(
            &PLACEHOLDER_SUPER_SEGMENT_HEADER,
            BlockNumber::ONE,
            Arc::new([shard_segment_root]),
        )
        .unwrap();
        assert_pieces_valid(archived_segment, &super_segment, SegmentPosition::ZERO);
    }
    let block_3_segment_header = archived_segments[0].segment_header;
    drop(archived_segments);
    drop(archiver);

    // Check that initializing archiver with initial state before last block results in the same
    // archived segments and mappings once last block is added
    {
        let (header, body) = header_and_body(&block_2);
        let (mut archiver_with_initial_state, initial_outcome) = Archiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding,
            *block_2_segment_headers.last().unwrap(),
            header,
            body,
            Vec::new(),
        )
        .unwrap();

        // The rest of block 2 doesn't create any segments by itself and doesn't have any mappings
        assert_eq!(initial_outcome, ArchiveBlockOutcome::default());

        let (header, body) = header_and_body(&block_3);
        let initial_block_3_outcome = archiver_with_initial_state
            .add_block(header, body, Vec::new())
            .unwrap();

        assert_eq!(
            initial_block_3_outcome,
            ArchiveBlockOutcome {
                segment_headers: vec![block_3_segment_header],
                global_objects: Vec::new(),
            }
        );
    }
}

#[test]
fn invalid_usage() {
    let erasure_coding = ErasureCoding::new();
    {
        let result = Archiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding.clone(),
            SegmentHeader {
                index: LocalSegmentIndex::ZERO.into(),
                root: SegmentRoot::default(),
                prev_segment_header_hash: Blake3Hash::default(),
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::ZERO.into(),
                    archived_progress: ArchivedBlockProgress::new_partial(
                        NonZeroU32::new(10).unwrap(),
                    ),
                },
            },
            SharedAlignedBuffer::from_bytes(&[0u8; 10]),
            SharedAlignedBuffer::EMPTY,
            Vec::new(),
        );

        assert_matches!(
            result,
            Err(ArchiverInstantiationError::InvalidLastArchivedBlock(_)),
        );

        if let Err(ArchiverInstantiationError::InvalidLastArchivedBlock(size)) = result {
            assert_eq!(size, 10);
        }
    }

    {
        let result = Archiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding.clone(),
            SegmentHeader {
                index: LocalSegmentIndex::ZERO.into(),
                root: SegmentRoot::default(),
                prev_segment_header_hash: Blake3Hash::default(),
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::ZERO.into(),
                    archived_progress: ArchivedBlockProgress::new_partial(
                        NonZeroU32::new(10).unwrap(),
                    ),
                },
            },
            SharedAlignedBuffer::from_bytes(&[0u8; 6]),
            SharedAlignedBuffer::EMPTY,
            Vec::new(),
        );

        assert_matches!(
            result,
            Err(ArchiverInstantiationError::InvalidBlockSmallSize {
                block_bytes: 6,
                archived_block_bytes: 10,
            }),
        );
    }
}

#[test]
fn early_segment_creation() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();

    // Carefully compute the block size such that there is just 9 bytes left to fill the segment,
    // but this should already produce an archived segment because the smallest segment item with
    // block bytes is a block start with one byte, which takes 10 bytes to encode
    let block_size = RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD * 2;
    // Cutting just one byte and block length is no longer large enough to produce a segment because
    // 10 bytes is enough for one more segment item
    for (block_size, expected_segments) in [(block_size, 1), (block_size - 1, 0)] {
        let block = OwnedAlignedBuffer::zeroed(u32::try_from(block_size).unwrap()).into_shared();
        let (header, body) = header_and_body(&block);

        assert_eq!(
            Archiver::new(TEST_SHARD_INDEX, erasure_coding.clone())
                .add_block(header, body, Vec::new())
                .unwrap()
                .segment_headers
                .len(),
            expected_segments,
            "{block_size}"
        );
    }
}

/// The allocation is reused for all segments, so space that is too small for another item contains
/// bytes of the previous segment unless it is padded
#[test]
fn reused_allocation_is_padded() {
    // The smallest segment item with block bytes needs one more byte
    const PADDING_SIZE: usize = BLOCK_ITEM_OVERHEAD;

    let _parallelism_limit = limit_parallelism();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, ErasureCoding::new());

    // Block that fills the first segment exactly
    let block_0 = random_block(&mut rng, RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD);
    assert_eq!(
        archiver
            .add_block(&block_0, Vec::new())
            .archived_segments
            .len(),
        1
    );
    drop(block_0);

    // Block that fills the second segment except for padding. Each segment is derived in a new
    // allocation, so its header doesn't match the one from the archiver if padding is different.
    let block_1 = random_block(
        &mut rng,
        RecordedHistorySegment::SIZE
            - PARENT_SEGMENT_HEADER_ITEM_SIZE
            - BLOCK_ITEM_OVERHEAD
            - PADDING_SIZE,
    );
    let archived_segments = archiver.add_block(&block_1, Vec::new()).archived_segments;
    assert_eq!(archived_segments.len(), 1);
    assert_eq!(
        archived_segments[0]
            .segment_header
            .last_archived_block
            .partial_archived(),
        None
    );

    let last_source_piece_position =
        PiecePosition::from(u8::try_from(RecordedHistorySegment::NUM_RAW_RECORDS - 1).unwrap());
    let last_source_record = &archived_segments[0].pieces[last_source_piece_position].record;
    assert_eq!(
        last_source_record.as_flattened().last_chunk(),
        Some(&[0; PADDING_SIZE])
    );
}

#[test]
fn object_on_the_edge_of_segment() {
    let _parallelism_limit = limit_parallelism();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    let first_block =
        OwnedAlignedBuffer::zeroed(u32::try_from(RecordedHistorySegment::SIZE).unwrap())
            .into_shared();
    let block_1_outcome = archiver.add_block(&first_block, Vec::new());
    assert_eq!(block_1_outcome.archived_segments.len(), 1);
    assert_eq!(block_1_outcome.global_objects.len(), 0);

    let segment_header = block_1_outcome.archived_segments[0].segment_header;
    drop(block_1_outcome);
    let left_unarchived_from_first_block = first_block.len()
        - segment_header
            .last_archived_block
            .archived_progress
            .partial()
            .unwrap()
            .get();

    let mut second_block =
        OwnedAlignedBuffer::zeroed(u32::try_from(RecordedHistorySegment::SIZE * 2).unwrap());
    let object_mapping = BlockObject {
        hash: Blake3Hash::default(),
        // Offset is designed to fall exactly on the edge of the segment
        offset: u32::try_from(
            RecordedHistorySegment::SIZE
                - PARENT_SEGMENT_HEADER_ITEM_SIZE
                - BLOCK_CONTINUATION_ITEM_OVERHEAD
                // Block continuation segment item bytes (that didn't fit into the very first
                // segment)
                - usize::cast_from(left_unarchived_from_first_block)
                - BLOCK_ITEM_OVERHEAD,
        )
        .unwrap(),
    };
    let mut mapped_bytes = [0u8; 32];
    rng.fill_bytes(&mut mapped_bytes);
    // Write mapped bytes at expected offset in source data
    second_block[usize::cast_from(object_mapping.offset)..][..mapped_bytes.len()]
        .copy_from_slice(&mapped_bytes);
    let second_block = second_block.into_shared();

    // First, ensure that any smaller offset will get translated into the first archived segment;
    // this is protection against code regressions
    {
        let (header, body) = header_and_body(&first_block);
        let (mut archiver, _) = Archiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding,
            segment_header,
            header,
            body,
            Vec::new(),
        )
        .unwrap();
        let (header, body) = header_and_body(&second_block);
        let block_2_outcome = archiver
            .add_block(
                header,
                body,
                vec![BlockObject {
                    hash: object_mapping.hash,
                    offset: object_mapping.offset - 1,
                }],
            )
            .unwrap();

        assert_eq!(block_2_outcome.segment_headers.len(), 2);
        assert_eq!(block_2_outcome.global_objects.len(), 1);
        // The last byte of the last source record
        assert_eq!(
            usize::from(block_2_outcome.global_objects[0].piece_position),
            RecordedHistorySegment::NUM_RAW_RECORDS - 1
        );
        assert_eq!(
            usize::cast_from(block_2_outcome.global_objects[0].offset),
            Record::SIZE - 1
        );
    }

    let block_2_outcome = archiver.add_block(&second_block, vec![object_mapping]);
    let archived_segments = block_2_outcome.archived_segments;
    let object_mapping = block_2_outcome.global_objects;

    assert_eq!(archived_segments.len(), 2);
    // Object should fall in the next archived segment
    assert_eq!(object_mapping.len(), 1);

    // Ensure bytes are mapped correctly
    assert_eq!(
        archived_segments[1].pieces[PiecePosition::from(0)]
            .record
            .as_flattened()[usize::cast_from(object_mapping[0].offset)..][..mapped_bytes.len()],
        mapped_bytes
    );
}

/// Many small blocks with objects, where object mappings are produced for each block as it is added
#[test]
#[cfg_attr(miri, ignore)]
fn many_small_blocks() {
    // Each block is encoded into exactly 64 KiB segment item, such that the first segment is filled
    // with blocks exactly and objects at the beginning of blocks do not cross record boundaries
    const BLOCK_SIZE: usize = 64 * 1024 - BLOCK_ITEM_OVERHEAD;
    const BLOCKS_PER_SEGMENT: usize = RecordedHistorySegment::SIZE / (64 * 1024);
    const OBJECT_SIZE: u32 = 16;

    let _parallelism_limit = limit_parallelism();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding);

    // Second segment starts with parent segment header, so the last block doesn't fit into it
    for expected_last_archived_block in [
        LastArchivedBlock {
            number: BlockNumber::from(u64::cast_from(BLOCKS_PER_SEGMENT) - 1).into(),
            archived_progress: ArchivedBlockProgress::new_complete(),
        },
        LastArchivedBlock {
            number: BlockNumber::from(u64::cast_from(BLOCKS_PER_SEGMENT) * 2 - 1).into(),
            archived_progress: ArchivedBlockProgress::new_partial(
                NonZeroU32::new(
                    u32::try_from(BLOCK_SIZE - PARENT_SEGMENT_HEADER_ITEM_SIZE).unwrap(),
                )
                .unwrap(),
            ),
        },
    ] {
        // Objects at the beginning of blocks that start in the segment along with object mappings
        // produced for them
        let mut objects = Vec::new();

        let archived_segment = loop {
            let mut block = random_block(&mut rng, BLOCK_SIZE).try_into_owned().unwrap();
            block
                .as_mut_slice()
                .write_all(&OBJECT_SIZE.to_le_bytes())
                .unwrap();
            let block = block.into_shared();
            let block_objects = vec![BlockObject {
                hash: Blake3Hash::default(),
                offset: 0,
            }];

            let outcome = archiver.add_block(&block, block_objects);
            // Each block has one object and all of them are at the beginning of the block, so every
            // block must have exactly one object mapping produced right away
            assert_eq!(outcome.global_objects.len(), 1);
            objects.push((
                extract_data(&block, 0u32).to_vec(),
                outcome.global_objects[0],
            ));

            if let Some(archived_segment) = outcome.archived_segments.into_iter().next() {
                break archived_segment;
            }
        };

        assert_eq!(objects.len(), BLOCKS_PER_SEGMENT);
        assert_eq!(
            archived_segment.segment_header.last_archived_block,
            expected_last_archived_block
        );

        for (index, (object, global_object)) in objects.iter().enumerate() {
            let piece = &archived_segment.pieces[global_object.piece_position];

            assert_eq!(
                extract_data_from_source_record(&piece.record, global_object.offset),
                object,
                "Block {index} of the segment"
            );
        }
    }
}

#[test]
fn initial_state_completes_segments() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    // Block that ends in the third segment
    let block = random_block(&mut rng, RecordedHistorySegment::SIZE * 2);
    let (header, body) = header_and_body(&block);
    let next_block = random_block(&mut rng, RecordedHistorySegment::SIZE);
    let (next_header, next_body) = header_and_body(&next_block);

    let mut archiver = Archiver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    let outcome = archiver
        .add_block(header.clone(), body.clone(), Vec::new())
        .unwrap();
    assert_eq!(outcome.segment_headers.len(), 2);
    let next_outcome = archiver
        .add_block(next_header.clone(), next_body.clone(), Vec::new())
        .unwrap();
    assert_eq!(next_outcome.segment_headers.len(), 1);
    drop(archiver);

    // Restart after only the first segment was persisted, the second segment is produced by the
    // rest of the block
    let (mut archiver_with_initial_state, initial_outcome) = Archiver::with_initial_state(
        TEST_SHARD_INDEX,
        erasure_coding,
        outcome.segment_headers[0],
        header,
        body,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(
        initial_outcome.segment_headers,
        outcome.segment_headers[1..]
    );

    // Both continue with the same state
    assert_eq!(
        archiver_with_initial_state
            .add_block(next_header, next_body, Vec::new())
            .unwrap(),
        next_outcome
    );
}

#[test]
fn cloned_archiver() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut archiver = Archiver::new(TEST_SHARD_INDEX, erasure_coding);

    // One complete segment, followed by a partially filled segment that spans several records, such
    // that the reused allocation contains bytes of the previous segment after the offset
    let (header, body) = header_and_body(&random_block(
        &mut rng,
        RecordedHistorySegment::SIZE + Record::SIZE * 5 / 2,
    ));
    assert_eq!(
        archiver
            .add_block(header, body, Vec::new())
            .unwrap()
            .segment_headers
            .len(),
        1
    );

    let mut cloned_archiver = archiver.clone();

    // Both produce the same segment
    let next_block = random_block(&mut rng, RecordedHistorySegment::SIZE);
    let (header, body) = header_and_body(&next_block);
    let outcome = archiver
        .add_block(header.clone(), body.clone(), Vec::new())
        .unwrap();
    assert_eq!(outcome.segment_headers.len(), 1);
    drop(archiver);
    assert_eq!(
        cloned_archiver.add_block(header, body, Vec::new()).unwrap(),
        outcome
    );
}
