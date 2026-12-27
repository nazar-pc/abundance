use crate::test_utils::{
    BLOCK_CONTINUATION_ITEM_OVERHEAD, BLOCK_ITEM_OVERHEAD, HEADER_SIZE,
    PARENT_SEGMENT_HEADER_ITEM_SIZE, TestArchiver, assert_blocks,
};
use ab_archiving::reconstructor::{Reconstructor, ReconstructorError};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{Piece, Record};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, ArchivedHistorySegment, LastArchivedBlock, LocalSegmentIndex,
    RecordedHistorySegment, SegmentHeader, SegmentRoot,
};
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use ab_io_type::trivial_type::TrivialType;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::{Rng, SeedableRng};
use core::num::NonZeroU32;
use core::{assert_matches, iter};

const TEST_SHARD_INDEX: ShardIndex = ShardIndex::new(ShardIndex::MAX_SHARD_INDEX - 1).unwrap();
/// Max block size in tests, which have blocks several segments large
const MAX_BLOCK_SIZE: u32 = u32::MAX;
/// Number of bytes of the first block of [`blocks_for_forging()`] in the first segment
const BLOCK_0_BYTES_IN_SEGMENT_0: usize = RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD;

fn pieces_to_option_of_pieces(pieces: &ArchivedHistorySegment) -> Vec<Option<Piece>> {
    pieces.pieces().map(Some).collect()
}

/// Kind of padding item
const PADDING_KIND: u8 = 0;
/// Kind of block item
const BLOCK_KIND: u8 = 1;
/// Kind of block start item
const BLOCK_START_KIND: u8 = 2;
/// Kind of block continuation item
const BLOCK_CONTINUATION_KIND: u8 = 3;
/// Kind of parent segment header item
const PARENT_SEGMENT_HEADER_KIND: u8 = 4;

/// Item of a segment, encoded independently of the archiver to forge segments
#[derive(Debug, Copy, Clone)]
enum SegmentItem<'a> {
    Block {
        header: &'a [u8],
        body: &'a [u8],
    },
    BlockStart {
        header_size: u32,
        body_size: u32,
        bytes: &'a [u8],
    },
    BlockContinuation {
        bytes: &'a [u8],
    },
    ParentSegmentHeader(SegmentHeader),
}

/// Encode segment items the same way the archiver does
fn encode_items(items: &[SegmentItem<'_>]) -> Vec<u8> {
    let mut encoded = Vec::new();
    for item in items {
        match *item {
            SegmentItem::Block { header, body } => {
                encoded.push(BLOCK_KIND);
                encoded.extend_from_slice(&u32::try_from(header.len()).unwrap().to_le_bytes());
                encoded.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
                encoded.extend_from_slice(header);
                encoded.extend_from_slice(body);
            }
            SegmentItem::BlockStart {
                header_size,
                body_size,
                bytes,
            } => {
                encoded.push(BLOCK_START_KIND);
                encoded.extend_from_slice(&header_size.to_le_bytes());
                encoded.extend_from_slice(&body_size.to_le_bytes());
                encoded.extend_from_slice(bytes);
            }
            SegmentItem::BlockContinuation { bytes } => {
                encoded.push(BLOCK_CONTINUATION_KIND);
                encoded.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
                encoded.extend_from_slice(bytes);
            }
            SegmentItem::ParentSegmentHeader(segment_header) => {
                encoded.push(PARENT_SEGMENT_HEADER_KIND);
                encoded.extend_from_slice(segment_header.as_bytes());
            }
        }
    }
    encoded
}

/// Pieces of a segment with `encoded_items` followed by padding, with only source pieces present,
/// which is enough to reconstruct it.
///
/// Takes ownership of `encoded_items` to not keep them in memory next to pieces, they are as large
/// as the segment.
fn segment_to_pieces(encoded_items: Vec<u8>) -> Vec<Option<Piece>> {
    assert!(encoded_items.len() <= RecordedHistorySegment::SIZE);

    let mut source_pieces = iter::repeat_with(Piece::default)
        .take(RecordedHistorySegment::NUM_RAW_RECORDS)
        .collect::<Vec<_>>();
    for (piece, bytes) in source_pieces
        .iter_mut()
        .zip(encoded_items.chunks(Record::SIZE))
    {
        piece.record.as_flattened_mut()[..bytes.len()].copy_from_slice(bytes);
    }

    source_pieces
        .into_iter()
        .map(Some)
        .chain(iter::repeat_n(
            None,
            ArchivedHistorySegment::NUM_PIECES - RecordedHistorySegment::NUM_RAW_RECORDS,
        ))
        .collect()
}

/// Blocks that forged segments consist of, see [`segment_0_items()`] and [`segment_1_items()`]
fn blocks_for_forging() -> [Vec<u8>; 3] {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    [
        // Block that overflows into the second segment
        RecordedHistorySegment::SIZE + 1024,
        // Block that fits into the second segment fully and is larger than a segment header
        1024,
        // Block that overflows into the third segment
        RecordedHistorySegment::SIZE,
    ]
    .map(|block_size| {
        let mut block = vec![0u8; block_size];
        rng.fill_bytes(block.as_mut_slice());
        block
    })
}

/// Header of the first segment with [`blocks_for_forging()`], with a placeholder instead of the
/// segment root, which is not checked by the reconstructor
fn segment_header_0() -> SegmentHeader {
    SegmentHeader {
        index: LocalSegmentIndex::ZERO.into(),
        root: SegmentRoot::default(),
        prev_segment_header_hash: Blake3Hash::default(),
        last_archived_block: LastArchivedBlock {
            number: BlockNumber::ZERO.into(),
            archived_progress: ArchivedBlockProgress::new_partial(
                NonZeroU32::new(u32::try_from(BLOCK_0_BYTES_IN_SEGMENT_0).unwrap()).unwrap(),
            ),
        },
    }
}

/// Items of the first segment with [`blocks_for_forging()`], which is the beginning of the first
/// block
fn segment_0_items(blocks: &[Vec<u8>; 3]) -> Vec<SegmentItem<'_>> {
    vec![SegmentItem::BlockStart {
        header_size: u32::try_from(HEADER_SIZE).unwrap(),
        body_size: u32::try_from(blocks[0].len() - HEADER_SIZE).unwrap(),
        bytes: &blocks[0][..BLOCK_0_BYTES_IN_SEGMENT_0],
    }]
}

/// Items of the second segment with [`blocks_for_forging()`], which are its parent segment header,
/// the end of the first block, the whole second block and the beginning of the third block.
///
/// This is a good base for forged segments.
fn segment_1_items(
    blocks: &[Vec<u8>; 3],
    parent_segment_header: SegmentHeader,
) -> Vec<SegmentItem<'_>> {
    let continuation_bytes = &blocks[0][BLOCK_0_BYTES_IN_SEGMENT_0..];
    let (header_1, body_1) = blocks[1].split_at(HEADER_SIZE);
    let block_start_bytes = RecordedHistorySegment::SIZE
        - PARENT_SEGMENT_HEADER_ITEM_SIZE
        - BLOCK_CONTINUATION_ITEM_OVERHEAD
        - continuation_bytes.len()
        - BLOCK_ITEM_OVERHEAD
        - blocks[1].len()
        - BLOCK_ITEM_OVERHEAD;

    vec![
        SegmentItem::ParentSegmentHeader(parent_segment_header),
        SegmentItem::BlockContinuation {
            bytes: continuation_bytes,
        },
        SegmentItem::Block {
            header: header_1,
            body: body_1,
        },
        SegmentItem::BlockStart {
            header_size: u32::try_from(HEADER_SIZE).unwrap(),
            body_size: u32::try_from(blocks[2].len() - HEADER_SIZE).unwrap(),
            bytes: &blocks[2][..block_start_bytes],
        },
    ]
}

/// Forged segments are only useful if they are the same as those produced by the archiver
#[test]
fn forged_segments_match_archived() {
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, ErasureCoding::new());
    let blocks = blocks_for_forging();
    let mut derived_segments = blocks
        .iter()
        .flat_map(|block| archiver.add_block(block, Vec::new()).archived_segments);

    let segment_header = {
        let derived_segment = derived_segments.next().unwrap();
        let forged_pieces = segment_to_pieces(encode_items(&segment_0_items(&blocks)));

        for (piece, forged_piece) in derived_segment.pieces.iter().zip(&forged_pieces) {
            if let Some(forged_piece) = forged_piece {
                assert!(piece.record == forged_piece.record);
            }
        }

        derived_segment.segment_header
    };
    assert_eq!(
        SegmentHeader {
            root: SegmentRoot::default(),
            ..segment_header
        },
        segment_header_0()
    );

    let derived_segment = derived_segments.next().unwrap();
    let forged_pieces = segment_to_pieces(encode_items(&segment_1_items(&blocks, segment_header)));

    for (piece, forged_piece) in derived_segment.pieces.iter().zip(&forged_pieces) {
        if let Some(forged_piece) = forged_piece {
            assert!(piece.record == forged_piece.record);
        }
    }
}

#[test]
fn basic() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    // Block that fits into the segment fully
    let block_0 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 2];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that overflows into the next segment
    let block_1 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that also fits into the segment fully
    let block_2 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 4];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that occupies multiple segments
    let block_3 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE * 3];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Extra block
    let block_4 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    let archived_segments = archiver
        .add_block(&block_0, Vec::new())
        .archived_segments
        .into_iter()
        .chain(archiver.add_block(&block_1, Vec::new()).archived_segments)
        .chain(archiver.add_block(&block_2, Vec::new()).archived_segments)
        .chain(archiver.add_block(&block_3, Vec::new()).archived_segments)
        .chain(archiver.add_block(&block_4, Vec::new()).archived_segments)
        .collect::<Vec<_>>();

    assert_eq!(archived_segments.len(), 5);

    let mut reconstructor = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE);

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[0].pieces))
            .unwrap();

        // Only first block fits
        assert_blocks(&contents.blocks, &[(0, &block_0)]);
        assert_eq!(contents.segment_header, None);
    }

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[1].pieces))
            .unwrap();

        // Second block is finished, but also third is included
        assert_blocks(&contents.blocks, &[(1, &block_1), (2, &block_2)]);
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::ZERO
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(1).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(67_108_846).unwrap()
                ),
            }
        );

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[1].pieces))
            .unwrap();

        // Only third block is fully contained
        assert_blocks(&contents.blocks, &[(2, &block_2)]);
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::ZERO
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(1).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(67_108_846).unwrap()
                ),
            }
        );
    }

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[2].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert!(contents.blocks.is_empty());
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::ONE
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(3).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(33_554_306).unwrap()
                ),
            }
        );

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[2].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert!(contents.blocks.is_empty());
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::ONE
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(3).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(33_554_306).unwrap()
                ),
            }
        );
    }

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[3].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert!(contents.blocks.is_empty());
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::from(2)
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(3).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(167_771_944).unwrap()
                ),
            }
        );
    }

    {
        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[3].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert!(contents.blocks.is_empty());
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::from(2)
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(3).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(167_771_944).unwrap()
                ),
            }
        );
    }

    {
        let (_, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[4].pieces))
            .unwrap();

        // Enough data to reconstruct fourth block
        assert_blocks(&contents.blocks, &[(3, &block_3)]);
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::from(3)
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(3).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(301_989_582).unwrap()
                ),
            }
        );
    }

    {
        let (_, contents) = Reconstructor::new(erasure_coding, MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[4].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert!(contents.blocks.is_empty());
        assert!(contents.segment_header.is_some());
        assert_eq!(
            contents.segment_header.unwrap().index.as_inner(),
            LocalSegmentIndex::from(3)
        );
        assert_eq!(
            contents.segment_header.unwrap().last_archived_block,
            LastArchivedBlock {
                number: BlockNumber::from(3).into(),
                archived_progress: ArchivedBlockProgress::new_partial(
                    NonZeroU32::new(301_989_582).unwrap()
                ),
            }
        );
    }
}

#[test]
fn partial_data() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    // Block that fits into the segment fully
    let block_0 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 2];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that overflows into the next segment
    let block_1 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    let archived_segments = archiver
        .add_block(&block_0, Vec::new())
        .archived_segments
        .into_iter()
        .chain(archiver.add_block(&block_1, Vec::new()).archived_segments)
        .collect::<Vec<_>>();

    assert_eq!(archived_segments.len(), 1);

    let pieces = archived_segments.into_iter().next().unwrap().pieces;

    {
        // Take just source shards
        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(
                &pieces
                    .source_pieces()
                    .map(Some)
                    .chain(iter::repeat_n(
                        None,
                        RecordedHistorySegment::NUM_RAW_RECORDS,
                    ))
                    .collect::<Vec<_>>(),
            )
            .unwrap();

        assert_blocks(&contents.blocks, &[(0, &block_0)]);
    }

    {
        // Take just parity shards
        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(
                &iter::repeat_n(None, RecordedHistorySegment::NUM_RAW_RECORDS)
                    .chain(pieces.parity_pieces().map(Some))
                    .collect::<Vec<_>>(),
            )
            .unwrap();

        assert_blocks(&contents.blocks, &[(0, &block_0)]);
    }

    {
        // Mix of data and parity shards
        let mut pieces = pieces.pieces().map(Some).collect::<Vec<_>>();
        pieces[ArchivedHistorySegment::NUM_PIECES / 4..]
            .iter_mut()
            .take(RecordedHistorySegment::NUM_RAW_RECORDS)
            .for_each(|piece| {
                piece.take();
            });
        let (_, contents) = Reconstructor::new(erasure_coding, MAX_BLOCK_SIZE)
            .add_segment(&pieces)
            .unwrap();

        assert_blocks(&contents.blocks, &[(0, &block_0)]);
    }
}

#[test]
fn invalid_usage() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    // Segment with nothing but padding after its parent segment header, which only the first
    // segment doesn't have
    let empty_segment = |segment_index: u64| {
        let parent_segment_header = segment_index.checked_sub(1).map(|parent_segment_index| {
            SegmentItem::ParentSegmentHeader(SegmentHeader {
                index: LocalSegmentIndex::from(parent_segment_index).into(),
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::ZERO.into(),
                    archived_progress: ArchivedBlockProgress::new_complete(),
                },
                ..segment_header_0()
            })
        });
        segment_to_pieces(encode_items(parent_segment_header.as_slice()))
    };

    {
        // Not enough shards with contents
        let mut pieces = empty_segment(0);
        pieces[RecordedHistorySegment::NUM_RAW_RECORDS - 1].take();
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces)
            .err();

        assert_matches!(
            result,
            Some(ReconstructorError::DataShardsReconstruction(_))
        );
    }

    {
        // Garbage data
        let mut garbage = vec![0; RecordedHistorySegment::SIZE];
        rng.fill_bytes(&mut garbage);
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(garbage))
            .err();

        assert_matches!(
            result,
            Some(
                ReconstructorError::UnknownItemKind { kind: _ }
                    | ReconstructorError::TruncatedItem { kind: _ }
                    | ReconstructorError::NonZeroPadding
                    | ReconstructorError::InvalidBlockStart {
                        bytes: _,
                        block_size: _
                    }
            )
        );
    }

    for (segment_indices, unexpected_segment_index) in [
        // Skipped segment
        (&[0][..], 2),
        (&[0, 1], 3),
        // The same segment again
        (&[0, 1], 1),
        // The first segment has no parent segment header, but still can't be added twice
        (&[0], 0),
        // The first segment can't follow other segments either
        (&[1], 0),
    ] {
        let mut reconstructor = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE);
        for &segment_index in segment_indices {
            (reconstructor, _) = reconstructor
                .add_segment(&empty_segment(segment_index))
                .unwrap();
        }

        let result = reconstructor
            .add_segment(&empty_segment(unexpected_segment_index))
            .err();

        assert_eq!(
            result,
            Some(ReconstructorError::IncorrectSegmentOrder {
                expected_segment_index: LocalSegmentIndex::from(
                    segment_indices.last().unwrap() + 1
                ),
                actual_segment_index: LocalSegmentIndex::from(unexpected_segment_index)
            })
        );
    }
}

#[test]
fn blocks_completed_at_segment_end() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();
    let mut archiver = TestArchiver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    // Block bytes that fit into a segment with a parent segment header and a single block item
    let segment_block_bytes =
        RecordedHistorySegment::SIZE - PARENT_SEGMENT_HEADER_ITEM_SIZE - BLOCK_ITEM_OVERHEAD;
    // Block bytes that fit into a segment with a parent segment header and a single block
    // continuation item
    let segment_continuation_bytes = RecordedHistorySegment::SIZE
        - PARENT_SEGMENT_HEADER_ITEM_SIZE
        - BLOCK_CONTINUATION_ITEM_OVERHEAD;
    // Block that fits into the segment fully
    let block_0 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 2];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    let block_1_bytes_in_segment_0 =
        RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD * 2 - block_0.len();
    // Block that fills the rest of the first segment and the whole second and third segments
    let block_1 = {
        let mut block = vec![0u8; block_1_bytes_in_segment_0 + segment_continuation_bytes * 2];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that fills the whole fourth segment
    let block_2 = {
        let mut block = vec![0u8; segment_block_bytes];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that fits into the fifth segment fully
    let block_3 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE / 2];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    // Block that overflows into the next segment
    let block_4 = {
        let mut block = vec![0u8; RecordedHistorySegment::SIZE];
        rng.fill_bytes(block.as_mut_slice());
        block
    };
    let archived_segments = [&block_0, &block_1, &block_2, &block_3, &block_4]
        .into_iter()
        .flat_map(|block| archiver.add_block(block, Vec::new()).archived_segments)
        .collect::<Vec<_>>();

    let partial = |archived_bytes: usize| {
        ArchivedBlockProgress::new_partial(
            NonZeroU32::new(u32::try_from(archived_bytes).unwrap()).unwrap(),
        )
    };

    // Third and fourth segments end exactly with the end of a block
    assert_eq!(
        archived_segments
            .iter()
            .map(|archived_segment| {
                let LastArchivedBlock {
                    number,
                    archived_progress,
                } = archived_segment.segment_header.last_archived_block;

                (number.as_inner(), archived_progress)
            })
            .collect::<Vec<_>>(),
        vec![
            (BlockNumber::from(1), partial(block_1_bytes_in_segment_0)),
            (
                BlockNumber::from(1),
                partial(block_1_bytes_in_segment_0 + segment_continuation_bytes)
            ),
            (BlockNumber::from(1), ArchivedBlockProgress::new_complete()),
            (BlockNumber::from(2), ArchivedBlockProgress::new_complete()),
            (
                BlockNumber::from(4),
                partial(segment_block_bytes - BLOCK_ITEM_OVERHEAD - block_3.len())
            ),
        ]
    );

    let mut reconstructor = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE);

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[0].pieces))
            .unwrap();

        // Only first block fits
        assert_blocks(&contents.blocks, &[(0, &block_0)]);
    }

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[1].pieces))
            .unwrap();

        // Second block continues here
        assert_blocks(&contents.blocks, &[]);

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[1].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert_blocks(&contents.blocks, &[]);
    }

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[2].pieces))
            .unwrap();

        // Second block ends exactly with the third segment
        assert_blocks(&contents.blocks, &[(1, &block_1)]);

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[2].pieces))
            .unwrap();

        // Nothing is fully contained here
        assert_blocks(&contents.blocks, &[]);
    }

    {
        let contents;
        (reconstructor, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[3].pieces))
            .unwrap();

        // Third block is fully contained
        assert_blocks(&contents.blocks, &[(2, &block_2)]);

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[3].pieces))
            .unwrap();

        assert_blocks(&contents.blocks, &[(2, &block_2)]);
    }

    {
        let (_, contents) = reconstructor
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[4].pieces))
            .unwrap();

        // Previous segment ended with a whole block, only fourth block is fully contained
        assert_blocks(&contents.blocks, &[(3, &block_3)]);

        let (_, contents) = Reconstructor::new(erasure_coding, MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[4].pieces))
            .unwrap();

        assert_blocks(&contents.blocks, &[(3, &block_3)]);
    }
}

#[test]
fn beacon_chain_genesis_segment_is_padded() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();

    for genesis_block_size in [
        // Small genesis block is followed by padding
        1024,
        // Genesis block that fills the segment exactly doesn't need padding
        RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD,
        // Large genesis block continues in the next segment without padding
        RecordedHistorySegment::SIZE * 3 / 2,
    ] {
        let genesis_block = {
            let mut block = vec![0u8; genesis_block_size];
            rng.fill_bytes(block.as_mut_slice());
            block
        };
        let mut archiver = TestArchiver::new(ShardIndex::BEACON_CHAIN, erasure_coding.clone());

        let archived_segments = archiver
            .add_block(&genesis_block, Vec::new())
            .archived_segments;

        assert_eq!(archived_segments.len(), 1, "{genesis_block_size}");

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&pieces_to_option_of_pieces(&archived_segments[0].pieces))
            .unwrap();

        if genesis_block_size < RecordedHistorySegment::SIZE {
            assert_blocks(&contents.blocks, &[(0, &genesis_block)]);
        } else {
            assert_blocks(&contents.blocks, &[]);
        }

        // Blocks after the genesis block are not followed by padding
        assert!(
            archiver
                .add_block(&[0u8; 1024], Vec::new())
                .archived_segments
                .is_empty(),
            "{genesis_block_size}"
        );
    }
}

#[test]
fn cloned_reconstructor() {
    let erasure_coding = ErasureCoding::new();
    let blocks = blocks_for_forging();

    // The first segment ends with the beginning of the first block
    let (reconstructor, _) = Reconstructor::new(erasure_coding, MAX_BLOCK_SIZE)
        .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
        .unwrap();
    let cloned_reconstructor = reconstructor.clone();

    // Both complete the first block with the next segment
    let segment_1 = segment_to_pieces(encode_items(&segment_1_items(&blocks, segment_header_0())));
    for reconstructor in [reconstructor, cloned_reconstructor] {
        let (_, contents) = reconstructor.add_segment(&segment_1).unwrap();

        assert_blocks(&contents.blocks, &[(0, &blocks[0]), (1, &blocks[1])]);
    }
}

#[test]
fn misplaced_parent_segment_header() {
    let erasure_coding = ErasureCoding::new();
    let blocks = blocks_for_forging();

    let items_1 = segment_1_items(&blocks, segment_header_0());
    let [
        parent_segment_header @ SegmentItem::ParentSegmentHeader(_),
        SegmentItem::BlockContinuation { bytes: _ },
        SegmentItem::Block { header: _, body: _ },
        SegmentItem::BlockStart {
            header_size: _,
            body_size: _,
            bytes: _,
        },
    ] = *items_1.as_slice()
    else {
        panic!("Unexpected layout of the second segment");
    };

    {
        let mut items = items_1.clone();
        items.swap(0, 1);

        // Parent segment header after another item
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&items)))
            .err();

        assert_eq!(
            result,
            Some(ReconstructorError::UnexpectedParentSegmentHeader)
        );
    }

    {
        // Padding instead of the second block
        let mut encoded_items = encode_items(&items_1[..2]);
        encoded_items.push(0);
        encoded_items.extend(encode_items(&items_1[3..]));

        // Padding extends to the end of the segment, so the third block after it is invalid
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encoded_items))
            .err();

        assert_eq!(result, Some(ReconstructorError::NonZeroPadding));
    }

    {
        let mut items = items_1;
        // Second parent segment header that replaces the second block, after the end of the first
        // block
        items[2] = parent_segment_header;

        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        let result = reconstructor
            .add_segment(&segment_to_pieces(encode_items(&items)))
            .err();

        assert_eq!(
            result,
            Some(ReconstructorError::UnexpectedParentSegmentHeader)
        );
    }
}

#[test]
fn invalid_segment_items() {
    let erasure_coding = ErasureCoding::new();
    let blocks = blocks_for_forging();

    let items_1 = segment_1_items(&blocks, segment_header_0());
    let SegmentItem::BlockContinuation {
        bytes: continuation_bytes,
    } = items_1[1]
    else {
        panic!("The second segment continues the first block");
    };

    // After another segment, a segment that doesn't start with a parent segment header is out of
    // order, even if its first item can't be decoded
    {
        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        let result = reconstructor.add_segment(&segment_to_pieces(vec![5])).err();

        assert_eq!(
            result,
            Some(ReconstructorError::IncorrectSegmentOrder {
                expected_segment_index: LocalSegmentIndex::ONE,
                actual_segment_index: LocalSegmentIndex::ZERO,
            })
        );
    }

    for (encoded_items, expected_error) in [
        (vec![5], ReconstructorError::UnknownItemKind { kind: 5 }),
        // Padding with a non-zero byte
        (
            [&[PADDING_KIND][..], &[1]].concat(),
            ReconstructorError::NonZeroPadding,
        ),
        // Block continuation doesn't fit into the segment
        (
            [&[BLOCK_CONTINUATION_KIND][..], &u32::MAX.to_le_bytes()].concat(),
            ReconstructorError::TruncatedItem {
                kind: BLOCK_CONTINUATION_KIND,
            },
        ),
        // Block header doesn't fit into the segment
        (
            [
                &[BLOCK_KIND][..],
                &u32::MAX.to_le_bytes(),
                &0_u32.to_le_bytes(),
            ]
            .concat(),
            ReconstructorError::TruncatedItem { kind: BLOCK_KIND },
        ),
        // Block start with all bytes of the block
        (
            [
                &[BLOCK_START_KIND][..],
                &1_u32.to_le_bytes(),
                &0_u32.to_le_bytes(),
            ]
            .concat(),
            ReconstructorError::InvalidBlockStart {
                bytes: RecordedHistorySegment::SIZE - BLOCK_ITEM_OVERHEAD,
                block_size: 1,
            },
        ),
    ] {
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encoded_items))
            .err();

        assert_eq!(result, Some(expected_error));
    }

    let continuation_bytes_too_large = [continuation_bytes, &[0]].concat();
    for (items, expected_error) in [
        // The second block without the end of the first block before it
        (
            vec![items_1[0], items_1[2]],
            ReconstructorError::MissingBlockContinuation,
        ),
        // The end of the first block with an extra byte
        (
            vec![
                items_1[0],
                SegmentItem::BlockContinuation {
                    bytes: &continuation_bytes_too_large,
                },
            ],
            ReconstructorError::BlockContinuationTooLarge {
                bytes: continuation_bytes_too_large.len(),
            },
        ),
    ] {
        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        let result = reconstructor
            .add_segment(&segment_to_pieces(encode_items(&items)))
            .err();

        assert_eq!(result, Some(expected_error));
    }
}

#[test]
fn segment_index_overflow() {
    let erasure_coding = ErasureCoding::new();
    let blocks = blocks_for_forging();
    let [_, block_1, ..] = &blocks;

    let items_1 = segment_1_items(&blocks, segment_header_0());
    let SegmentItem::ParentSegmentHeader(segment_header_0) = items_1[0] else {
        panic!("The second segment starts with a parent segment header");
    };
    let with_parent_segment_index = |parent_segment_index: u64| {
        let mut items = items_1.clone();
        items[0] = SegmentItem::ParentSegmentHeader(SegmentHeader {
            index: LocalSegmentIndex::from(parent_segment_index).into(),
            ..segment_header_0
        });
        segment_to_pieces(encode_items(&items))
    };

    {
        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        // Segment after the segment with the maximum index
        let result = reconstructor
            .clone()
            .add_segment(&with_parent_segment_index(u64::MAX))
            .err();

        assert_eq!(result, Some(ReconstructorError::SegmentIndexOverflow));

        // Segment with the maximum index
        let result = reconstructor
            .add_segment(&with_parent_segment_index(u64::MAX - 1))
            .err();

        assert_eq!(
            result,
            Some(ReconstructorError::IncorrectSegmentOrder {
                expected_segment_index: LocalSegmentIndex::ONE,
                actual_segment_index: LocalSegmentIndex::from(u64::MAX)
            })
        );
    }

    {
        // Segment after the segment with the maximum index
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&with_parent_segment_index(u64::MAX))
            .err();

        assert_eq!(result, Some(ReconstructorError::SegmentIndexOverflow));

        // Segment with the maximum index is fine on its own
        let (reconstructor, contents) = Reconstructor::new(erasure_coding, MAX_BLOCK_SIZE)
            .add_segment(&with_parent_segment_index(u64::MAX - 1))
            .unwrap();

        assert_blocks(&contents.blocks, &[(1, block_1)]);

        // But no segment can follow it
        let result = reconstructor
            .clone()
            .add_segment(&with_parent_segment_index(1))
            .err();

        assert_eq!(result, Some(ReconstructorError::SegmentIndexOverflow));

        let result = reconstructor
            .add_segment(&with_parent_segment_index(u64::MAX))
            .err();

        assert_eq!(result, Some(ReconstructorError::SegmentIndexOverflow));
    }
}

#[test]
fn block_number_overflow() {
    let erasure_coding = ErasureCoding::new();
    let blocks = blocks_for_forging();
    let [block_0, block_1, ..] = &blocks;

    let segment_1 = segment_1_items(&blocks, segment_header_0());
    let SegmentItem::ParentSegmentHeader(segment_header_0) = segment_1[0] else {
        panic!("The second segment starts with a parent segment header");
    };
    // The second segment without the second block, such that the third block starts right after
    // the end of the first block (and extends to the end of the segment with padding)
    let segment_1_without_block_1 = {
        let mut items = segment_1.clone();
        items.remove(2);
        items
    };
    let with_last_archived_block =
        |items: &[SegmentItem<'_>],
         last_archived_block_number: u64,
         archived_progress: ArchivedBlockProgress| {
            let mut items = items.to_vec();
            items[0] = SegmentItem::ParentSegmentHeader(SegmentHeader {
                last_archived_block: LastArchivedBlock {
                    number: BlockNumber::from(last_archived_block_number).into(),
                    archived_progress,
                },
                ..segment_header_0
            });
            segment_to_pieces(encode_items(&items))
        };
    let partial_progress = segment_header_0.last_archived_block.archived_progress;
    let complete_progress = ArchivedBlockProgress::new_complete();

    for archived_progress in [partial_progress, complete_progress] {
        // The second block is numbered right after the last archived block, and neither it nor
        // the number after it may be larger than the maximum
        for last_archived_block_number in [u64::MAX, u64::MAX - 1] {
            let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
                .add_segment(&with_last_archived_block(
                    &segment_1,
                    last_archived_block_number,
                    archived_progress,
                ))
                .err();

            assert_eq!(result, Some(ReconstructorError::BlockNumberOverflow));
        }

        // The number after the second block is the maximum
        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&with_last_archived_block(
                &segment_1,
                u64::MAX - 2,
                archived_progress,
            ))
            .unwrap();

        assert_blocks(&contents.blocks, &[(u64::MAX - 1, block_1)]);

        // Without the second block, the third block that starts in this segment is numbered right
        // after the last archived block, and that number may be the maximum
        let result = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&with_last_archived_block(
                &segment_1_without_block_1,
                u64::MAX,
                archived_progress,
            ))
            .err();

        assert_eq!(result, Some(ReconstructorError::BlockNumberOverflow));

        let (_, contents) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&with_last_archived_block(
                &segment_1_without_block_1,
                u64::MAX - 1,
                archived_progress,
            ))
            .unwrap();

        assert_blocks(&contents.blocks, &[]);
    }

    // The first block is completed in this segment with the number of the last archived block,
    // followed by the second block
    for last_archived_block_number in [u64::MAX, u64::MAX - 1] {
        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        let result = reconstructor
            .add_segment(&with_last_archived_block(
                &segment_1,
                last_archived_block_number,
                partial_progress,
            ))
            .err();

        assert_eq!(result, Some(ReconstructorError::BlockNumberOverflow));
    }

    {
        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        // The number after the second block that follows the first block is the maximum
        let (_, contents) = reconstructor
            .add_segment(&with_last_archived_block(
                &segment_1,
                u64::MAX - 2,
                partial_progress,
            ))
            .unwrap();

        assert_blocks(
            &contents.blocks,
            &[(u64::MAX - 2, block_0), (u64::MAX - 1, block_1)],
        );
    }

    {
        let (reconstructor, _) = Reconstructor::new(erasure_coding.clone(), MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        // The first block has the maximum number, so the third block that starts right after it
        // can't be numbered
        let result = reconstructor
            .add_segment(&with_last_archived_block(
                &segment_1_without_block_1,
                u64::MAX,
                partial_progress,
            ))
            .err();

        assert_eq!(result, Some(ReconstructorError::BlockNumberOverflow));
    }

    {
        let (reconstructor, _) = Reconstructor::new(erasure_coding, MAX_BLOCK_SIZE)
            .add_segment(&segment_to_pieces(encode_items(&segment_0_items(&blocks))))
            .unwrap();

        // The third block that starts right after the first block has the maximum number
        let (_, contents) = reconstructor
            .add_segment(&with_last_archived_block(
                &segment_1_without_block_1,
                u64::MAX - 1,
                partial_progress,
            ))
            .unwrap();

        assert_blocks(&contents.blocks, &[(u64::MAX - 1, block_0)]);
    }
}

#[test]
fn block_too_large() {
    let erasure_coding = ErasureCoding::new();
    let blocks = blocks_for_forging();
    let items_1 = segment_1_items(&blocks, segment_header_0());
    // Blocks of the second segment, with the size of the third block that starts there as the limit
    let [_, _, block_2] = &blocks;
    let max_block_size = u32::try_from(block_2.len()).unwrap();
    let pieces_without_parent_segment_header = segment_to_pieces(encode_items(&items_1[2..]));

    let (_, contents) = Reconstructor::new(erasure_coding.clone(), max_block_size)
        .add_segment(&pieces_without_parent_segment_header)
        .unwrap();
    assert_blocks(&contents.blocks, &[(0, &blocks[1])]);

    // The beginning of the third block is rejected before memory is allocated for the whole block
    let result = Reconstructor::new(erasure_coding.clone(), max_block_size - 1)
        .add_segment(&pieces_without_parent_segment_header)
        .err();
    assert_eq!(
        result,
        Some(ReconstructorError::BlockTooLarge {
            block_size: u64::from(max_block_size),
            max_block_size: max_block_size - 1,
        })
    );

    // Whole blocks are rejected too
    let max_block_size = u32::try_from(blocks[1].len()).unwrap() - 1;
    let result = Reconstructor::new(erasure_coding, max_block_size)
        .add_segment(&pieces_without_parent_segment_header)
        .err();
    assert_eq!(
        result,
        Some(ReconstructorError::BlockTooLarge {
            block_size: u64::from(max_block_size) + 1,
            max_block_size,
        })
    );
}
