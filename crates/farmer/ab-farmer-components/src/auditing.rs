//! Auditing utilities
//!
//! There is a way to both audit a single sector (primarily helpful for testing purposes) and the
//! whole plot (which is heavily parallelized and much more efficient) created by functions in
//! [`plotting`](crate::plotting) module earlier.

use crate::farm_commitments::FarmCommitments;
use crate::proving::SolutionCandidates;
use crate::sector::{SectorContentsMap, SectorMetadataChecksummed, sector_size};
use crate::{ReadAtOffset, ReadAtSync};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::RecordChunk;
use ab_core_primitives::sectors::{SBucket, SectorId, SectorIndex, SectorSlotChallenge};
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionDistance, SolutionRange};
use ab_direct_io_file::OwnedPages;
use ab_io_type::trivial_type::TrivialType;
use cast_as::CastFrom;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{io, mem};
use thiserror::Error;

/// Errors that happen during auditing
#[derive(Debug, Error)]
pub enum AuditingError {
    /// Failed read s-bucket
    #[error("Failed read s-bucket {s_bucket_audit_index} of sector {sector_index}: {error}")]
    SBucketReading {
        /// Sector index
        sector_index: SectorIndex,
        /// S-bucket audit index
        s_bucket_audit_index: SBucket,
        /// Low-level error
        error: io::Error,
    },
    /// None of the s-buckets could be read, so the problem is with the whole plot rather than with
    /// individual sectors
    #[error("Failed to read s-buckets of all audited sectors: {error}")]
    PlotReading {
        /// Low-level error of one of the sectors
        error: io::Error,
    },
}

impl AuditingError {
    /// Whether this error is fatal and makes farm unusable
    pub fn is_fatal(&self) -> bool {
        #[expect(
            clippy::rest_pattern_accessible_field,
            reason = "Do not care about fields"
        )]
        match self {
            // Storage may fail to read old data of a sector, while it works otherwise, replotting
            // the sector writes new data
            AuditingError::SBucketReading { .. } => false,
            AuditingError::PlotReading { .. } => true,
        }
    }
}

/// Result of sector audit
#[derive(Debug, Clone)]
pub struct AuditResult<'a, Sector> {
    /// Sector index
    pub sector_index: SectorIndex,
    /// Solution candidates
    pub solution_candidates: SolutionCandidates<'a, Sector>,
}

/// Result of audit of a single sector of the plot, see [`audit_plot_sync()`]
#[derive(Debug)]
pub struct PlotSectorAuditResult<'a, Plot> {
    /// Sector index
    pub sector_index: SectorIndex,
    /// Solution candidates or an error if the sector failed to be read
    pub solution_candidates: Result<SolutionCandidates<'a, ReadAtOffset<'a, Plot>>, AuditingError>,
}

/// Chunk candidate, contains one or more winning audit chunks
#[derive(Debug, Clone)]
pub(crate) struct ChunkCandidate {
    /// Chunk offset within s-bucket
    pub(crate) chunk_offset: u32,
    /// Solution distance of this chunk, which can be used to prioritize higher quality solutions
    pub(crate) solution_distance: SolutionDistance,
}

/// Audit a single sector and generate a stream of solutions.
///
/// This is primarily helpful in test environment, prefer [`audit_plot_sync`] for auditing real
/// plots.
pub fn audit_sector_sync<'a, Sector>(
    farm_commitments: &'a FarmCommitments,
    shard_rotation_index: ShardRotationIndex,
    global_challenge: &Blake3Hash,
    solution_range: SolutionRange,
    pieces_in_sector: u16,
    sector: Sector,
    sector_metadata: &'a SectorMetadataChecksummed,
) -> Result<Option<AuditResult<'a, Sector>>, AuditingError>
where
    Sector: ReadAtSync + 'a,
{
    let SectorAuditingDetails {
        sector_id,
        sector_slot_challenge,
        s_bucket_audit_index,
        s_bucket_audit_size,
        s_bucket_audit_offset_in_sector,
    } = collect_sector_auditing_details(
        farm_commitments,
        global_challenge,
        pieces_in_sector,
        sector_metadata,
    );

    let s_bucket = sector
        .read_at(
            OwnedPages::EMPTY,
            s_bucket_audit_size,
            s_bucket_audit_offset_in_sector,
        )
        .map_err(|error| AuditingError::SBucketReading {
            sector_index: sector_metadata.sector_index,
            s_bucket_audit_index,
            error: error.into(),
        })?;

    let Some(winning_chunks) = map_winning_chunks(
        &s_bucket,
        global_challenge,
        &sector_slot_challenge,
        solution_range,
    ) else {
        return Ok(None);
    };

    Ok(Some(AuditResult {
        sector_index: sector_metadata.sector_index,
        solution_candidates: SolutionCandidates::new(
            sector_id,
            farm_commitments,
            shard_rotation_index,
            s_bucket_audit_index,
            pieces_in_sector,
            sector,
            sector_metadata,
            winning_chunks.into(),
        ),
    }))
}

/// Audit the whole plot and generate streams of results.
///
/// Results are only returned for sectors with solution candidates that might be converted into
/// solutions (but will not necessarily succeed, auditing only does quick checks and can't know for
/// sure) and for sectors that failed to be read.
///
/// Plot is assumed to contain concatenated series of sectors as created by functions in
/// [`plotting`](crate::plotting) module earlier, sectors whose metadata is `None` are not plotted
/// and are skipped.
///
/// A sector that failed to be read doesn't affect results of other sectors, but if none of the
/// sectors could be read, then [`AuditingError::PlotReading`] is returned for the whole plot.
pub fn audit_plot_sync<'a, Plot>(
    farm_commitments: &'a FarmCommitments,
    shard_rotation_index: ShardRotationIndex,
    global_challenge: &Blake3Hash,
    solution_range: SolutionRange,
    pieces_in_sector: u16,
    plot: &'a Plot,
    sectors_metadata: &'a [Option<SectorMetadataChecksummed>],
) -> Result<Vec<PlotSectorAuditResult<'a, Plot>>, AuditingError>
where
    Plot: ReadAtSync + 'a,
{
    let any_sector_read = AtomicBool::new(false);

    // Create auditing info for all plotted sectors in parallel
    let mut audit_results = sectors_metadata
        .par_iter()
        .filter_map(Option::as_ref)
        .map(|sector_metadata| {
            (
                collect_sector_auditing_details(
                    farm_commitments,
                    global_challenge,
                    pieces_in_sector,
                    sector_metadata,
                ),
                sector_metadata,
            )
        })
        // Read s-buckets of all sectors, map to winning chunks and then to audit results, all in
        // parallel, reusing a buffer for reads within each rayon job
        .map_init(
            || OwnedPages::EMPTY,
            |buffer, (sector_auditing_info, sector_metadata)| {
                if sector_auditing_info.s_bucket_audit_size == 0 {
                    // S-bucket is empty
                    return None;
                }

                let sector_index = sector_metadata.sector_index;
                let sector = plot.offset(
                    u64::from(sector_index) * u64::cast_from(sector_size(pieces_in_sector)),
                );

                let s_bucket = match sector.read_at(
                    mem::take(buffer),
                    sector_auditing_info.s_bucket_audit_size,
                    sector_auditing_info.s_bucket_audit_offset_in_sector,
                ) {
                    Ok(s_bucket) => s_bucket,
                    Err(error) => {
                        *buffer = error.buffer;
                        return Some(PlotSectorAuditResult {
                            sector_index,
                            solution_candidates: Err(AuditingError::SBucketReading {
                                sector_index,
                                s_bucket_audit_index: sector_auditing_info.s_bucket_audit_index,
                                error: error.error.into(),
                            }),
                        });
                    }
                };
                any_sector_read.store(true, Ordering::Relaxed);

                let maybe_winning_chunks = map_winning_chunks(
                    &s_bucket,
                    global_challenge,
                    &sector_auditing_info.sector_slot_challenge,
                    solution_range,
                );
                *buffer = s_bucket.into_empty();
                let winning_chunks = maybe_winning_chunks?;

                Some(PlotSectorAuditResult {
                    sector_index,
                    solution_candidates: Ok(SolutionCandidates::new(
                        sector_auditing_info.sector_id,
                        farm_commitments,
                        shard_rotation_index,
                        sector_auditing_info.s_bucket_audit_index,
                        pieces_in_sector,
                        sector,
                        sector_metadata,
                        winning_chunks.into(),
                    )),
                })
            },
        )
        .flatten_iter()
        .collect::<Vec<_>>();

    // There are only errors if nothing was read
    if !any_sector_read.into_inner()
        && let Some(PlotSectorAuditResult {
            sector_index: _,
            solution_candidates:
                Err(AuditingError::SBucketReading {
                    sector_index: _,
                    s_bucket_audit_index: _,
                    error,
                }),
        }) = audit_results.pop()
    {
        return Err(AuditingError::PlotReading { error });
    }

    Ok(audit_results)
}

struct SectorAuditingDetails {
    sector_id: SectorId,
    sector_slot_challenge: SectorSlotChallenge,
    s_bucket_audit_index: SBucket,
    /// Size in bytes
    s_bucket_audit_size: u32,
    /// Offset in bytes
    s_bucket_audit_offset_in_sector: u64,
}

fn collect_sector_auditing_details(
    farm_commitments: &FarmCommitments,
    global_challenge: &Blake3Hash,
    pieces_in_sector: u16,
    sector_metadata: &SectorMetadataChecksummed,
) -> SectorAuditingDetails {
    let sector_id = SectorId::new(
        &farm_commitments.farm_commitments_root(),
        sector_metadata.sector_index,
        sector_metadata.history_size,
    );

    let sector_slot_challenge = sector_id.derive_sector_slot_challenge(global_challenge);
    let s_bucket_audit_index = sector_slot_challenge.s_bucket_audit_index();
    let s_bucket_audit_size = <RecordChunk as TrivialType>::SIZE
        * u32::from(sector_metadata.s_bucket_sizes[usize::from(s_bucket_audit_index)]);
    let s_bucket_audit_offset = u64::cast_from(RecordChunk::SIZE)
        * sector_metadata
            .s_bucket_sizes
            .iter()
            .take(s_bucket_audit_index.into())
            .copied()
            .map(u64::from)
            .sum::<u64>();

    let sector_contents_map_size = SectorContentsMap::encoded_size(pieces_in_sector);

    let s_bucket_audit_offset_in_sector =
        u64::from(sector_contents_map_size) + s_bucket_audit_offset;

    SectorAuditingDetails {
        sector_id,
        sector_slot_challenge,
        s_bucket_audit_index,
        s_bucket_audit_size,
        s_bucket_audit_offset_in_sector,
    }
}

/// Map all winning chunks
fn map_winning_chunks(
    s_bucket: &[u8],
    global_challenge: &Blake3Hash,
    sector_slot_challenge: &SectorSlotChallenge,
    solution_range: SolutionRange,
) -> Option<Vec<ChunkCandidate>> {
    // Map all winning chunks
    let mut chunk_candidates = s_bucket
        .as_chunks::<{ RecordChunk::SIZE }>()
        .0
        .iter()
        .enumerate()
        .filter_map(|(chunk_offset, chunk)| {
            let solution_distance =
                SolutionDistance::calculate(global_challenge, chunk, sector_slot_challenge);
            solution_distance
                .is_within(solution_range)
                .then(|| ChunkCandidate {
                    chunk_offset: u32::try_from(chunk_offset)
                        .expect("Number of chunks in an s-bucket is `u16`; qed"),
                    solution_distance,
                })
        })
        .collect::<Vec<_>>();

    // Check if there are any solutions possible
    if chunk_candidates.is_empty() {
        return None;
    }

    chunk_candidates.sort_by_key(|chunk_candidate| chunk_candidate.solution_distance);

    Some(chunk_candidates)
}
