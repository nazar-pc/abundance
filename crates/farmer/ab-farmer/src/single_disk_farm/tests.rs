use crate::single_disk_farm::{
    SECTOR_METADATA_READ_BATCH, SingleDiskFarm, read_sectors_metadata, sector_metadata_entry_size,
    sector_metadata_offset,
};
use ab_core_primitives::pieces::Record;
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::{HistorySize, SegmentIndex};
use ab_direct_io_file::DirectIoFile;
use ab_farmer_components::sector::{SectorMetadata, SectorMetadataChecksummed};
use parity_scale_codec::Encode;
use std::fs::OpenOptions;
use tempfile::tempdir;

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
    file.set_len(u64::from(sector_count) * sector_metadata_entry_size())
        .unwrap();
    let sectors_metadata = (0..sector_count)
        .map(|sector_index| {
            SectorMetadataChecksummed::from(SectorMetadata {
                sector_index: SectorIndex::from(sector_index),
                s_bucket_sizes: Box::new([sector_index; Record::NUM_S_BUCKETS]),
                history_size: HistorySize::from(SegmentIndex::ZERO),
            })
        })
        .collect::<Vec<_>>();
    for sector_metadata in &sectors_metadata {
        file.write_at(
            sector_metadata.encode_for_disk(),
            sector_metadata_offset(sector_metadata.sector_index),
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
    file.set_len(3 * sector_metadata_entry_size()).unwrap();
    let plotted_sector_metadata = SectorMetadataChecksummed::from(SectorMetadata {
        sector_index: SectorIndex::ZERO,
        s_bucket_sizes: Box::new([1; Record::NUM_S_BUCKETS]),
        history_size: HistorySize::from(SegmentIndex::ZERO),
    });
    file.write_at(
        plotted_sector_metadata.encode_for_disk(),
        sector_metadata_offset(plotted_sector_metadata.sector_index),
    )
    .unwrap();
    file.write_at(
        plotted_sector_metadata.encode_for_disk(),
        sector_metadata_offset(SectorIndex::from(1)),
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

#[test]
// TODO: Extremely slow under Miri: https://github.com/rust-lang/miri/issues/4463
#[cfg_attr(miri, ignore)]
fn read_sectors_metadata_unreadable() {
    let tempdir = tempdir().unwrap();
    let mut open_options = OpenOptions::new();
    open_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    let file = DirectIoFile::open(open_options, tempdir.path().join("metadata.bin")).unwrap();

    // Reads past the end of the file fail, so metadata of the last sector can't be read, unlike
    // that of the other sector in the same batch
    let sector_count = SECTOR_METADATA_READ_BATCH + 2;
    file.set_len(u64::from(sector_count - 1) * sector_metadata_entry_size())
        .unwrap();
    for sector_index in (0..sector_count - 1).map(SectorIndex::from) {
        let sector_metadata = SectorMetadataChecksummed::from(SectorMetadata {
            sector_index,
            s_bucket_sizes: Box::new([1; Record::NUM_S_BUCKETS]),
            history_size: HistorySize::ONE,
        });
        file.write_at(
            sector_metadata.encode_for_disk(),
            sector_metadata_offset(sector_index),
        )
        .unwrap();
    }

    let read_sectors = read_sectors_metadata(&file, sector_count).unwrap();
    assert_eq!(read_sectors.len(), usize::from(sector_count));
    assert!(
        read_sectors
            .iter()
            .take(usize::from(sector_count - 1))
            .all(Option::is_some)
    );
    assert!(read_sectors.last().unwrap().is_none());

    // The problem is not with individual sectors if none of them can be read
    file.set_len(0).unwrap();
    read_sectors_metadata(&file, sector_count).unwrap_err();
}
