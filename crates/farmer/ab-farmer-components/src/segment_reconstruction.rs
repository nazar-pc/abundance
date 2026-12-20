use ab_archiving::piece_reconstructor::{PiecesReconstructor, ReconstructorError};
use ab_core_primitives::pieces::{Piece, PieceIndex};
use ab_data_retrieval::piece_getter::PieceGetter;
use ab_data_retrieval::segment_downloading::{
    SEGMENT_DOWNLOAD_RETRIES, SEGMENT_DOWNLOAD_RETRY_DELAY, SegmentDownloadingError,
    download_segment_pieces,
};
use ab_erasure_coding::ErasureCoding;
use thiserror::Error;
use tokio::task::JoinError;
use tracing::info;

#[derive(Debug, Error)]
pub(crate) enum SegmentReconstructionError {
    /// Segment downloading failed
    #[error("Segment downloading failed: {0}")]
    SegmentDownloadingFailed(#[from] SegmentDownloadingError),

    /// Internal piece retrieval process failed
    #[error("Piece reconstruction failed: {0}")]
    ReconstructionFailed(#[from] ReconstructorError),

    /// Join error
    #[error("Join error: {0}")]
    JoinError(#[from] JoinError),
}

/// Recovers a missing piece from other pieces of its segment.
///
/// Pieces are not checked here: `piece_getter` only returns pieces from trusted sources (the
/// farmer's own cache and its node) or pieces it has checked against segment roots, so the
/// recovered piece is not checked against the segment root either.
pub(crate) async fn recover_missing_piece<PG>(
    piece_getter: &PG,
    erasure_coding: ErasureCoding,
    missing_piece_index: PieceIndex,
) -> Result<Piece, SegmentReconstructionError>
where
    PG: PieceGetter + Send + Sync,
{
    info!(%missing_piece_index, "Recovering missing piece...");
    let segment_index = missing_piece_index.segment_index();
    let position = missing_piece_index.position();

    let segment_pieces = download_segment_pieces(
        segment_index,
        piece_getter,
        SEGMENT_DOWNLOAD_RETRIES,
        Some(SEGMENT_DOWNLOAD_RETRY_DELAY),
    )
    .await?;

    let result = tokio::task::spawn_blocking(move || {
        let reconstructor = PiecesReconstructor::new(erasure_coding);

        reconstructor.reconstruct_piece(segment_pieces.as_slice(), position)
    })
    .await??;

    info!(%missing_piece_index, "Recovering missing piece succeeded.");

    Ok(result)
}
