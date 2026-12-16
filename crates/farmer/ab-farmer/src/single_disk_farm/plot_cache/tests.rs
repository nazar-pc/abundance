use crate::farm::MaybePieceStoredResult;
use crate::single_disk_farm::plot_cache::DiskPlotCache;
use ab_core_primitives::pieces::{Piece, PieceIndex, Record};
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::HistorySize;
use ab_direct_io_file::{DirectIoFile, OwnedPages};
use ab_farmer_components::sector::{SectorMetadata, SectorMetadataChecksummed};
use ab_networking::libp2p::kad::RecordKey;
use ab_networking::utils::multihash::ToMultihash;
use async_lock::RwLock as AsyncRwLock;
use fs4::FileExt;
use rand::prelude::*;
use std::assert_matches;
use std::fs::OpenOptions;
use std::num::NonZeroU64;
use std::sync::Arc;
use tempfile::tempdir;

const FAKE_SECTOR_SIZE: u32 = 2 * 1024 * 1024;
const TARGET_SECTOR_COUNT: u16 = 5;

#[tokio::test(flavor = "multi_thread")]
async fn basic() {
    let plotted_sector_metadata = SectorMetadataChecksummed::from(SectorMetadata {
        sector_index: SectorIndex::ZERO,
        pieces_in_sector: 0,
        s_bucket_sizes: Box::new([1u16; Record::NUM_S_BUCKETS]),
        history_size: HistorySize::new(NonZeroU64::MIN),
    });

    let tempdir = tempdir().unwrap();
    let mut open_options = OpenOptions::new();
    open_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    let file = DirectIoFile::open(open_options, tempdir.path().join("plot.bin")).unwrap();

    // Align plot file size for disk sector size
    file.file()
        .allocate(
            (u64::from(FAKE_SECTOR_SIZE) * u64::from(TARGET_SECTOR_COUNT))
                .next_multiple_of(u64::from(OwnedPages::ALIGN)),
        )
        .unwrap();

    let file = Arc::new(file);

    let piece_index_0 = PieceIndex::from(0);
    let piece_index_1 = PieceIndex::from(1);
    let piece_index_2 = PieceIndex::from(2);
    let piece_0 = {
        let mut piece = Piece::default();
        rand::rng().fill(piece.as_mut());
        piece
    };
    let piece_1 = {
        let mut piece = Piece::default();
        rand::rng().fill(piece.as_mut());
        piece
    };
    let piece_2 = {
        let mut piece = Piece::default();
        rand::rng().fill(piece.as_mut());
        piece
    };
    let record_key_0 = RecordKey::from(piece_index_0.to_multihash());
    let record_key_1 = RecordKey::from(piece_index_1.to_multihash());
    let record_key_2 = RecordKey::from(piece_index_2.to_multihash());

    let sectors_metadata = Arc::new(AsyncRwLock::new(
        vec![None; usize::from(TARGET_SECTOR_COUNT)].into_boxed_slice(),
    ));

    let disk_plot_cache = DiskPlotCache::new(
        &file,
        &sectors_metadata,
        TARGET_SECTOR_COUNT,
        u64::from(FAKE_SECTOR_SIZE),
    );

    // Initially empty
    assert_matches!(disk_plot_cache.read_piece(&record_key_0).await, None);
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_0),
        MaybePieceStoredResult::Vacant
    );

    // Can't store pieces when all sectors are plotted
    sectors_metadata
        .write_blocking()
        .fill(Some(plotted_sector_metadata));
    let disk_plot_cache = DiskPlotCache::new(
        &file,
        &sectors_metadata,
        TARGET_SECTOR_COUNT,
        u64::from(FAKE_SECTOR_SIZE),
    );
    assert!(
        !disk_plot_cache
            .try_store_piece(piece_index_0, &piece_0)
            .await
            .unwrap()
    );
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_0),
        MaybePieceStoredResult::No
    );

    // Clear plotted sectors and reopen
    sectors_metadata.write_blocking().fill(None);
    let disk_plot_cache = DiskPlotCache::new(
        &file,
        &sectors_metadata,
        TARGET_SECTOR_COUNT,
        u64::from(FAKE_SECTOR_SIZE),
    );

    // Successfully stores piece if not all sectors are plotted
    assert!(
        disk_plot_cache
            .try_store_piece(piece_index_0, &piece_0)
            .await
            .unwrap()
    );
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_0),
        MaybePieceStoredResult::Yes
    );
    assert!(disk_plot_cache.read_piece(&record_key_0).await.unwrap() == piece_0);

    // Store two more pieces and make sure they can be read
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_1),
        MaybePieceStoredResult::Vacant
    );
    assert!(
        disk_plot_cache
            .try_store_piece(piece_index_1, &piece_1)
            .await
            .unwrap()
    );
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_1),
        MaybePieceStoredResult::Yes
    );
    assert!(disk_plot_cache.read_piece(&record_key_1).await.unwrap() == piece_1);

    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_2),
        MaybePieceStoredResult::Vacant
    );
    assert!(
        disk_plot_cache
            .try_store_piece(piece_index_2, &piece_2)
            .await
            .unwrap()
    );
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_2),
        MaybePieceStoredResult::Yes
    );
    assert!(disk_plot_cache.read_piece(&record_key_2).await.unwrap() == piece_2);

    // Write almost all sectors without excluding them from the cache, this will result in internal
    // piece read error due to checksum mismatch and eviction of the piece from cache
    let zeroes = OwnedPages::zeroed(u32::from(TARGET_SECTOR_COUNT - 1) * FAKE_SECTOR_SIZE);
    file.write_at(zeroes, 0).unwrap();
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_2),
        MaybePieceStoredResult::Yes
    );
    assert_matches!(disk_plot_cache.read_piece(&record_key_2).await, None);
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_2),
        MaybePieceStoredResult::Vacant
    );

    // Excluding sectors before they are written will immediately evict piece
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_1),
        MaybePieceStoredResult::Yes
    );
    disk_plot_cache.exclude_sector(SectorIndex::from(TARGET_SECTOR_COUNT - 2));
    assert_matches!(
        disk_plot_cache.is_piece_maybe_stored(&record_key_1),
        MaybePieceStoredResult::No
    );

    // Closing file will render cache unusable
    assert!(disk_plot_cache.read_piece(&record_key_0).await.unwrap() == piece_0);
    drop(file);
    assert_matches!(disk_plot_cache.read_piece(&record_key_0).await, None);
}
