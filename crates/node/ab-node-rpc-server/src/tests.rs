use crate::{BlockSignatureSenders, CachedSuperSegments, FarmerRpcApiError};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::block::header::{BlockHeaderEd25519Seal, OwnedBlockHeaderSeal};
use ab_core_primitives::ed25519::{Ed25519PublicKey, Ed25519Signature};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::segments::{
    LocalSegmentIndex, SegmentIndex, SegmentPosition, SegmentRoot, ShardSegmentRootWithPosition,
    SuperSegment, SuperSegmentHeader, SuperSegmentIndex, SuperSegmentRoot,
};
use ab_core_primitives::shard::ShardIndex;
use ab_farmer_rpc_primitives::BlockSealResponse;
use ed25519_dalek::{Signer, SigningKey};
use futures::channel::oneshot;
use std::assert_matches;
use std::num::NonZeroU64;
use std::ops::RangeInclusive;

fn seal(signing_key: &SigningKey, pre_seal_hash: &Blake3Hash) -> OwnedBlockHeaderSeal {
    OwnedBlockHeaderSeal::Ed25519(BlockHeaderEd25519Seal {
        public_key: Ed25519PublicKey::from(signing_key.verifying_key()),
        signature: Ed25519Signature::from(signing_key.sign(pre_seal_hash.as_bytes())),
    })
}

/// Senders waiting for a seal of `signing_key` for `pre_seal_hash`
fn waiting_senders(
    signing_key: &SigningKey,
    pre_seal_hash: Blake3Hash,
) -> (
    BlockSignatureSenders,
    oneshot::Receiver<OwnedBlockHeaderSeal>,
) {
    let (seal_sender, seal_receiver) = oneshot::channel();
    let senders = BlockSignatureSenders {
        current_pre_seal_hash: pre_seal_hash,
        current_public_key_hash: Ed25519PublicKey::from(signing_key.verifying_key()).hash(),
        senders: vec![seal_sender],
    };

    (senders, seal_receiver)
}

#[test]
fn valid_seal_is_delivered() {
    let signing_key = SigningKey::from([1; _]);
    let pre_seal_hash = Blake3Hash::new([2; _]);
    let (mut senders, mut seal_receiver) = waiting_senders(&signing_key, pre_seal_hash);
    let seal = seal(&signing_key, &pre_seal_hash);

    senders
        .submit_seal(BlockSealResponse {
            pre_seal_hash,
            seal,
        })
        .unwrap();

    let received_seal = seal_receiver.try_recv().unwrap().unwrap();
    assert_eq!(
        received_seal.as_ref().public_key_hash(),
        seal.as_ref().public_key_hash()
    );
    assert!(received_seal.as_ref().is_seal_valid(&pre_seal_hash));
    assert!(senders.senders.is_empty());
}

#[test]
fn seal_of_another_public_key_is_rejected() {
    let signing_key = SigningKey::from([1; _]);
    let pre_seal_hash = Blake3Hash::new([2; _]);
    let (mut senders, mut seal_receiver) = waiting_senders(&signing_key, pre_seal_hash);
    // Valid signature, but not of the farmer that created the solution
    let other_signing_key = SigningKey::from([3; _]);
    let other_public_key_hash = Ed25519PublicKey::from(other_signing_key.verifying_key()).hash();

    let result = senders.submit_seal(BlockSealResponse {
        pre_seal_hash,
        seal: seal(&other_signing_key, &pre_seal_hash),
    });
    let Err(FarmerRpcApiError::InvalidBlockSeal {
        pre_seal_hash: error_pre_seal_hash,
        public_key_hash,
    }) = result
    else {
        panic!("Unexpected result {result:?}");
    };
    assert_eq!(
        (error_pre_seal_hash, public_key_hash),
        (pre_seal_hash, other_public_key_hash)
    );
    assert_eq!(senders.senders.len(), 1);

    // A valid seal still completes the block
    senders
        .submit_seal(BlockSealResponse {
            pre_seal_hash,
            seal: seal(&signing_key, &pre_seal_hash),
        })
        .unwrap();
    assert_matches!(seal_receiver.try_recv(), Ok(Some(_)));
}

#[test]
fn seal_with_invalid_signature_is_rejected() {
    let signing_key = SigningKey::from([1; _]);
    let pre_seal_hash = Blake3Hash::new([2; _]);
    let (mut senders, mut seal_receiver) = waiting_senders(&signing_key, pre_seal_hash);

    // The expected public key, but signature of another pre-seal hash
    let result = senders.submit_seal(BlockSealResponse {
        pre_seal_hash,
        seal: seal(&signing_key, &Blake3Hash::new([3; _])),
    });
    let Err(FarmerRpcApiError::InvalidBlockSeal {
        pre_seal_hash: error_pre_seal_hash,
        public_key_hash,
    }) = result
    else {
        panic!("Unexpected result {result:?}");
    };
    assert_eq!(
        (error_pre_seal_hash, public_key_hash),
        (pre_seal_hash, senders.current_public_key_hash)
    );
    assert_eq!(senders.senders.len(), 1);

    // A valid seal still completes the block
    senders
        .submit_seal(BlockSealResponse {
            pre_seal_hash,
            seal: seal(&signing_key, &pre_seal_hash),
        })
        .unwrap();
    assert_matches!(seal_receiver.try_recv(), Ok(Some(_)));
}

#[test]
fn seal_for_another_pre_seal_hash_is_ignored() {
    let signing_key = SigningKey::from([1; _]);
    let pre_seal_hash = Blake3Hash::new([2; _]);
    let (mut senders, mut seal_receiver) = waiting_senders(&signing_key, pre_seal_hash);
    let other_pre_seal_hash = Blake3Hash::new([3; _]);

    senders
        .submit_seal(BlockSealResponse {
            pre_seal_hash: other_pre_seal_hash,
            seal: seal(&signing_key, &other_pre_seal_hash),
        })
        .unwrap();
    assert_eq!(senders.senders.len(), 1);
    assert_matches!(seal_receiver.try_recv(), Ok(None));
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
