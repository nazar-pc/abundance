use ab_archiving::piece_reconstructor::{PiecesReconstructor, ReconstructorError};
use ab_core_primitives::segments::{ArchivedHistorySegment, SegmentIndex};
use ab_data_retrieval::piece_getter::PieceGetter;
use ab_data_retrieval::segment_downloading::{
    SEGMENT_DOWNLOAD_RETRIES, SEGMENT_DOWNLOAD_RETRY_DELAY, SegmentDownloadingError,
    download_segment_pieces,
};
use ab_erasure_coding::ErasureCoding;
use async_lock::SemaphoreGuardArc;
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

/// Recovers all pieces of a segment from any half of them.
///
/// Pieces are not checked here: `piece_getter` only returns pieces from trusted sources (the
/// farmer's own cache and its node) or pieces it has checked against segment roots, so the
/// recovered pieces are not checked against the segment root either.
///
/// `permit` is moved into the job that reconstructs the segment and returned with the segment, so
/// it is held as long as the segment is being reconstructed, even if this future is dropped.
pub(crate) async fn recover_segment<PG>(
    piece_getter: &PG,
    erasure_coding: ErasureCoding,
    segment_index: SegmentIndex,
    permit: SemaphoreGuardArc,
) -> Result<(ArchivedHistorySegment, SemaphoreGuardArc), SegmentReconstructionError>
where
    PG: PieceGetter + Send + Sync,
{
    info!(%segment_index, "Recovering segment...");

    let segment_pieces = download_segment_pieces(
        segment_index,
        piece_getter,
        SEGMENT_DOWNLOAD_RETRIES,
        Some(SEGMENT_DOWNLOAD_RETRY_DELAY),
    )
    .await?;

    let result = tokio::task::spawn_blocking(move || {
        let reconstructor = PiecesReconstructor::new(erasure_coding);

        reconstructor
            .reconstruct_segment(segment_pieces.as_slice())
            .map(|segment| (segment, permit))
    })
    .await??;

    info!(%segment_index, "Recovering segment succeeded.");

    Ok(result)
}
