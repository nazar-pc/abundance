use crate::pieces::Record;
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
