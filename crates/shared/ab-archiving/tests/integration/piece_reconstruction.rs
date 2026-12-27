use crate::test_utils::{TestSegmentDeriver, limit_parallelism, random_block};
use ab_archiving::piece_reconstructor::{PiecesReconstructor, ReconstructorError};
use ab_core_primitives::pieces::{Piece, PiecePosition};
use ab_core_primitives::segments::{ArchivedHistorySegment, RecordedHistorySegment};
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use chacha20::ChaCha8Rng;
use chacha20::rand_core::SeedableRng;
use core::assert_matches;

const TEST_SHARD_INDEX: ShardIndex = ShardIndex::new(ShardIndex::MAX_SHARD_INDEX - 1).unwrap();

fn pieces_to_option_of_pieces(pieces: &ArchivedHistorySegment) -> Vec<Option<Piece>> {
    pieces.pieces().map(Some).collect()
}

/// Pieces of the first segment of a shard with random data
fn random_segment(erasure_coding: &ErasureCoding) -> ArchivedHistorySegment {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let mut segment_deriver = TestSegmentDeriver::new(TEST_SHARD_INDEX, erasure_coding.clone());
    // Block that fills the segment fully
    let derived_segments =
        segment_deriver.add_block(&random_block(&mut rng, RecordedHistorySegment::SIZE));

    assert_eq!(derived_segments.len(), 1);

    derived_segments.into_iter().next().unwrap().pieces
}

#[test]
fn segment_reconstruction_works() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();
    let pieces = random_segment(&erasure_coding);

    let mut maybe_pieces = pieces_to_option_of_pieces(&pieces);

    assert_eq!(maybe_pieces.len(), ArchivedHistorySegment::NUM_PIECES);

    // Remove some pieces from the array
    maybe_pieces
        .iter_mut()
        .skip(100)
        .take(30)
        .for_each(|piece| {
            piece.take();
        });

    let reconstructor = PiecesReconstructor::new(erasure_coding);

    let flat_pieces = reconstructor.reconstruct_segment(&maybe_pieces).unwrap();

    assert_eq!(flat_pieces.len(), ArchivedHistorySegment::NUM_PIECES);
    pieces.iter().zip(flat_pieces.iter()).enumerate().for_each(
        |(position, (original_piece, reconstructed_piece))| {
            assert_eq!(
                original_piece, reconstructed_piece,
                "Piece position {position}"
            );
        },
    );
}

#[test]
fn piece_reconstruction_works() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();
    let pieces = random_segment(&erasure_coding);

    let mut maybe_pieces = pieces_to_option_of_pieces(&pieces);

    assert_eq!(maybe_pieces.len(), ArchivedHistorySegment::NUM_PIECES);

    // Remove some pieces from the vector, both source and parity
    let missing_positions = 120..130;
    for piece in &mut maybe_pieces[missing_positions.clone()] {
        piece.take();
    }

    let reconstructor = PiecesReconstructor::new(erasure_coding);

    // The whole segment is reconstructed for each piece, so only do it for one source and one
    // parity piece
    for missing_position in [missing_positions.start, missing_positions.end - 1] {
        let piece_position = PiecePosition::from(u8::try_from(missing_position).unwrap());
        let reconstructed_piece = reconstructor
            .reconstruct_piece(&maybe_pieces, piece_position)
            .unwrap();

        assert!(
            pieces[piece_position] == *reconstructed_piece,
            "Piece position {piece_position}"
        );
    }
}

#[test]
fn segment_reconstruction_from_parity_pieces_works() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();
    let pieces = random_segment(&erasure_coding);

    let mut maybe_pieces = pieces_to_option_of_pieces(&pieces);

    // Remove all source pieces, leaving only parity pieces
    maybe_pieces
        .iter_mut()
        .take(RecordedHistorySegment::NUM_RAW_RECORDS)
        .for_each(|piece| {
            piece.take();
        });

    let reconstructor = PiecesReconstructor::new(erasure_coding);

    let flat_pieces = reconstructor.reconstruct_segment(&maybe_pieces).unwrap();

    assert_eq!(flat_pieces.len(), ArchivedHistorySegment::NUM_PIECES);
    pieces.iter().zip(flat_pieces.iter()).enumerate().for_each(
        |(position, (original_piece, reconstructed_piece))| {
            assert!(
                original_piece == reconstructed_piece,
                "Piece position {position}"
            );
        },
    );
}

#[test]
fn piece_reconstruction_from_parity_pieces_works() {
    let _parallelism_limit = limit_parallelism();
    let erasure_coding = ErasureCoding::new();
    let pieces = random_segment(&erasure_coding);

    let mut maybe_pieces = pieces_to_option_of_pieces(&pieces);

    // Remove all source pieces, leaving only parity pieces
    let missing_pieces = maybe_pieces
        .iter_mut()
        .take(RecordedHistorySegment::NUM_RAW_RECORDS)
        .map(|piece| piece.take().unwrap())
        .collect::<Vec<_>>();

    let reconstructor = PiecesReconstructor::new(erasure_coding);

    for missing_piece_position in [0, RecordedHistorySegment::NUM_RAW_RECORDS - 1] {
        let reconstructed_piece = reconstructor
            .reconstruct_piece(
                &maybe_pieces,
                PiecePosition::from(u8::try_from(missing_piece_position).unwrap()),
            )
            .unwrap();

        assert!(
            missing_pieces[missing_piece_position] == reconstructed_piece,
            "Piece position {missing_piece_position}"
        );
    }
}

#[test]
fn segment_reconstruction_fails() {
    let erasure_coding = ErasureCoding::new();
    let reconstructor = PiecesReconstructor::new(erasure_coding.clone());

    let pieces = vec![None];
    let result = reconstructor.reconstruct_segment(&pieces);

    assert_matches!(
        result.unwrap_err(),
        ReconstructorError::NotEnoughShards { num_shards: 1 }
    );
}

#[test]
fn piece_reconstruction_fails() {
    let erasure_coding = ErasureCoding::new();
    let reconstructor = PiecesReconstructor::new(erasure_coding.clone());

    let pieces = vec![None];
    let result = reconstructor.reconstruct_piece(&pieces, PiecePosition::from(0));

    assert_matches!(
        result.unwrap_err(),
        ReconstructorError::NotEnoughShards { num_shards: 1 }
    );
}
