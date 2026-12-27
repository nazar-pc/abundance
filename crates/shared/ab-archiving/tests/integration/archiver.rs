use crate::test_utils::{
    BLOCK_CONTINUATION_ITEM_OVERHEAD, BLOCK_ITEM_OVERHEAD, PARENT_SEGMENT_HEADER_ITEM_SIZE,
    TestArchiver, TestOutcome, header_and_body,
};
use ab_archiving::archiver::ArchiverInstantiationError;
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

#[test]
fn archiver() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());

    let (block_0, block_0_block_objects) = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 2];
        rng.fill_bytes(block.as_mut_slice());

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
                offset: RecordedHistorySegment::SIZE as u32 / 3,
            },
        ];

        (block, block_objects)
    };
    let block_0_outcome = archiver.add_block(&block_0, block_0_block_objects.clone());
    let archived_segments = block_0_outcome.archived_segments;
    let object_mapping = block_0_outcome.global_objects.clone();
    // There is not enough data to produce archived segment yet
    assert!(archived_segments.is_empty());
    // All block mappings must appear in the global object mapping
    assert_eq!(object_mapping.len(), block_0_block_objects.len());

    let (block_1, block_1_block_objects) = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 3 * 2];
        rng.fill_bytes(block.as_mut_slice());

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
                offset: RecordedHistorySegment::SIZE as u32 / 6,
            },
            BlockObject {
                hash: Blake3Hash::default(),
                offset: RecordedHistorySegment::SIZE as u32 / 5,
            },
            BlockObject {
                hash: Blake3Hash::default(),
                offset: RecordedHistorySegment::SIZE as u32 / 3 * 2 - 200,
            },
        ];
        (block, block_objects)
    };
    // This should produce 1 archived segment
    let block_1_outcome = archiver.add_block(&block_1, block_1_block_objects.clone());
    let archived_segments = block_1_outcome.archived_segments;
    let object_mapping = block_1_outcome.global_objects.clone();
    assert_eq!(archived_segments.len(), 1);

    let mut first_archived_segment = archived_segments.first().cloned().unwrap();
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
        let block_objects = iter::repeat(block_0.as_ref())
            .zip(&block_0_block_objects)
            .chain(iter::repeat(block_1.as_ref()).zip(&block_1_block_objects))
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
        let segment_proof = super_segment
            .proof_for_segment(SegmentPosition::ZERO)
            .unwrap();
        for piece in first_archived_segment.pieces.iter_mut() {
            piece.header.segment_proof = segment_proof;
        }
        let segment_index = super_segment.header.max_segment_index.as_inner();

        #[cfg(not(feature = "parallel"))]
        let iter = first_archived_segment.pieces.iter().enumerate();
        #[cfg(feature = "parallel")]
        let iter = first_archived_segment.pieces.par_iter().enumerate();
        let results = iter
            .map(|(position, piece)| {
                (
                    position,
                    piece.is_valid(
                        &super_segment.header.root,
                        super_segment.segment_roots.len() as u32,
                        super_segment.header.max_segment_index.as_inner(),
                        segment_index.first_piece_index()
                            + PieceIndex::from(u64::cast_from(position)),
                    ),
                )
            })
            .collect::<Vec<_>>();
        for (position, valid) in results {
            assert!(valid, "Piece at position {position} is valid");
        }
    }

    let block_2 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE * 2];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // This should be big enough to produce two archived segments in one go
    let block_2_outcome = archiver.add_block(&block_2, Vec::new());
    let mut archived_segments = block_2_outcome.archived_segments.clone();
    let object_mapping = block_2_outcome.global_objects.clone();
    assert_eq!(archived_segments.len(), 2);

    // Check that initializing archiver with initial state before last block results in the same
    // archived segments once last block is added.
    {
        let (mut archiver_with_initial_state, initial_outcome) = TestArchiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding.clone(),
            first_archived_segment.segment_header,
            header_and_body(&block_1).0,
            header_and_body(&block_1).1,
            block_1_block_objects.clone(),
        )
        .unwrap();

        // The rest of block 1 doesn't create any segments, but it does have the final block 1
        // object mapping
        assert_eq!(initial_outcome.archived_segments, []);
        assert_eq!(
            initial_outcome.global_objects,
            [block_1_outcome.global_objects[2]]
        );

        let initial_block_2_outcome = archiver_with_initial_state.add_block(&block_2, Vec::new());

        // There are no mappings in block 2
        assert_eq!(initial_block_2_outcome, block_2_outcome);
    }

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

    let last_segment_header = archived_segments.iter().last().unwrap().segment_header;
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
                        segment_position: SegmentPosition::from(segment_position as u32),
                        local_segment_index: archived_segment.segment_header.index.as_inner(),
                        segment_root: archived_segment.segment_header.root,
                    },
                )
                .collect(),
        )
        .unwrap();

        // Check that both archived segments have expected content and valid pieces in them
        let mut expected_segment_index = LocalSegmentIndex::ONE;
        let mut previous_segment_header_hash = first_archived_segment.segment_header.hash();
        for (segment_position, archived_segment) in archived_segments.iter_mut().enumerate() {
            let segment_index = PLACEHOLDER_SUPER_SEGMENT_HEADER
                .max_segment_index
                .as_inner()
                + SegmentIndex::ONE
                + SegmentIndex::from(u64::cast_from(segment_position));
            let segment_position = SegmentPosition::from(segment_position as u32);
            let segment_proof = super_segment.proof_for_segment(segment_position).unwrap();
            for piece in archived_segment.pieces.iter_mut() {
                piece.header.segment_proof = segment_proof;
            }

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

            #[cfg(not(feature = "parallel"))]
            let iter = archived_segment.pieces.iter().enumerate();
            #[cfg(feature = "parallel")]
            let iter = archived_segment.pieces.par_iter().enumerate();
            let results = iter
                .map(|(position, piece)| {
                    (
                        position,
                        piece.is_valid(
                            &super_segment.header.root,
                            super_segment.segment_roots.len() as u32,
                            super_segment.header.max_segment_index.as_inner(),
                            segment_index.first_piece_index()
                                + PieceIndex::from(u64::cast_from(position)),
                        ),
                    )
                })
                .collect::<Vec<_>>();
            for (position, valid) in results {
                assert!(valid, "Piece at position {position} is valid");
            }

            expected_segment_index += LocalSegmentIndex::ONE;
            previous_segment_header_hash = archived_segment.segment_header.hash();
        }
    }

    // Add a block such that it fits in the next segment exactly
    let block_3 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE - 22_369_926];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    let block_3_outcome = archiver.add_block(&block_3, Vec::new());
    let mut archived_segments = block_3_outcome.archived_segments.clone();
    let object_mapping = block_3_outcome.global_objects.clone();
    assert_eq!(archived_segments.len(), 1);

    // There are no objects left for the fourth segment
    assert_eq!(object_mapping.len(), 0);

    // Check that initializing archiver with initial state before last block results in the same
    // archived segments and mappings once last block is added
    {
        let (mut archiver_with_initial_state, initial_outcome) = TestArchiver::with_initial_state(
            TEST_SHARD_INDEX,
            erasure_coding,
            last_segment_header,
            header_and_body(&block_2).0,
            header_and_body(&block_2).1,
            Vec::new(),
        )
        .unwrap();

        // The rest of block 2 doesn't create any segments by itself and doesn't have any mappings
        assert_eq!(initial_outcome, TestOutcome::default());

        let initial_block_3_outcome = archiver_with_initial_state.add_block(&block_3, Vec::new());

        assert_eq!(initial_block_3_outcome, block_3_outcome);
    }

    // Block should fit exactly into the last archived segment (rare case)
    {
        let archived_segment = archived_segments.first_mut().unwrap();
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
        let segment_proof = super_segment
            .proof_for_segment(SegmentPosition::ZERO)
            .unwrap();
        for piece in archived_segment.pieces.iter_mut() {
            piece.header.segment_proof = segment_proof;
        }
        let segment_index = super_segment.header.max_segment_index.as_inner();

        #[cfg(not(feature = "parallel"))]
        let iter = archived_segment.pieces.iter().enumerate();
        #[cfg(feature = "parallel")]
        let iter = archived_segment.pieces.par_iter().enumerate();
        let results = iter
            .map(|(position, piece)| {
                (
                    position,
                    piece.is_valid(
                        &super_segment.header.root,
                        super_segment.segment_roots.len() as u32,
                        super_segment.header.max_segment_index.as_inner(),
                        segment_index.first_piece_index()
                            + PieceIndex::from(u64::cast_from(position)),
                    ),
                )
            })
            .collect::<Vec<_>>();
        for (position, valid) in results {
            assert!(valid, "Piece at position {position} is valid");
        }
    }
}

#[test]
fn invalid_usage() {
    let erasure_coding = ErasureCoding::new();
    {
        let result = TestArchiver::with_initial_state(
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
            header_and_body(&[0u8; 10]).0,
            header_and_body(&[0u8; 10]).1,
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
        let result = TestArchiver::with_initial_state(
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
            header_and_body(&[0u8; 6]).0,
            header_and_body(&[0u8; 6]).1,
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
    let erasure_coding = ErasureCoding::new();

    // Carefully compute the block size such that there is just 9 bytes left to fill the segment,
    // but this should already produce an archived segment because the smallest segment item with
    // block bytes is a block start with one byte, which takes 10 bytes to encode
    let block_size = RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD * 2;
    assert_eq!(
        TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone())
            .add_block(&vec![0u8; block_size], Vec::new())
            .archived_segments
            .len(),
        1
    );

    // Cutting just one byte and block length is no longer large enough to produce a segment because
    // 10 bytes is enough for one more segment item
    assert!(
        TestArchiver::new(TEST_SHARD_INDEX, erasure_coding)
            .add_block(&vec![0u8; block_size - 1], Vec::new())
            .archived_segments
            .is_empty()
    );
}

#[test]
fn object_on_the_edge_of_segment() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding);
    let first_block = vec![0u8; RecordedHistorySegment::SIZE];
    let block_1_outcome = archiver.add_block(&first_block, Vec::new());
    let archived_segments = block_1_outcome.archived_segments;
    let object_mapping = block_1_outcome.global_objects;
    assert_eq!(archived_segments.len(), 1);
    assert_eq!(object_mapping.len(), 0);

    let archived_segment = archived_segments.into_iter().next().unwrap();
    let left_unarchived_from_first_block = first_block.len() as u32
        - archived_segment
            .segment_header
            .last_archived_block
            .archived_progress
            .partial()
            .unwrap()
            .get();

    let mut second_block = vec![0u8; RecordedHistorySegment::SIZE * 2];
    let object_mapping = BlockObject {
        hash: Blake3Hash::default(),
        // Offset is designed to fall exactly on the edge of the segment
        offset: (RecordedHistorySegment::SIZE
            - PARENT_SEGMENT_HEADER_ITEM_SIZE
            - BLOCK_CONTINUATION_ITEM_OVERHEAD
            // Block continuation segment item bytes (that didn't fit into the very first segment)
            - usize::cast_from(left_unarchived_from_first_block)
            - BLOCK_ITEM_OVERHEAD) as u32,
    };
    let mut mapped_bytes = [0u8; 32];
    rng.fill_bytes(&mut mapped_bytes);
    // Write mapped bytes at expected offset in source data
    second_block[usize::cast_from(object_mapping.offset)..][..mapped_bytes.len()]
        .copy_from_slice(&mapped_bytes);

    // First, ensure that any smaller offset will get translated into the first archived segment;
    // this is protection against code regressions
    {
        let block_2_outcome = archiver.clone().add_block(
            &second_block,
            vec![BlockObject {
                hash: object_mapping.hash,
                offset: object_mapping.offset - 1,
            }],
        );
        let archived_segments = block_2_outcome.archived_segments;
        let object_mapping = block_2_outcome.global_objects;

        assert_eq!(archived_segments.len(), 2);
        assert_eq!(object_mapping.len(), 1);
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

    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding);

    let mut archived_segments = Vec::new();
    // Blocks along with object mappings produced for them
    let mut blocks = Vec::new();

    // Second segment starts with parent segment header, so the last block doesn't fit into it
    while archived_segments.len() < 2 {
        let mut block = vec![0u8; BLOCK_SIZE];
        rng.fill_bytes(&mut block);
        block
            .as_mut_slice()
            .write_all(&OBJECT_SIZE.to_le_bytes())
            .unwrap();
        let block_objects = vec![BlockObject {
            hash: Blake3Hash::default(),
            offset: 0,
        }];

        let outcome = archiver.add_block(&block, block_objects);
        archived_segments.extend(outcome.archived_segments);
        // Each block has one object and all of them are at the beginning of the block, so every
        // block must have exactly one object mapping produced right away
        assert_eq!(outcome.global_objects.len(), 1);
        blocks.push((block, outcome.global_objects[0]));
    }

    assert_eq!(
        archived_segments[0]
            .segment_header
            .last_archived_block
            .number(),
        BlockNumber::from(u64::cast_from(BLOCKS_PER_SEGMENT) - 1)
    );
    assert_eq!(
        archived_segments[0]
            .segment_header
            .last_archived_block
            .partial_archived(),
        None
    );

    for (block_index, (block, global_object)) in blocks.iter().enumerate() {
        let segment = &archived_segments[block_index / BLOCKS_PER_SEGMENT];
        let piece = Piece::from(&segment.pieces[global_object.piece_position]);

        assert_eq!(
            extract_data_from_source_record(&piece.record, global_object.offset),
            extract_data(block, 0u32),
            "Block {block_index}"
        );
    }
}

#[test]
fn initial_state_completes_segments() {
    let erasure_coding = ErasureCoding::new();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    // Block that ends in the third segment
    let mut block = vec![0u8; RecordedHistorySegment::SIZE * 5 / 2];
    rng.fill_bytes(&mut block);

    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    let outcome = archiver.add_block(&block, Vec::new());
    assert_eq!(outcome.archived_segments.len(), 2);

    // Restart after only the first segment was persisted, the second segment is produced by the
    // rest of the block
    let (mut archiver_with_initial_state, initial_outcome) = TestArchiver::with_initial_state(
        TEST_SHARD_INDEX,
        erasure_coding,
        outcome.archived_segments[0].segment_header,
        header_and_body(&block).0,
        header_and_body(&block).1,
        Vec::new(),
    )
    .unwrap();
    assert_eq!(
        initial_outcome.archived_segments,
        outcome.archived_segments[1..]
    );

    // Both continue with the same state
    let next_block = vec![1u8; RecordedHistorySegment::SIZE];
    assert_eq!(
        archiver_with_initial_state.add_block(&next_block, Vec::new()),
        archiver.add_block(&next_block, Vec::new())
    );
}

#[test]
fn cloned_archiver() {
    let erasure_coding = ErasureCoding::new();
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding);

    // One complete segment, followed by a partially filled segment that spans several records, such
    // that the reused allocation contains bytes of the previous segment after the offset
    let mut block = vec![0u8; RecordedHistorySegment::SIZE + Record::SIZE * 5 / 2];
    rng.fill_bytes(&mut block);
    assert_eq!(
        archiver
            .add_block(&block, Vec::new())
            .archived_segments
            .len(),
        1
    );

    let mut cloned_archiver = archiver.clone();

    // Both produce the same segment
    let next_block = vec![1u8; RecordedHistorySegment::SIZE];
    let outcome = archiver.add_block(&next_block, Vec::new());
    assert_eq!(outcome.archived_segments.len(), 1);
    assert_eq!(cloned_archiver.add_block(&next_block, Vec::new()), outcome);
}
