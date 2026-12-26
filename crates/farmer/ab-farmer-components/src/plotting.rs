//! Plotting utilities
//!
//! This module contains functions and data structures that can be used for plotting purposes
//! (primarily with CPU).
//!
//! Plotted sectors can be written to plot and later [`read`](crate::reading) and/or
//! [`audited`](crate::auditing)/[`proven`](crate::proving) using other modules of this crate.

use crate::FarmerProtocolInfo;
use crate::sector::{
    FoundProofs, RawSector, RecordMetadata, SectorContentsMap, SectorMetadata,
    SectorMetadataChecksummed, sector_padding_size, sector_record_chunks_size,
    sector_record_metadata_size, sector_size,
};
use crate::segment_reconstruction::recover_segment;
use ab_aligned_buffer::alignment::Align4096;
use ab_aligned_buffer::{AllocationError, OwnedAlignedBuffer};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{InnerPiece, PieceIndex, PieceOffset, Record, RecordChunk};
use ab_core_primitives::pos::PosSeed;
use ab_core_primitives::sectors::{SBucket, SectorId, SectorIndex};
use ab_core_primitives::segments::{ArchivedHistorySegment, HistorySize, SegmentIndex};
use ab_core_primitives::solutions::FarmCommitmentsRoot;
use ab_data_retrieval::piece_getter::PieceGetter;
use ab_erasure_coding::ErasureCoding;
use ab_io_type::trivial_type::TrivialType;
use ab_proof_of_space::{Table, TableGenerator};
use async_lock::{Mutex as AsyncMutex, Semaphore, SemaphoreGuardArc};
use backon::{ExponentialBuilder, Retryable};
use cast_as::CastFrom;
use futures::stream::FuturesUnordered;
use futures::{StreamExt, select};
use parity_scale_codec::{Decode, Encode};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::simd::Simd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use thiserror::Error;
use tracing::{debug, trace, warn};

/// Information about sector that was plotted
#[derive(Debug, Clone, Encode, Decode)]
pub struct PlottedSector {
    /// Sector ID
    pub sector_id: SectorId,
    /// Sector index
    pub sector_index: SectorIndex,
    /// Sector metadata
    pub sector_metadata: SectorMetadataChecksummed,
    /// Indexes of pieces that were plotted
    pub piece_indexes: Vec<PieceIndex>,
}

impl PlottedSector {
    /// Create an instance for a sector described by `sector_metadata`, deriving its sector ID and
    /// the indexes of its pieces
    pub fn from_sector_metadata(
        farm_commitments_root: &FarmCommitmentsRoot,
        sector_metadata: SectorMetadataChecksummed,
        pieces_in_sector: u16,
        farmer_protocol_info: &FarmerProtocolInfo,
    ) -> Self {
        let sector_index = sector_metadata.sector_index;
        let history_size = sector_metadata.history_size;
        let sector_id = SectorId::new(farm_commitments_root, sector_index, history_size);

        let piece_indexes = (PieceOffset::ZERO..)
            .take(usize::from(pieces_in_sector))
            .map(|piece_offset| {
                sector_id.derive_piece_index(
                    piece_offset,
                    history_size,
                    farmer_protocol_info.max_pieces_in_sector,
                    farmer_protocol_info.recent_segments,
                    farmer_protocol_info.recent_history_fraction,
                )
            })
            .collect();

        Self {
            sector_id,
            sector_index,
            sector_metadata,
            piece_indexes,
        }
    }
}

/// Plotting status
#[derive(Debug, Error)]
pub enum PlottingError {
    /// Records encoder error
    #[error("Records encoder error: {error}")]
    RecordsEncoderError {
        /// Lower-level error
        error: anyhow::Error,
    },
    /// Records encoder returned sector contents map for a wrong number of records
    #[error(
        "Records encoder returned sector contents map for {provided} records, expected {expected}"
    )]
    BadSectorContentsMapSize {
        /// Number of records in the returned map
        provided: usize,
        /// Number of records in the sector
        expected: usize,
    },
    /// Records encoder marked a wrong number of chunks as used in a record
    #[error(
        "Records encoder marked {provided} chunks of record {piece_offset} as used, expected \
        {expected}"
    )]
    BadRecordChunksUsed {
        /// Piece offset of the record
        piece_offset: PieceOffset,
        /// Number of chunks marked as used
        provided: u32,
        /// Expected number of chunks
        expected: usize,
    },
    /// Failed to allocate sector output
    #[error("Failed to allocate sector output of {sector_size} bytes: {error}")]
    SectorAllocationFailed {
        /// Size of the sector
        sector_size: usize,
        /// Lower-level error
        error: AllocationError,
    },
    /// Bad sector output size
    #[error("Bad sector output size: provided {provided}, expected {expected}")]
    BadSectorOutputSize {
        /// Actual size
        provided: usize,
        /// Expected size
        expected: usize,
    },
    /// Can't recover missing piece
    #[error("Can't recover missing piece {piece_index}: {error}")]
    PieceRecoveryFailed {
        /// Piece index
        piece_index: PieceIndex,
        /// Lower-level error
        error: anyhow::Error,
    },
    /// Failed to retrieve piece
    #[error("Failed to retrieve pieces: {error}")]
    FailedToRetrievePieces {
        /// Lower-level error
        error: anyhow::Error,
    },
    /// Abort early
    #[error("Abort early")]
    AbortEarly,
}

/// Options for plotting a sector.
///
/// Sector output should be either empty (in which case it'll be resized to correct size
/// automatically) or correctly sized from the beginning or else error will be returned.
#[derive(Debug)]
pub struct PlotSectorOptions<'a, RE, PG> {
    /// Farm commitments root of the farm
    pub farm_commitments_root: &'a FarmCommitmentsRoot,
    /// Sector index
    pub sector_index: SectorIndex,
    /// Getter for pieces of archival history
    pub piece_getter: &'a PG,
    /// Farmer protocol info
    pub farmer_protocol_info: FarmerProtocolInfo,
    /// Erasure coding instance
    pub erasure_coding: &'a ErasureCoding,
    /// How many pieces should sector contain
    pub pieces_in_sector: u16,
    /// Where plotted sector should be written, buffer must either be empty (in which case it'll be
    /// resized to correct size automatically) or correctly sized from the beginning.
    ///
    /// Contents of the buffer are aligned to the page size, so the sector can be written to disk
    /// with direct I/O.
    pub sector_output: &'a mut OwnedAlignedBuffer<Align4096>,
    /// Semaphore for part of the plotting when farmer downloads new sector, allows to limit memory
    /// usage of the plotting process, permit will be held until the end of the plotting process
    pub downloading_semaphore: Option<Arc<Semaphore>>,
    /// Semaphore for recovering segments with pieces that can't be downloaded, see
    /// [`DownloadSectorOptions::recovery_semaphore`]
    pub recovery_semaphore: &'a Arc<Semaphore>,
    /// Semaphore for part of the plotting when farmer encodes downloaded sector, should typically
    /// allow one permit at a time for efficient CPU utilization
    pub encoding_semaphore: Option<&'a Semaphore>,
    /// Proof of space table generators
    pub records_encoder: &'a mut RE,
    /// Whether encoding should be aborted early
    pub abort_early: &'a AtomicBool,
}

/// Plot a single sector.
///
/// This is a convenient wrapper around [`download_sector`] and [`encode_sector`] functions.
///
/// NOTE: Even though this function is async, it has blocking code inside and must be running in a
/// separate thread in order to prevent blocking an executor.
pub async fn plot_sector<RE, PG>(
    options: PlotSectorOptions<'_, RE, PG>,
) -> Result<PlottedSector, PlottingError>
where
    RE: RecordsEncoder,
    PG: PieceGetter + Send + Sync,
{
    let PlotSectorOptions {
        farm_commitments_root,
        sector_index,
        piece_getter,
        farmer_protocol_info,
        erasure_coding,
        pieces_in_sector,
        sector_output,
        downloading_semaphore,
        recovery_semaphore,
        encoding_semaphore,
        records_encoder,
        abort_early,
    } = options;

    let _downloading_permit = match downloading_semaphore {
        Some(downloading_semaphore) => Some(downloading_semaphore.acquire_arc().await),
        None => None,
    };

    let download_sector_fut = download_sector(DownloadSectorOptions {
        farm_commitments_root,
        sector_index,
        piece_getter,
        farmer_protocol_info,
        erasure_coding,
        pieces_in_sector,
        recovery_semaphore,
    });

    let _encoding_permit = match encoding_semaphore {
        Some(encoding_semaphore) => Some(encoding_semaphore.acquire().await),
        None => None,
    };

    let encoded_sector = encode_sector(
        download_sector_fut.await?,
        EncodeSectorOptions::<RE> {
            sector_index,
            records_encoder,
            abort_early,
        },
    )?;

    write_sector(&encoded_sector, sector_output)?;

    Ok(encoded_sector.plotted_sector)
}

/// Opaque sector downloading result and ready for writing
#[derive(Debug)]
pub struct DownloadedSector {
    sector_id: SectorId,
    piece_indices: Vec<PieceIndex>,
    raw_sector: RawSector,
    history_size: HistorySize,
}

/// Options for sector downloading
#[derive(Debug)]
pub struct DownloadSectorOptions<'a, PG> {
    /// Farm commitments root of the farm
    pub farm_commitments_root: &'a FarmCommitmentsRoot,
    /// Sector index
    pub sector_index: SectorIndex,
    /// Getter for pieces of archival history
    pub piece_getter: &'a PG,
    /// Farmer protocol info
    pub farmer_protocol_info: FarmerProtocolInfo,
    /// Erasure coding instance
    pub erasure_coding: &'a ErasureCoding,
    /// How many pieces should sector contain
    pub pieces_in_sector: u16,
    /// Semaphore for recovering segments with pieces that can't be downloaded.
    ///
    /// Recovering a segment takes a lot of memory, so it is typically shared by all sectors that
    /// are downloaded concurrently and has one permit. A permit is held until the recovered
    /// segment is freed.
    pub recovery_semaphore: &'a Arc<Semaphore>,
}

/// Download sector for plotting.
///
/// This will identify necessary pieces and download them using provided piece getter, after which
/// they can be encoded using [`encode_sector`] and written to the plot.
pub async fn download_sector<PG>(
    options: DownloadSectorOptions<'_, PG>,
) -> Result<DownloadedSector, PlottingError>
where
    PG: PieceGetter + Send + Sync,
{
    let DownloadSectorOptions {
        farm_commitments_root,
        sector_index,
        piece_getter,
        farmer_protocol_info,
        erasure_coding,
        pieces_in_sector,
        recovery_semaphore,
    } = options;

    let sector_id = SectorId::new(
        farm_commitments_root,
        sector_index,
        farmer_protocol_info.history_size,
    );

    let piece_indices = (PieceOffset::ZERO..)
        .take(pieces_in_sector.into())
        .map(|piece_offset| {
            sector_id.derive_piece_index(
                piece_offset,
                farmer_protocol_info.history_size,
                farmer_protocol_info.max_pieces_in_sector,
                farmer_protocol_info.recent_segments,
                farmer_protocol_info.recent_history_fraction,
            )
        })
        .collect::<Vec<_>>();

    let raw_sector = {
        let mut raw_sector = RawSector::new(pieces_in_sector);
        let mut pieces_to_download =
            HashMap::<PieceIndex, Vec<_>>::with_capacity(usize::from(pieces_in_sector));
        for (piece_index, (record, metadata)) in piece_indices
            .iter()
            .copied()
            .zip(raw_sector.records.iter_mut().zip(&mut raw_sector.metadata))
        {
            pieces_to_download
                .entry(piece_index)
                .or_default()
                .push((record, metadata));
        }
        // This map will be mutated, removing piece indices we have already processed
        let pieces_to_download = AsyncMutex::new(pieces_to_download);

        (|| async {
            let mut pieces_to_download = pieces_to_download.lock().await;

            if let Err(error) = download_sector_internal(
                &mut pieces_to_download,
                piece_getter,
                erasure_coding,
                recovery_semaphore,
            )
            .await
            {
                warn!(
                    %sector_index,
                    %error,
                    %pieces_in_sector,
                    remaining_pieces = %pieces_to_download.len(),
                    "Sector downloading attempt failed, will retry later"
                );

                return Err(error);
            }

            debug!(%sector_index, "Sector downloaded successfully");

            Ok(())
        })
        .retry(
            ExponentialBuilder::default()
                .with_min_delay(Duration::from_secs(15))
                .with_max_delay(Duration::from_mins(10))
                // Try until we get a valid piece
                .without_max_times(),
        )
        .await?;

        raw_sector
    };

    Ok(DownloadedSector {
        sector_id,
        piece_indices,
        raw_sector,
        history_size: farmer_protocol_info.history_size,
    })
}

/// Records encoder for plotting purposes.
///
/// Each record is erasure coded and proofs of space are generated for it. The proofs must be the
/// ones that [`TableGenerator::create_proofs()`] returns for
/// `sector_id.derive_evaluation_seed(piece_offset)`, because reading and proving create them again
/// the same way. There are exactly [`Record::NUM_CHUNKS`] of them. The record is then replaced
/// with the chunks at the s-buckets of those proofs, each XORed with the hash of its proof, in
/// s-bucket order. The returned sector contents map has one entry per record with a bit set for
/// each of those s-buckets.
///
/// [`encode_sector()`] checks the number of entries and the number of bits in each entry, but not
/// which bits are set. Bits that don't match the proofs result in a sector that can't be read or
/// proven.
pub trait RecordsEncoder {
    /// Encode provided sector records.
    ///
    /// Encoding may stop early once `abort_early` is set. The returned map is not used in that
    /// case.
    fn encode_records(
        &mut self,
        sector_id: &SectorId,
        records: &mut [Record],
        abort_early: &AtomicBool,
    ) -> anyhow::Result<SectorContentsMap>;
}

/// CPU implementation of [`RecordsEncoder`]
#[derive(Debug)]
pub struct CpuRecordsEncoder<'a, PosTable>
where
    PosTable: Table,
{
    table_generators: &'a [PosTable::Generator],
    erasure_coding: &'a ErasureCoding,
    global_mutex: &'a AsyncMutex<()>,
}

impl<PosTable> RecordsEncoder for CpuRecordsEncoder<'_, PosTable>
where
    PosTable: Table,
{
    fn encode_records(
        &mut self,
        sector_id: &SectorId,
        records: &mut [Record],
        abort_early: &AtomicBool,
    ) -> anyhow::Result<SectorContentsMap> {
        if self.table_generators.is_empty() {
            return Err(anyhow::anyhow!("No table generators"));
        }

        let pieces_in_sector = records
            .len()
            .try_into()
            .map_err(|error| anyhow::anyhow!("Failed to convert pieces in sector: {error}"))?;
        let mut sector_contents_map = SectorContentsMap::new(pieces_in_sector);

        {
            let global_mutex = self.global_mutex;
            let erasure_coding = self.erasure_coding;

            let iter = Mutex::new(
                (PieceOffset::ZERO..)
                    .zip(records.iter_mut())
                    .zip(sector_contents_map.iter_record_chunks_used_mut()),
            );

            rayon::scope(|scope| {
                for table_generator in self.table_generators {
                    scope.spawn(|_scope| {
                        // Every record overwrites all parity chunks, so it is allocated just once
                        let mut parity_record_chunks = Record::new_boxed();

                        loop {
                            // Take mutex briefly to make sure encoding is allowed right now
                            global_mutex.lock_blocking();

                            // This instead of `while` above because otherwise mutex will be held
                            // for the duration of the loop and will limit concurrency to 1 record
                            let Some(((piece_offset, record), record_chunks_used)) =
                                iter.lock().next()
                            else {
                                return;
                            };
                            let pos_seed = sector_id.derive_evaluation_seed(piece_offset);

                            record_encoding::<PosTable>(
                                &pos_seed,
                                record,
                                &mut parity_record_chunks,
                                record_chunks_used,
                                table_generator,
                                erasure_coding,
                            );

                            if abort_early.load(Ordering::Relaxed) {
                                return;
                            }
                        }
                    });
                }
            });
        }

        Ok(sector_contents_map)
    }
}

impl<'a, PosTable> CpuRecordsEncoder<'a, PosTable>
where
    PosTable: Table,
{
    /// Create a new instance
    pub fn new(
        table_generators: &'a [PosTable::Generator],
        erasure_coding: &'a ErasureCoding,
        global_mutex: &'a AsyncMutex<()>,
    ) -> Self {
        Self {
            table_generators,
            erasure_coding,
            global_mutex,
        }
    }
}

/// Options for encoding a sector
#[derive(Debug)]
pub struct EncodeSectorOptions<'a, RE>
where
    RE: RecordsEncoder,
{
    /// Sector index
    pub sector_index: SectorIndex,
    /// Records encoding instance
    pub records_encoder: &'a mut RE,
    /// Whether encoding should be aborted early
    pub abort_early: &'a AtomicBool,
}

/// Mostly opaque sector encoding result ready for writing
#[derive(Debug)]
#[expect(
    clippy::partial_pub_fields,
    reason = "Intentionally hiding some fields such that they can only be used by internal APIs"
)]
pub struct EncodedSector {
    /// Information about sector that was plotted
    pub plotted_sector: PlottedSector,
    raw_sector: RawSector,
    sector_contents_map: SectorContentsMap,
}

/// Encode downloaded sector.
///
/// This function encodes downloaded sector records and returns sector encoding result that can be
/// written using [`write_sector`].
///
/// Returns an error if the records encoder returns a sector contents map with a wrong number of
/// entries or bits, see [`RecordsEncoder`].
///
/// Returns [`PlottingError::AbortEarly`] if `abort_early` is set once all the work is done, so the
/// caller doesn't need to check it again. It takes precedence over the map errors above, because
/// the map may be incomplete when encoding stopped early.
pub fn encode_sector<RE>(
    downloaded_sector: DownloadedSector,
    encoding_options: EncodeSectorOptions<'_, RE>,
) -> Result<EncodedSector, PlottingError>
where
    RE: RecordsEncoder,
{
    let DownloadedSector {
        sector_id,
        piece_indices,
        mut raw_sector,
        history_size,
    } = downloaded_sector;
    let EncodeSectorOptions {
        sector_index,
        records_encoder,
        abort_early,
    } = encoding_options;

    let sector_contents_map = records_encoder
        .encode_records(&sector_id, &mut raw_sector.records, abort_early)
        .map_err(|error| PlottingError::RecordsEncoderError { error })?;

    let sector_metadata = SectorMetadataChecksummed::from(SectorMetadata {
        sector_index,
        s_bucket_sizes: sector_contents_map.s_bucket_sizes(),
        history_size,
    });

    // An encoder that stopped early returns an incomplete map. That must result in `AbortEarly`
    // and not in a map error, so the map is checked after this.
    if abort_early.load(Ordering::Acquire) {
        return Err(PlottingError::AbortEarly);
    }

    let record_chunks_used = sector_contents_map.iter_record_chunks_used();
    if record_chunks_used.len() != raw_sector.records.len() {
        return Err(PlottingError::BadSectorContentsMapSize {
            provided: record_chunks_used.len(),
            expected: raw_sector.records.len(),
        });
    }
    for (record_chunks_used, piece_offset) in record_chunks_used.iter().zip(PieceOffset::ZERO..) {
        let chunks_used = record_chunks_used
            .iter()
            .map(|bits| bits.count_ones())
            .sum::<u32>();
        if usize::cast_from(chunks_used) != Record::NUM_CHUNKS {
            return Err(PlottingError::BadRecordChunksUsed {
                piece_offset,
                provided: chunks_used,
                expected: Record::NUM_CHUNKS,
            });
        }
    }

    Ok(EncodedSector {
        plotted_sector: PlottedSector {
            sector_id,
            sector_index,
            sector_metadata,
            piece_indexes: piece_indices,
        },
        raw_sector,
        sector_contents_map,
    })
}

/// Write encoded sector into sector output.
///
/// Sector output must either be empty (in which case it'll be resized to correct size
/// automatically) or correctly sized from the beginning.
pub fn write_sector(
    encoded_sector: &EncodedSector,
    sector_output: &mut OwnedAlignedBuffer<Align4096>,
) -> Result<(), PlottingError> {
    let EncodedSector {
        plotted_sector: _,
        raw_sector,
        sector_contents_map,
    } = encoded_sector;

    let pieces_in_sector = raw_sector.records.len().try_into().expect(
        "Raw sector can only be created in this crate and it is always done correctly; qed",
    );

    let sector_size = sector_size(pieces_in_sector);
    let sector_size_u32 =
        u32::try_from(sector_size).map_err(|_error| PlottingError::SectorAllocationFailed {
            sector_size,
            error: AllocationError::CapacityOverflow,
        })?;

    if !sector_output.is_empty() && sector_output.len() != sector_size_u32 {
        return Err(PlottingError::BadSectorOutputSize {
            provided: usize::cast_from(sector_output.len()),
            expected: sector_size,
        });
    }

    // Every byte of the sector is written below, there is no need to initialize memory beforehand
    sector_output.truncate(0);
    sector_output
        .try_ensure_capacity(sector_size_u32)
        .map_err(|error| PlottingError::SectorAllocationFailed { sector_size, error })?;

    // Write sector to disk in as the following regions:
    // * sector contents map
    // * record chunks as s-buckets
    // * record metadata
    // * zero padding
    // * checksum
    {
        let (sector_contents_map_region, remaining_bytes) = sector_output
            .spare_capacity_mut()
            .split_at_mut(usize::cast_from(SectorContentsMap::encoded_size(
                pieces_in_sector,
            )));
        // Slice remaining memory into belonging to s-buckets and metadata
        let (s_buckets_region, remaining_bytes) =
            remaining_bytes.split_at_mut(sector_record_chunks_size(pieces_in_sector));
        let (metadata_region, remaining_bytes) =
            remaining_bytes.split_at_mut(sector_record_metadata_size(pieces_in_sector));
        let (padding_region, _remaining_bytes) =
            remaining_bytes.split_at_mut(sector_padding_size(pieces_in_sector));

        // Write sector contents map so we can decode it later
        sector_contents_map
            .encode_into(sector_contents_map_region)
            .expect("Chunked into correct size above; qed");

        let s_bucket_chunks = s_buckets_region.as_chunks_mut::<{ RecordChunk::SIZE }>().0;
        let mut num_written_s_bucket_chunks = 0_usize;
        let mut next_record_chunks_offset = vec![0usize; pieces_in_sector.into()];
        // Write record chunks, one s-bucket at a time
        for (piece_offset, output) in (SBucket::ZERO..=SBucket::MAX)
            .flat_map(|s_bucket| {
                sector_contents_map
                    .iter_s_bucket_piece_offsets(s_bucket)
                    .expect("S-bucket guaranteed to be in range; qed")
            })
            .zip(s_bucket_chunks)
        {
            let next_record_chunks_offset =
                &mut next_record_chunks_offset[usize::from(piece_offset)];

            let chunk_position = *next_record_chunks_offset;
            *next_record_chunks_offset += 1;
            output.write_copy_of_slice(
                &raw_sector.records[usize::from(piece_offset)][chunk_position],
            );
            num_written_s_bucket_chunks += 1;
        }
        // Cheap check before exposing the memory as initialized below
        assert_eq!(
            num_written_s_bucket_chunks * RecordChunk::SIZE,
            s_buckets_region.len(),
            "Every record of an encoded sector has exactly `Record::NUM_CHUNKS` chunks used, which \
            is checked in `encode_sector()`, so s-buckets cover all chunks of all records; qed"
        );

        let metadata_chunks = metadata_region
            .as_chunks_mut::<{ RecordMetadata::ENCODED_SIZE }>()
            .0;
        let mut num_written_metadata_chunks = 0_usize;
        for (record_metadata, output) in raw_sector.metadata.iter().zip(metadata_chunks) {
            let mut record_metadata_bytes = [0; RecordMetadata::ENCODED_SIZE];
            record_metadata.encode_to(&mut record_metadata_bytes.as_mut_slice());
            output.write_copy_of_slice(&record_metadata_bytes);
            num_written_metadata_chunks += 1;
        }
        // Cheap check before exposing the memory as initialized below
        assert_eq!(
            num_written_metadata_chunks * RecordMetadata::ENCODED_SIZE,
            metadata_region.len(),
            "Raw sector always has metadata for every record; qed"
        );

        padding_region.write_filled(0);
    }

    // SAFETY: The sector contents map is written by `encode_into()`, s-buckets and metadata regions
    // are covered by contiguous chunks written from their beginning, which is checked above, the
    // padding region is filled with zeroes, and together they are everything except the checksum.
    // The capacity was reserved above.
    unsafe {
        sector_output.set_len(sector_size_u32 - <Blake3Hash as TrivialType>::SIZE);
    }

    // It would be more efficient to not re-read the whole sector again, but it makes above code
    // significantly more convoluted and most likely not worth it
    let sector_checksum = {
        let mut hasher = blake3::Hasher::new();
        hasher.update_rayon(sector_output.as_slice());
        hasher.finalize()
    };
    // Doesn't reallocate, the capacity was reserved above
    sector_output
        .append(sector_checksum.as_bytes())
        .expect("Capacity for the whole sector was reserved above; qed");

    Ok(())
}

fn record_encoding<PosTable>(
    pos_seed: &PosSeed,
    record: &mut Record,
    parity_record_chunks: &mut Record,
    record_chunks_used: &mut FoundProofs,
    table_generator: &PosTable::Generator,
    erasure_coding: &ErasureCoding,
) where
    PosTable: Table,
{
    let pos_proofs = table_generator.create_proofs_parallel(pos_seed);

    // Erasure code source record chunks
    erasure_coding
        .extend(record, parity_record_chunks)
        .expect("Statically guaranteed valid inputs; qed");

    *record_chunks_used = pos_proofs.found_proofs;

    // TODO: This can probably be optimized by using SIMD
    let mut num_found_proofs = 0_usize;
    for (s_buckets, found_proofs) in (0..Record::NUM_S_BUCKETS)
        .array_chunks::<{ usize::cast_from(u8::BITS) }>()
        .zip(pos_proofs.found_proofs)
    {
        for (proof_offset, s_bucket) in s_buckets.into_iter().enumerate() {
            if (found_proofs & (1 << proof_offset)) != 0 {
                let record_chunk = if s_bucket < Record::NUM_CHUNKS {
                    record[s_bucket]
                } else {
                    parity_record_chunks[s_bucket - Record::NUM_CHUNKS]
                };
                // TODO: SIMD hashing
                record[num_found_proofs] = (Simd::from(record_chunk)
                    ^ Simd::from(*pos_proofs.proofs[num_found_proofs].hash()))
                .to_array();
                num_found_proofs += 1;
            }
        }
    }
}

async fn download_sector_internal<PG>(
    pieces_to_download: &mut HashMap<PieceIndex, Vec<(&mut Record, &mut RecordMetadata)>>,
    piece_getter: &PG,
    erasure_coding: &ErasureCoding,
    recovery_semaphore: &Arc<Semaphore>,
) -> Result<(), PlottingError>
where
    PG: PieceGetter + Send + Sync,
{
    // Allocate to decouple lifetime from `pieces_to_download` that will be modified below
    let piece_indices = pieces_to_download.keys().copied().collect::<Vec<_>>();
    let mut downloaded_pieces = piece_getter
        .get_pieces(piece_indices)
        .await
        .map_err(|error| PlottingError::FailedToRetrievePieces { error })?
        .fuse();
    // A recovered segment provides all pieces of the sector that are in it, so each segment is
    // recovered at most once per attempt
    let mut recovering_segments = HashSet::<SegmentIndex>::new();
    let mut recovered_segments = FuturesUnordered::new();

    let mut final_result = Ok(());

    // Pieces that are still being downloaded may have been recovered already, so there is no need
    // to wait for them
    while !pieces_to_download.is_empty() {
        select! {
            (piece_index, result) = downloaded_pieces.select_next_some() => {
                match result {
                    Ok(Some(piece)) => {
                        if let Some(records) = pieces_to_download.remove(&piece_index) {
                            write_piece(&piece, records);
                        }
                        continue;
                    }
                    Ok(None) => {
                        trace!(%piece_index, "Piece was not found, trying reconstruction");
                    }
                    Err(error) => {
                        trace!(
                            %error,
                            %piece_index,
                            "Failed to download piece, trying reconstruction"
                        );
                    }
                }

                if recovering_segments.insert(piece_index.segment_index()) {
                    recovered_segments.push(reconstruct_segment(
                        piece_index,
                        piece_getter,
                        erasure_coding,
                        recovery_semaphore,
                    ));
                }
            },
            (piece_index, result) = recovered_segments.select_next_some() => {
                match result {
                    Ok((segment, permit)) => {
                        let segment_index = piece_index.segment_index();
                        for (piece_index, records) in pieces_to_download.extract_if(
                            |piece_index, _records| piece_index.segment_index() == segment_index,
                        ) {
                            write_piece(&segment[piece_index.position()], records);
                        }

                        // The segment is freed before the permit is released, such that only one
                        // recovered segment is in memory at a time
                        drop(segment);
                        drop(permit);
                    }
                    Err(error) => {
                        trace!(%error, %piece_index, "Failed to recover piece");

                        if final_result.is_ok() {
                            final_result = Err(error);
                        }
                    }
                }
            },
            complete => {
                break;
            }
        }
    }

    if final_result.is_ok() && !pieces_to_download.is_empty() {
        return Err(PlottingError::FailedToRetrievePieces {
            error: anyhow::anyhow!(
                "Successful result, but not all pieces were downloaded, this is likely a piece \
                getter implementation bug"
            ),
        });
    }

    final_result
}

/// Recover the segment of `piece_index`, which couldn't be downloaded.
///
/// Returns the recovered segment together with the permit of `recovery_semaphore`.
async fn reconstruct_segment<PG>(
    piece_index: PieceIndex,
    piece_getter: &PG,
    erasure_coding: &ErasureCoding,
    recovery_semaphore: &Arc<Semaphore>,
) -> (
    PieceIndex,
    Result<(ArchivedHistorySegment, SemaphoreGuardArc), PlottingError>,
)
where
    PG: PieceGetter + Send + Sync,
{
    let permit = recovery_semaphore.acquire_arc().await;
    let result = recover_segment(
        piece_getter,
        erasure_coding.clone(),
        piece_index.segment_index(),
        permit,
    )
    .await
    .map_err(|error| PlottingError::PieceRecoveryFailed {
        piece_index,
        error: error.into(),
    });

    (piece_index, result)
}

/// Write `piece` into the records of the sector that hold it
fn write_piece(piece: &InnerPiece, records: Vec<(&mut Record, &mut RecordMetadata)>) {
    let piece_checksum = blake3::hash(piece.as_bytes()).into();
    for (record, metadata) in records {
        *metadata = RecordMetadata {
            piece_header: piece.header,
            piece_checksum,
        };
        // Fancy way to insert value to avoid going through stack (if naive dereferencing is used)
        // and potentially causing stack overflow as the result
        record.copy_from_slice(&*piece.record);
    }
}
