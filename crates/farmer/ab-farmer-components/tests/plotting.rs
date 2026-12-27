// Sectors are made of full-size records, which takes too long to process under Miri
#![cfg(not(miri))]

use ab_aligned_buffer::OwnedAlignedBuffer;
use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{Piece, PieceIndex, PieceOffset, Record};
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::{ArchivedHistorySegment, HistorySize, RecordedHistorySegment};
use ab_core_primitives::solutions::FarmCommitmentsRoot;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_data_retrieval::piece_getter::{PieceGetter, get_pieces_individually};
use ab_direct_io_file::OwnedPages;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::farm_commitments::{FarmCommitments, ShardMembershipCommitments};
use ab_farmer_components::plotting::{
    DownloadSectorOptions, DownloadedSector, EncodeSectorOptions, EncodedSector, PlottingError,
    RecordsEncoder, download_sector, encode_sector, write_sector,
};
use ab_farmer_components::sector::{SectorContentsMap, sector_padding_size, sector_size};
use async_lock::Semaphore;
use async_trait::async_trait;
use cast_as::CastFrom;
use futures::Stream;
use futures::executor::block_on;
use std::assert_matches;
use std::future::pending;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::time::timeout;

const PIECES_IN_SECTOR: u16 = 2;

/// Returns the given map instead of encoding anything
struct MapRecordsEncoder(SectorContentsMap);

impl RecordsEncoder for MapRecordsEncoder {
    fn encode_records(
        &mut self,
        _sector_id: &SectorId,
        _records: &mut [Record],
        _abort_early: &AtomicBool,
    ) -> anyhow::Result<SectorContentsMap> {
        Ok(self.0.clone())
    }
}

/// Serves only the parity pieces of segment 0 and counts the requests for pieces
#[derive(Debug, Default)]
struct ParityPieceGetter {
    requests: AtomicUsize,
}

#[async_trait]
impl PieceGetter for ParityPieceGetter {
    async fn get_piece(&self, piece_index: PieceIndex) -> anyhow::Result<Option<Piece>> {
        self.requests.fetch_add(1, Ordering::Relaxed);

        let is_parity =
            usize::from(piece_index.position()) >= RecordedHistorySegment::NUM_RAW_RECORDS;
        Ok(is_parity.then(Piece::default))
    }

    async fn get_pieces<'a>(
        &'a self,
        piece_indices: Vec<PieceIndex>,
    ) -> anyhow::Result<
        Box<dyn Stream<Item = (PieceIndex, anyhow::Result<Option<Piece>>)> + Send + Unpin + 'a>,
    > {
        get_pieces_individually(|piece_index| self.get_piece(piece_index), piece_indices)
    }
}

/// Serves only the parity pieces of segment 0. In the first request of pieces, which is the one of
/// the sector, the first source piece is not found and other source pieces are never returned.
#[derive(Debug, Default)]
struct StuckSourcePieceGetter {
    requests_of_pieces: AtomicUsize,
    source_piece_not_found: AtomicBool,
}

impl StuckSourcePieceGetter {
    async fn get_piece_maybe_stuck(
        &self,
        piece_index: PieceIndex,
        stuck: bool,
    ) -> anyhow::Result<Option<Piece>> {
        if usize::from(piece_index.position()) >= RecordedHistorySegment::NUM_RAW_RECORDS {
            return Ok(Some(Piece::default()));
        }

        if stuck && self.source_piece_not_found.swap(true, Ordering::Relaxed) {
            pending::<()>().await;
        }

        Ok(None)
    }
}

#[async_trait]
impl PieceGetter for StuckSourcePieceGetter {
    async fn get_piece(&self, piece_index: PieceIndex) -> anyhow::Result<Option<Piece>> {
        self.get_piece_maybe_stuck(piece_index, false).await
    }

    async fn get_pieces<'a>(
        &'a self,
        piece_indices: Vec<PieceIndex>,
    ) -> anyhow::Result<
        Box<dyn Stream<Item = (PieceIndex, anyhow::Result<Option<Piece>>)> + Send + Unpin + 'a>,
    > {
        let stuck = self.requests_of_pieces.fetch_add(1, Ordering::Relaxed) == 0;

        get_pieces_individually(
            move |piece_index| Box::pin(self.get_piece_maybe_stuck(piece_index, stuck)),
            piece_indices,
        )
    }
}

fn farmer_protocol_info(pieces_in_sector: u16) -> FarmerProtocolInfo {
    FarmerProtocolInfo {
        history_size: HistorySize::new(NonZeroU64::MIN),
        max_pieces_in_sector: pieces_in_sector,
        recent_segments: HistorySize::new(NonZeroU64::new(5).unwrap()),
        recent_history_fraction: (
            HistorySize::new(NonZeroU64::new(1).unwrap()),
            HistorySize::new(NonZeroU64::new(5).unwrap()),
        ),
    }
}

/// Piece indices of the test sector, all of them are in segment 0 at history size 1
fn test_sector_piece_indices(pieces_in_sector: u16) -> Vec<PieceIndex> {
    let farmer_protocol_info = farmer_protocol_info(pieces_in_sector);
    let sector_id = SectorId::new(
        &farm_commitments_root(),
        SectorIndex::ZERO,
        farmer_protocol_info.history_size,
    );

    (PieceOffset::ZERO..)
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
        .collect()
}

fn farm_commitments_root() -> FarmCommitmentsRoot {
    let genesis_root = &BlockRoot::default();
    // Plotting doesn't seal, so the seal key commitments root is arbitrary
    FarmCommitments::new(
        ShardMembershipCommitments::new(&ShardMembershipCommitmentsSeed::new([0; _]), genesis_root),
        &[0; WotsPlusCSealPublicKey::SIZE],
    )
    .farm_commitments_root()
}

async fn download_test_sector_with<PG>(
    erasure_coding: &ErasureCoding,
    piece_getter: &PG,
    pieces_in_sector: u16,
) -> DownloadedSector
where
    PG: PieceGetter + Send + Sync,
{
    download_sector(DownloadSectorOptions {
        farm_commitments_root: &farm_commitments_root(),
        sector_index: SectorIndex::ZERO,
        piece_getter,
        farmer_protocol_info: farmer_protocol_info(pieces_in_sector),
        erasure_coding,
        pieces_in_sector,
        recovery_semaphore: &Arc::new(Semaphore::new(1)),
    })
    .await
    .unwrap()
}

fn download_test_sector(erasure_coding: &ErasureCoding) -> DownloadedSector {
    // Contents of pieces don't matter for these tests
    let piece_getter = test_sector_piece_indices(PIECES_IN_SECTOR)
        .into_iter()
        .map(|piece_index| (piece_index, Piece::default()))
        .collect::<Vec<_>>();

    block_on(download_test_sector_with(
        erasure_coding,
        &piece_getter,
        PIECES_IN_SECTOR,
    ))
}

/// Map with the first `Record::NUM_CHUNKS` chunks used in each record
fn valid_map(pieces_in_sector: u16) -> SectorContentsMap {
    let mut sector_contents_map = SectorContentsMap::new(pieces_in_sector);
    for record_chunks_used in sector_contents_map.iter_record_chunks_used_mut() {
        record_chunks_used
            .iter_mut()
            .take(Record::NUM_CHUNKS / usize::cast_from(u8::BITS))
            .for_each(|bits| *bits = u8::MAX);
    }
    sector_contents_map
}

fn encode_test_sector_only(
    erasure_coding: &ErasureCoding,
    sector_contents_map: SectorContentsMap,
    abort_early: bool,
) -> Result<EncodedSector, PlottingError> {
    encode_sector(
        download_test_sector(erasure_coding),
        EncodeSectorOptions {
            sector_index: SectorIndex::ZERO,
            records_encoder: &mut MapRecordsEncoder(sector_contents_map),
            abort_early: &AtomicBool::new(abort_early),
        },
    )
}

fn encode_test_sector(
    erasure_coding: &ErasureCoding,
    sector_contents_map: SectorContentsMap,
    abort_early: bool,
) -> Result<(), PlottingError> {
    let encoded_sector = encode_test_sector_only(erasure_coding, sector_contents_map, abort_early)?;

    write_sector(&encoded_sector, &mut OwnedAlignedBuffer::default())
}

/// Several missing pieces of one segment are recovered with a single download of the segment
#[tokio::test]
async fn download_sector_recovers_each_segment_once() {
    let erasure_coding = &ErasureCoding::new();
    let pieces_in_sector = 32;
    let piece_indices = test_sector_piece_indices(pieces_in_sector);
    let missing_pieces = piece_indices
        .iter()
        .filter(|piece_index| {
            usize::from(piece_index.position()) < RecordedHistorySegment::NUM_RAW_RECORDS
        })
        .collect::<std::collections::HashSet<_>>()
        .len();
    assert!(missing_pieces > 1, "{missing_pieces}");

    let piece_getter = ParityPieceGetter::default();
    // Downloading succeeds only if all pieces were recovered
    let _downloaded_sector =
        download_test_sector_with(erasure_coding, &piece_getter, pieces_in_sector).await;

    // Each piece of the sector once, and the pieces of the segment for its recovery once
    let requests = piece_getter.requests.load(Ordering::Relaxed);
    assert!(
        requests <= piece_indices.len() + ArchivedHistorySegment::NUM_PIECES,
        "{requests}"
    );
}

/// Downloading finishes once all pieces were recovered, without waiting for downloads of pieces
/// that are no longer needed
#[tokio::test]
async fn download_sector_does_not_wait_for_recovered_pieces() {
    let erasure_coding = &ErasureCoding::new();
    let pieces_in_sector = 32;

    let piece_getter = StuckSourcePieceGetter::default();
    let download_fut = download_test_sector_with(erasure_coding, &piece_getter, pieces_in_sector);
    // Downloading succeeds only if all pieces were recovered
    let _downloaded_sector = timeout(Duration::from_mins(1), download_fut).await.unwrap();
}

#[test]
fn encode_sector_accepts_valid_map() {
    let erasure_coding = &ErasureCoding::new();

    encode_test_sector(erasure_coding, valid_map(PIECES_IN_SECTOR), false).unwrap();
}

#[test]
fn encode_sector_rejects_wrong_number_of_records() {
    let erasure_coding = &ErasureCoding::new();

    for pieces_in_sector in [PIECES_IN_SECTOR - 1, PIECES_IN_SECTOR + 1] {
        let result = encode_test_sector(erasure_coding, valid_map(pieces_in_sector), false);
        let Err(PlottingError::BadSectorContentsMapSize { provided, expected }) = result else {
            panic!("{pieces_in_sector}: {result:?}");
        };
        assert_eq!(
            (provided, expected),
            (usize::from(pieces_in_sector), usize::from(PIECES_IN_SECTOR)),
            "{pieces_in_sector}"
        );
    }
}

#[test]
fn encode_sector_rejects_wrong_number_of_chunks_used() {
    let erasure_coding = &ErasureCoding::new();
    let first_unused_byte = Record::NUM_CHUNKS / usize::cast_from(u8::BITS);

    // One more chunk in the first record
    let mut too_many = valid_map(PIECES_IN_SECTOR);
    too_many.iter_record_chunks_used_mut()[0][first_unused_byte] = 1;
    // One less chunk in the second record
    let mut too_few = valid_map(PIECES_IN_SECTOR);
    too_few.iter_record_chunks_used_mut()[1][0] = u8::MAX - 1;
    // Both of the above, which keeps the total number of chunks the same as in a valid map
    let mut balanced = too_many.clone();
    balanced.iter_record_chunks_used_mut()[1][0] = u8::MAX - 1;

    for (sector_contents_map, expected_piece_offset, expected_provided) in [
        (too_many, PieceOffset::ZERO, Record::NUM_CHUNKS + 1),
        (too_few, PieceOffset::from(1), Record::NUM_CHUNKS - 1),
        (balanced, PieceOffset::ZERO, Record::NUM_CHUNKS + 1),
    ] {
        let result = encode_test_sector(erasure_coding, sector_contents_map, false);
        let Err(PlottingError::BadRecordChunksUsed {
            piece_offset,
            provided,
            expected: Record::NUM_CHUNKS,
        }) = result
        else {
            panic!("{expected_piece_offset}: {result:?}");
        };
        assert_eq!(
            (piece_offset, usize::cast_from(provided)),
            (expected_piece_offset, expected_provided),
            "{expected_piece_offset}"
        );
    }
}

#[test]
fn encode_sector_aborts_early_with_incomplete_map() {
    let erasure_coding = &ErasureCoding::new();

    // An encoder that stopped early may leave records without chunks
    let result = encode_test_sector(
        erasure_coding,
        SectorContentsMap::new(PIECES_IN_SECTOR),
        true,
    );
    assert_matches!(result, Err(PlottingError::AbortEarly), "{result:?}");
}

#[test]
fn write_sector_writes_whole_output() {
    let erasure_coding = &ErasureCoding::new();
    let sector_contents_map = valid_map(PIECES_IN_SECTOR);
    let encoded_sector =
        encode_test_sector_only(erasure_coding, sector_contents_map.clone(), false).unwrap();

    let mut sector = OwnedAlignedBuffer::EMPTY;
    write_sector(&encoded_sector, &mut sector).unwrap();
    assert_eq!(
        usize::cast_from(sector.len()),
        sector_size(PIECES_IN_SECTOR)
    );
    // Contents are aligned to the page size for direct I/O
    let page_size = usize::cast_from(OwnedPages::ALIGN);
    assert_eq!(sector.allocation_alignment(), OwnedPages::ALIGN);
    assert!(sector.as_byte_ptr().addr().is_multiple_of(page_size));

    // Output of the correct size is overwritten completely without reallocation
    let mut reused_sector =
        OwnedAlignedBuffer::from_bytes(&vec![u8::MAX; usize::cast_from(sector.len())]);
    let reused_sector_ptr = reused_sector.as_byte_ptr();
    write_sector(&encoded_sector, &mut reused_sector).unwrap();
    assert_eq!(reused_sector.as_byte_ptr(), reused_sector_ptr);
    assert_eq!(reused_sector.as_slice(), sector.as_slice());

    // Output of a wrong size is rejected
    let mut wrong_sector = OwnedAlignedBuffer::from_bytes(&vec![0; page_size]);
    assert_matches!(
        write_sector(&encoded_sector, &mut wrong_sector),
        Err(PlottingError::BadSectorOutputSize {
            provided,
            expected,
        }) if provided == page_size && expected == sector_size(PIECES_IN_SECTOR)
    );

    // Checksum covers everything before it, including zero padding
    let (sector_contents, sector_checksum) =
        sector.split_at(usize::cast_from(sector.len()) - Blake3Hash::SIZE);
    assert_eq!(sector_checksum, blake3::hash(sector_contents).as_bytes());
    let padding = &sector_contents[sector_contents.len() - sector_padding_size(PIECES_IN_SECTOR)..];
    assert!(!padding.is_empty());
    assert!(padding.iter().all(|&byte| byte == 0));

    let (sector_contents_map_bytes, _) = sector.split_at(usize::cast_from(
        SectorContentsMap::encoded_size(PIECES_IN_SECTOR),
    ));
    assert_eq!(
        SectorContentsMap::from_bytes(sector_contents_map_bytes, PIECES_IN_SECTOR).unwrap(),
        sector_contents_map
    );
}
