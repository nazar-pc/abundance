use crate::pieces::{PieceOffset, Record};
use crate::sectors::{SBucket, SectorId, SectorIndex};
use crate::segments::HistorySize;
use crate::solutions::FarmCommitmentsRoot;
use core::num::NonZeroU64;

// Statically validate that we can store all possible s-buckets in SBucket data structure
#[test]
fn s_buckets_fit_into_data_structure() {
    assert!((SBucket::ZERO..=SBucket(u16::MAX)).count() <= Record::NUM_S_BUCKETS);
}

/// Sector IDs are derived with the documented key and input layout, which plots rely on
#[test]
fn sector_id() {
    let farm_commitments_root = FarmCommitmentsRoot::new([1; _]);
    let sector_index = SectorIndex::from(0x0102);
    let history_size = HistorySize::new(NonZeroU64::new(0x0304).unwrap());

    let mut input = [0; 42];
    input[..2].copy_from_slice(&[0x02, 0x01]);
    input[2..10].copy_from_slice(&0x0304u64.to_le_bytes());
    input[10..].copy_from_slice(farm_commitments_root.as_bytes());
    let key = ab_blake3::const_hash(b"sector-id");
    assert_eq!(
        SectorId::new(&farm_commitments_root, sector_index, history_size).as_ref(),
        &ab_blake3::const_keyed_hash(&key, &input)
    );
}

/// Recent history is only used once history is larger than the recent segments themselves, also
/// for recent history fractions that would allow it earlier
#[test]
fn piece_index_with_history_shorter_than_recent_segments() {
    let sector_id = SectorId::new(
        &FarmCommitmentsRoot::new([1; _]),
        SectorIndex::ZERO,
        HistorySize::new(NonZeroU64::new(3).unwrap()),
    );
    let history_size = HistorySize::new(NonZeroU64::new(3).unwrap());
    let recent_segments = HistorySize::new(NonZeroU64::new(5).unwrap());
    let recent_history_fraction = (
        HistorySize::new(NonZeroU64::new(2).unwrap()),
        HistorySize::new(NonZeroU64::new(1).unwrap()),
    );

    for piece_offset in (PieceOffset::ZERO..).take(10) {
        let piece_index = sector_id.derive_piece_index(
            piece_offset,
            history_size,
            1000,
            recent_segments,
            recent_history_fraction,
        );
        assert!(
            u64::from(piece_index) < history_size.in_pieces().get(),
            "{piece_offset}"
        );
    }
}
