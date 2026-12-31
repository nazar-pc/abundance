use crate::{BlockSealSenders, CachedSuperSegments};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::header::{BlockHeaderWotsPlusCSeal, OwnedBlockHeaderSeal};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::segments::{
    LocalSegmentIndex, SegmentIndex, SegmentPosition, SegmentRoot, ShardSegmentRootWithPosition,
    SuperSegment, SuperSegmentHeader, SuperSegmentIndex, SuperSegmentRoot,
};
use ab_core_primitives::shard::ShardIndex;
use ab_farmer_rpc_primitives::BlockSealResponse;
use futures::channel::oneshot;
use std::assert_matches;
use std::num::NonZeroU64;
use std::ops::RangeInclusive;

fn seal() -> OwnedBlockHeaderSeal {
    OwnedBlockHeaderSeal::WotsPlusC(BlockHeaderWotsPlusCSeal::default())
}

#[test]
fn seals_are_delivered_to_blocks_that_wait_for_them() {
    let pre_seal_hashes = [2, 3].map(|byte| Blake3Hash::new([byte; _]));
    let mut senders = BlockSealSenders::default();
    let [mut first_seal_receiver, mut second_seal_receiver] =
        pre_seal_hashes.map(|pre_seal_hash| {
            let (seal_sender, seal_receiver) = oneshot::channel();
            senders.add(pre_seal_hash, seal_sender);
            seal_receiver
        });
    let seal = seal();

    // No block waits for this one
    senders.submit_seal(&BlockSealResponse {
        pre_seal_hash: Blake3Hash::new([4; _]),
        seal,
    });
    assert_matches!(first_seal_receiver.try_recv(), Ok(None));
    assert_matches!(second_seal_receiver.try_recv(), Ok(None));

    // The order doesn't matter
    senders.submit_seal(&BlockSealResponse {
        pre_seal_hash: pre_seal_hashes[1],
        seal,
    });
    assert_matches!(first_seal_receiver.try_recv(), Ok(None));
    assert_matches!(second_seal_receiver.try_recv(), Ok(Some(_)));

    senders.submit_seal(&BlockSealResponse {
        pre_seal_hash: pre_seal_hashes[0],
        seal,
    });
    assert_matches!(first_seal_receiver.try_recv(), Ok(Some(_)));
    assert!(senders.senders.is_empty());
}

#[test]
fn seal_senders_nothing_waits_for_are_removed() {
    let mut senders = BlockSealSenders::default();
    let (seal_sender, seal_receiver) = oneshot::channel();
    senders.add(Blake3Hash::new([2; _]), seal_sender);
    drop(seal_receiver);

    let (seal_sender, _seal_receiver) = oneshot::channel();
    senders.add(Blake3Hash::new([3; _]), seal_sender);
    assert_eq!(
        senders.senders.keys().collect::<Vec<_>>(),
        [&Blake3Hash::new([3; _])]
    );
}

/// Super segment with beacon chain segments `segment_indices`, which are also global segment
/// indices since the beacon chain is the only shard
fn super_segment(super_segment_index: u64, segment_indices: RangeInclusive<u64>) -> SuperSegment {
    let segment_roots = segment_indices
        .clone()
        .zip(0..)
        .map(
            |(segment_index, segment_position)| ShardSegmentRootWithPosition {
                shard_index: ShardIndex::BEACON_CHAIN,
                segment_position: SegmentPosition::from(segment_position),
                local_segment_index: LocalSegmentIndex::from(segment_index),
                segment_root: SegmentRoot::default(),
            },
        )
        .collect::<Vec<_>>();

    SuperSegment {
        header: SuperSegmentHeader {
            index: SuperSegmentIndex::from(super_segment_index).into(),
            root: SuperSegmentRoot::default(),
            prev_super_segment_header_hash: Blake3Hash::default(),
            max_segment_index: SegmentIndex::from(*segment_indices.end()).into(),
            target_beacon_chain_block_number: BlockNumber::ZERO.into(),
            num_segments: u32::try_from(segment_roots.len()).unwrap(),
        },
        segment_roots: segment_roots.into(),
    }
}

/// Super segment indices of cached super segments containing global segment indices `0..=max`
fn cached_super_segment_indices(
    cached_super_segments: &CachedSuperSegments,
    max_segment_index: u64,
) -> Vec<Option<u64>> {
    (0..=max_segment_index)
        .map(|segment_index| {
            cached_super_segments
                .get_for_segment_index(SegmentIndex::from(segment_index))
                .map(|super_segment| u64::from(super_segment.header.index.as_inner()))
        })
        .collect()
}

#[test]
fn retained_segments_end_at_the_last_segment() {
    let is_retained = |retained_segments, local_segment_index, last_segment_index| {
        CachedSuperSegments::new(NonZeroU64::new(retained_segments).unwrap()).is_retained(
            LocalSegmentIndex::from(local_segment_index),
            LocalSegmentIndex::from(last_segment_index),
        )
    };

    assert!(!is_retained(3, 3, 6));
    assert!(is_retained(3, 4, 6));
    assert!(is_retained(3, 6, 6));
    assert!(is_retained(3, 0, 1));
    assert!(!is_retained(1, 5, 6));
    assert!(is_retained(1, 6, 6));
}

#[test]
fn super_segments_without_retained_segments_are_evicted() {
    let mut cached_super_segments = CachedSuperSegments::new(NonZeroU64::new(3).unwrap());

    cached_super_segments.add(super_segment(0, 0..=1), LocalSegmentIndex::from(1));
    cached_super_segments.add(super_segment(1, 2..=3), LocalSegmentIndex::from(3));
    // Segment 1 is still retained
    assert_eq!(
        cached_super_segment_indices(&cached_super_segments, 3),
        [Some(0), Some(0), Some(1), Some(1)]
    );

    cached_super_segments.add(super_segment(2, 4..=4), LocalSegmentIndex::from(4));
    assert_eq!(
        cached_super_segment_indices(&cached_super_segments, 4),
        [None, None, Some(1), Some(1), Some(2)]
    );

    // A last segment index behind the added super segment keeps more super segments
    cached_super_segments.add(super_segment(3, 5..=6), LocalSegmentIndex::from(5));
    assert_eq!(
        cached_super_segment_indices(&cached_super_segments, 6),
        [None, None, Some(1), Some(1), Some(2), Some(3), Some(3)]
    );

    cached_super_segments.add(super_segment(4, 7..=7), LocalSegmentIndex::from(7));
    assert_eq!(
        cached_super_segment_indices(&cached_super_segments, 7),
        [None, None, None, None, None, Some(3), Some(3), Some(4)]
    );
}
