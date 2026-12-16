use crate::single_disk_farm::{
    PlotMetadataHeader, RESERVED_PLOT_METADATA, SECTOR_METADATA_READ_BATCH, SingleDiskFarm,
    read_sectors_metadata,
};
use ab_core_primitives::pieces::Record;
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::{HistorySize, SegmentIndex};
use ab_direct_io_file::{DirectIoFile, OwnedPages};
use ab_farmer_components::sector::{SectorMetadata, SectorMetadataChecksummed};
use parity_scale_codec::{Decode, Encode};
use std::fs::OpenOptions;
use tempfile::tempdir;

#[test]
fn metadata_header_page() {
    let metadata_header = PlotMetadataHeader { version: 1 };

    let page = metadata_header.encode_page();
    assert_eq!(page.len(), OwnedPages::ALIGN);
    let (header_bytes, padding) = page.split_at(metadata_header.encoded_size());
    let decoded = PlotMetadataHeader::decode(&mut &*header_bytes).unwrap();
    assert_eq!(decoded.version, metadata_header.version);
    assert!(padding.iter().all(|&byte| byte == 0));
}

#[test]
// TODO: Extremely slow under Miri: https://github.com/rust-lang/miri/issues/4463
#[cfg_attr(miri, ignore)]
fn read_sectors_metadata_in_batches() {
    let tempdir = tempdir().unwrap();
    let mut open_options = OpenOptions::new();
    open_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    let file = DirectIoFile::open(open_options, tempdir.path().join("metadata.bin")).unwrap();

    // Two whole batches and a partial one
    let sector_count = SECTOR_METADATA_READ_BATCH * 2 + 1;
    let sector_metadata_size = SectorMetadataChecksummed::disk_size() as u64;
    file.set_len(RESERVED_PLOT_METADATA + u64::from(sector_count) * sector_metadata_size)
        .unwrap();
    let sectors_metadata = (0..sector_count)
        .map(|sector_index| {
            SectorMetadataChecksummed::from(SectorMetadata {
                sector_index: SectorIndex::from(sector_index),
                pieces_in_sector: 1,
                s_bucket_sizes: Box::new([sector_index; Record::NUM_S_BUCKETS]),
                history_size: HistorySize::from(SegmentIndex::ZERO),
            })
        })
        .collect::<Vec<_>>();
    for (offset, sector_metadata) in (0..).zip(&sectors_metadata) {
        file.write_at(
            sector_metadata.encode_for_disk(),
            RESERVED_PLOT_METADATA + offset * sector_metadata_size,
        )
        .unwrap();
    }

    let read_sectors = read_sectors_metadata(&file, sector_count).unwrap();
    assert_eq!(read_sectors.len(), sectors_metadata.len());
    for (read_sector, sector_metadata) in read_sectors.iter().zip(&sectors_metadata) {
        assert_eq!(
            read_sector.as_ref().unwrap().encode(),
            sector_metadata.encode()
        );
    }

    // Nothing to read
    assert!(read_sectors_metadata(&file, 0).unwrap().is_empty());
}

#[test]
// TODO: Extremely slow under Miri: https://github.com/rust-lang/miri/issues/4463
#[cfg_attr(miri, ignore)]
fn read_all_sectors_metadata_with_sectors_that_are_not_plotted() {
    let tempdir = tempdir().unwrap();
    let mut open_options = OpenOptions::new();
    open_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    let file = DirectIoFile::open(
        open_options,
        tempdir.path().join(SingleDiskFarm::METADATA_FILE),
    )
    .unwrap();

    // A plotted sector, a sector with metadata of a different sector and a sector whose metadata
    // was never written
    let sector_metadata_size =
        u64::from(SectorMetadataChecksummed::DISK_PAGES) * u64::from(OwnedPages::ALIGN);
    file.set_len(RESERVED_PLOT_METADATA + 3 * sector_metadata_size)
        .unwrap();
    let metadata_header = PlotMetadataHeader {
        version: SingleDiskFarm::SUPPORTED_PLOT_VERSION,
    };
    file.write_at(metadata_header.encode_page(), 0).unwrap();
    let plotted_sector_metadata = SectorMetadataChecksummed::from(SectorMetadata {
        sector_index: SectorIndex::ZERO,
        pieces_in_sector: 1,
        s_bucket_sizes: Box::new([1; Record::NUM_S_BUCKETS]),
        history_size: HistorySize::from(SegmentIndex::ZERO),
    });
    file.write_at(
        plotted_sector_metadata.encode_for_disk(),
        RESERVED_PLOT_METADATA,
    )
    .unwrap();
    file.write_at(
        plotted_sector_metadata.encode_for_disk(),
        RESERVED_PLOT_METADATA + sector_metadata_size,
    )
    .unwrap();

    let sectors_metadata = SingleDiskFarm::read_all_sectors_metadata(tempdir.path()).unwrap();
    assert_eq!(sectors_metadata.len(), 3);
    assert_eq!(
        sectors_metadata[0].as_ref().unwrap().encode(),
        plotted_sector_metadata.encode()
    );
    assert!(sectors_metadata[1].is_none());
    assert!(sectors_metadata[2].is_none());
}
