use crate::block::header::owned::{
    GenericOwnedBlockHeader, OwnedBeaconChainHeader, OwnedBeaconChainHeaderError, OwnedBlockHeader,
    OwnedIntermediateShardHeader, OwnedIntermediateShardHeaderError, OwnedLeafShardHeader,
    OwnedLeafShardHeaderError,
};
use crate::block::header::{
    BeaconChainHeader, BlockHeader, BlockHeaderBeaconChainReference, BlockHeaderConsensusInfo,
    BlockHeaderConsensusParameters, BlockHeaderConsistencyError,
    BlockHeaderFixedConsensusParameters, BlockHeaderPotParametersChange, BlockHeaderPrefix,
    BlockHeaderResult, BlockHeaderSeal, BlockHeaderWotsPlusCSeal, GenericBlockHeader,
    IntermediateShardHeader, LeafShardHeader, OwnedBlockHeaderConsensusParameters,
    SealKeyCommitmentProof,
};
use crate::block::{BlockNumber, BlockRoot, BlockTimestamp};
use crate::farm_commitments::SealKeyHashingKeys;
use crate::hashes::Blake3Hash;
use crate::pot::{PotOutput, PotParametersChange, SlotNumber};
use crate::segments::SuperSegmentRoot;
use crate::shard::{NumShards, NumShardsUnchecked, RealShardKind, ShardIndex, ShardKind};
use crate::solutions::{ShardMembershipCommitmentsRoot, Solution, SolutionRange};
use crate::trees::SealKeyCommitmentsMerkleTree;
use crate::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSecretSeed,
};
use ab_aligned_buffer::OwnedAlignedBuffer;
use ab_aligned_buffer::alignment::Align16;
use ab_io_type::trivial_type::TrivialType;
use cast_as::CastFrom;
use core::num::{NonZeroU16, NonZeroU32};

fn prefix(shard_index: u32) -> BlockHeaderPrefix {
    BlockHeaderPrefix {
        number: BlockNumber::ZERO,
        shard_index: ShardIndex::new(shard_index).unwrap(),
        padding_0: [0; _],
        timestamp: BlockTimestamp::default(),
        parent_root: BlockRoot::default(),
        mmr_root: Blake3Hash::default(),
    }
}

fn result() -> BlockHeaderResult {
    BlockHeaderResult {
        body_root: Blake3Hash::default(),
        state_root: Blake3Hash::default(),
    }
}

fn consensus_info() -> BlockHeaderConsensusInfo {
    BlockHeaderConsensusInfo {
        slot: SlotNumber::ZERO,
        proof_of_time: PotOutput::default(),
        future_proof_of_time: PotOutput::default(),
        solution: Solution::genesis_solution(),
    }
}

fn beacon_chain_reference() -> BlockHeaderBeaconChainReference {
    BlockHeaderBeaconChainReference {
        number: BlockNumber::ZERO,
        root: BlockRoot::default(),
    }
}

fn seal() -> BlockHeaderWotsPlusCSeal {
    BlockHeaderWotsPlusCSeal::default()
}

fn consensus_parameters() -> OwnedBlockHeaderConsensusParameters {
    OwnedBlockHeaderConsensusParameters {
        fixed_parameters: BlockHeaderFixedConsensusParameters {
            solution_range: SolutionRange::MAX,
            slot_iterations: NonZeroU32::MIN,
            num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
        },
        super_segment_root: None,
        next_solution_range: None,
        pot_parameters_change: None,
    }
}

/// Prefixes that are not consistent with a header of `shard_kind` with `prefix`, each with the
/// error it is rejected with
fn inconsistent_parts(
    prefix: BlockHeaderPrefix,
    shard_kind: RealShardKind,
) -> Vec<(BlockHeaderPrefix, BlockHeaderConsistencyError)> {
    let mut parts = Vec::new();

    parts.push((
        BlockHeaderPrefix {
            padding_0: [0, 0, 0, 1],
            ..prefix
        },
        BlockHeaderConsistencyError::NonZeroPrefixPadding,
    ));

    let mut out_of_range_shard_index = ShardIndex::BEACON_CHAIN;
    *out_of_range_shard_index.as_bytes_mut() = (ShardIndex::MAX_SHARD_INDEX + 1).to_le_bytes();
    let shard_indices = [
        ShardIndex::BEACON_CHAIN,
        ShardIndex::new(1).unwrap(),
        ShardIndex::new(1 | (1 << 10)).unwrap(),
        // Phantom shard
        ShardIndex::new(1 << 10).unwrap(),
        out_of_range_shard_index,
    ];
    for shard_index in shard_indices {
        if shard_index.shard_kind().and_then(ShardKind::to_real) == Some(shard_kind) {
            continue;
        }
        parts.push((
            BlockHeaderPrefix {
                shard_index,
                ..prefix
            },
            BlockHeaderConsistencyError::InvalidShardIndex {
                shard_index,
                shard_kind,
            },
        ));
    }

    parts
}

/// `header` bytes with the prefix and consensus info replaced
fn with_shared_parts(
    header: &[u8],
    prefix: &BlockHeaderPrefix,
    consensus_info: &BlockHeaderConsensusInfo,
) -> OwnedAlignedBuffer {
    let consensus_info_offset = usize::cast_from(BlockHeaderPrefix::SIZE + BlockHeaderResult::SIZE);
    let bytes = [
        prefix.as_bytes(),
        &header[usize::cast_from(BlockHeaderPrefix::SIZE)..consensus_info_offset],
        consensus_info.as_bytes(),
        &header[consensus_info_offset + usize::cast_from(BlockHeaderConsensusInfo::SIZE)..],
    ]
    .concat();
    OwnedAlignedBuffer::from_bytes(&bytes)
}

/// Check that `buffer` contains `bytes_before` and then `header`, and that the header parses
fn check_written_header<Header>(buffer: &OwnedAlignedBuffer, bytes_before: &[u8], header: &Header)
where
    Header: GenericOwnedBlockHeader,
{
    let (written_bytes_before, header_bytes) = buffer.as_slice().split_at(bytes_before.len());
    assert_eq!(written_bytes_before, bytes_before);
    assert!(
        header_bytes == header.buffer().as_slice(),
        "Header must be written after the bytes before it"
    );

    let (parsed_header, remainder) = BlockHeader::try_from_bytes(header_bytes).unwrap();
    assert!(remainder.is_empty());
    assert_eq!(*parsed_header.root(), *header.root());
}

/// The buffer of an owned header, which keeps the capacity it was allocated with unless it had to
/// grow
fn into_buffer<Header>(header: Header) -> OwnedAlignedBuffer
where
    Header: GenericOwnedBlockHeader,
{
    let buffer = header.buffer().clone();
    // The buffer is not shared anymore after this, so it is reused rather than copied
    drop(header);
    buffer.into_owned()
}

#[test]
fn max_allocation_is_enough_for_largest_headers() {
    let super_segment_root = SuperSegmentRoot::from([1; _]);
    let pot_parameters_change = BlockHeaderPotParametersChange::from(PotParametersChange {
        slot: SlotNumber::ZERO,
        slot_iterations: NonZeroU32::MIN,
        entropy: Blake3Hash::default(),
    });
    let fixed_parameters = BlockHeaderFixedConsensusParameters {
        solution_range: SolutionRange::MAX,
        slot_iterations: NonZeroU32::MIN,
        num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
    };
    // With all optional consensus parameters the header is as large as it can be, without them it
    // is smaller
    for (consensus_parameters, largest) in [
        (
            OwnedBlockHeaderConsensusParameters {
                fixed_parameters,
                super_segment_root: Some(super_segment_root),
                next_solution_range: Some(SolutionRange::MAX),
                pot_parameters_change: Some(pot_parameters_change),
            },
            true,
        ),
        (
            OwnedBlockHeaderConsensusParameters {
                fixed_parameters,
                super_segment_root: None,
                next_solution_range: None,
                pot_parameters_change: None,
            },
            false,
        ),
    ] {
        let header = OwnedBeaconChainHeader::from_parts(
            &prefix(0),
            &result(),
            &consensus_info(),
            &Blake3Hash::default(),
            &consensus_parameters,
        )
        .unwrap()
        .with_seal(BlockHeaderSeal::WotsPlusC(&seal()));
        let buffer = into_buffer(header);
        assert_eq!(buffer.capacity(), OwnedBeaconChainHeader::MAX_ALLOCATION);
        assert_eq!(buffer.len() == buffer.capacity(), largest);
    }
    assert_eq!(OwnedBeaconChainHeader::MAX_ALLOCATION, 2746);

    // Intermediate shard headers have a fixed size
    let header = OwnedIntermediateShardHeader::from_parts(
        &prefix(1),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &Blake3Hash::default(),
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::WotsPlusC(&seal()));
    let buffer = into_buffer(header);
    assert_eq!(
        buffer.capacity(),
        OwnedIntermediateShardHeader::MAX_ALLOCATION
    );
    assert_eq!(buffer.len(), buffer.capacity());
    assert_eq!(OwnedIntermediateShardHeader::MAX_ALLOCATION, 2685);

    let header = OwnedLeafShardHeader::from_parts(
        &prefix(1 | (1 << 10)),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::WotsPlusC(&seal()));
    let buffer = into_buffer(header);
    assert_eq!(buffer.capacity(), OwnedLeafShardHeader::MAX_ALLOCATION);
    assert_eq!(buffer.len(), buffer.capacity());
}

#[test]
fn inconsistent_parts_are_rejected_by_from_parts_and_parser() {
    let seal = seal();
    let seal = BlockHeaderSeal::WotsPlusC(&seal);
    let child_shard_blocks_root = Blake3Hash::default();

    let prefix = prefix(0);
    let header = OwnedBeaconChainHeader::from_parts(
        &prefix,
        &result(),
        &consensus_info(),
        &child_shard_blocks_root,
        &consensus_parameters(),
    )
    .unwrap()
    .with_seal(seal);
    let header = header.buffer().as_slice();
    let bytes = with_shared_parts(header, &prefix, &consensus_info());
    assert!(BeaconChainHeader::try_from_bytes(bytes.as_slice()).is_some());
    for (prefix, error) in inconsistent_parts(prefix, RealShardKind::BeaconChain) {
        // Sealing parses the header, so inconsistent parts must be rejected before it
        let maybe_header = OwnedBeaconChainHeader::from_parts(
            &prefix,
            &result(),
            &consensus_info(),
            &child_shard_blocks_root,
            &consensus_parameters(),
        )
        .map(|unsealed| unsealed.with_seal(seal));
        assert_eq!(maybe_header.err(), Some(error));

        let bytes = with_shared_parts(header, &prefix, &consensus_info());
        assert!(BeaconChainHeader::try_from_bytes(bytes.as_slice()).is_none());

        // Shard indices without a real shard kind are rejected before parsing a header of any
        // kind, and bytes of a beacon chain header are not a valid header of another kind
        if prefix
            .shard_index
            .shard_kind()
            .and_then(ShardKind::to_real)
            .is_none()
        {
            assert_eq!(BlockHeader::shard_kind_from_bytes(bytes.as_slice()), None);
        }
        assert!(BlockHeader::try_from_bytes(bytes.as_slice()).is_none());
        let bytes = bytes.into_shared();
        let returned_buffer = OwnedBlockHeader::from_buffer(bytes.clone()).unwrap_err();
        assert!(returned_buffer.as_slice() == bytes.as_slice());
    }

    let prefix = self::prefix(1);
    let header = OwnedIntermediateShardHeader::from_parts(
        &prefix,
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &child_shard_blocks_root,
    )
    .unwrap()
    .with_seal(seal);
    let header = header.buffer().as_slice();
    let bytes = with_shared_parts(header, &prefix, &consensus_info());
    assert!(IntermediateShardHeader::try_from_bytes(bytes.as_slice()).is_some());
    for (prefix, error) in inconsistent_parts(prefix, RealShardKind::IntermediateShard) {
        let maybe_header = OwnedIntermediateShardHeader::from_parts(
            &prefix,
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &child_shard_blocks_root,
        )
        .map(|unsealed| unsealed.with_seal(seal));
        assert_eq!(maybe_header.err(), Some(error));

        let bytes = with_shared_parts(header, &prefix, &consensus_info());
        assert!(IntermediateShardHeader::try_from_bytes(bytes.as_slice()).is_none());
    }

    let prefix = self::prefix(1 | (1 << 10));
    let header = OwnedLeafShardHeader::from_parts(
        &prefix,
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
    )
    .unwrap()
    .with_seal(seal);
    let header = header.buffer().as_slice();
    let bytes = with_shared_parts(header, &prefix, &consensus_info());
    assert!(LeafShardHeader::try_from_bytes(bytes.as_slice()).is_some());
    for (prefix, error) in inconsistent_parts(prefix, RealShardKind::LeafShard) {
        let maybe_header = OwnedLeafShardHeader::from_parts(
            &prefix,
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
        )
        .map(|unsealed| unsealed.with_seal(seal));
        assert_eq!(maybe_header.err(), Some(error));

        let bytes = with_shared_parts(header, &prefix, &consensus_info());
        assert!(LeafShardHeader::try_from_bytes(bytes.as_slice()).is_none());
    }
}

/// Check that the seal of `header` recovers `seal_key_commitments_root` with `hashing_keys` and
/// covers all bytes before it: changing the last byte before the seal or the last byte of the
/// signature makes it recover another root, if any
fn check_seal_covers_bytes_before_it<Header>(
    header: &Header,
    hashing_keys: &SealKeyHashingKeys,
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
) where
    Header: GenericOwnedBlockHeader,
{
    let recovered_root = |bytes: &[u8]| {
        let (parsed_header, _remainder) = BlockHeader::try_from_bytes(bytes).unwrap();
        parsed_header
            .seal
            .seal_key_commitments_root(hashing_keys, &parsed_header.pre_seal_hash())
    };

    let bytes = header.buffer().as_slice();
    assert_eq!(recovered_root(bytes), Some(seal_key_commitments_root));

    let seal_offset = bytes.len() - usize::cast_from(BlockHeaderSeal::MAX_SIZE);
    for offset in [seal_offset - 1, bytes.len() - 1] {
        let mut modified_bytes = OwnedAlignedBuffer::<Align16>::from_bytes(bytes);
        modified_bytes.as_mut_slice()[offset] ^= 1;
        assert_ne!(
            recovered_root(modified_bytes.as_slice()),
            Some(seal_key_commitments_root),
            "Byte at offset {offset} flipped"
        );
    }
}

#[test]
#[cfg_attr(miri, ignore = "Generates keys and signs, too slow under Miri")]
fn seals_are_signatures_of_pre_seal_hashes() {
    let secret_seed = WotsPlusCSealSecretSeed::new([1; _]);
    let hashing_keys = SealKeyHashingKeys::derive(
        &BlockRoot::default(),
        &ShardMembershipCommitmentsRoot::default(),
    );
    let key_index = WotsPlusCSealKeyIndex::new(1).unwrap();
    // Siblings of the public key are arbitrary
    let path = SealKeyCommitmentProof::default();
    let seal_key_commitments_root = SealKeyCommitmentsMerkleTree::root_from_proof(
        &hashing_keys.seal_key_commitments_tree_key,
        &path,
        usize::from(key_index),
        *secret_seed
            .public_key(&hashing_keys.wots_public_seed, key_index)
            .as_bytes(),
    )
    .unwrap();
    let seal_of = |pre_seal_hash: Blake3Hash| BlockHeaderWotsPlusCSeal {
        key_index,
        path,
        signature: secret_seed
            .sign(&hashing_keys.wots_public_seed, key_index, &pre_seal_hash)
            .unwrap(),
    };
    // The PoT parameters change comes right before the seal and can have any entropy
    let consensus_parameters = OwnedBlockHeaderConsensusParameters {
        pot_parameters_change: Some(BlockHeaderPotParametersChange::from(PotParametersChange {
            slot: SlotNumber::from(1),
            slot_iterations: NonZeroU32::MIN,
            entropy: Blake3Hash::new([2; _]),
        })),
        ..consensus_parameters()
    };

    let unsealed = OwnedBeaconChainHeader::from_parts(
        &prefix(0),
        &result(),
        &consensus_info(),
        &Blake3Hash::default(),
        &consensus_parameters,
    )
    .unwrap();
    let seal = seal_of(unsealed.pre_seal_hash());
    check_seal_covers_bytes_before_it(
        &unsealed.with_seal(BlockHeaderSeal::WotsPlusC(&seal)),
        &hashing_keys,
        seal_key_commitments_root,
    );

    let unsealed = OwnedIntermediateShardHeader::from_parts(
        &prefix(1),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &Blake3Hash::default(),
    )
    .unwrap();
    let seal = seal_of(unsealed.pre_seal_hash());
    check_seal_covers_bytes_before_it(
        &unsealed.with_seal(BlockHeaderSeal::WotsPlusC(&seal)),
        &hashing_keys,
        seal_key_commitments_root,
    );

    let unsealed = OwnedLeafShardHeader::from_parts(
        &prefix(1 | (1 << 10)),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
    )
    .unwrap();
    let seal = seal_of(unsealed.pre_seal_hash());
    check_seal_covers_bytes_before_it(
        &unsealed.with_seal(BlockHeaderSeal::WotsPlusC(&seal)),
        &hashing_keys,
        seal_key_commitments_root,
    );
}

#[test]
fn from_parts_into_writes_headers_that_seal_like_owned_ones() {
    let child_shard_blocks_root = Blake3Hash::new([1; _]);
    let consensus_parameters = OwnedBlockHeaderConsensusParameters {
        fixed_parameters: BlockHeaderFixedConsensusParameters {
            solution_range: SolutionRange::MAX,
            slot_iterations: NonZeroU32::MIN,
            num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
        },
        super_segment_root: None,
        next_solution_range: None,
        pot_parameters_change: None,
    };
    let seal = seal();
    let seal = BlockHeaderSeal::WotsPlusC(&seal);
    // Headers are written after these bytes
    let bytes_before = [1, 2, 3];

    let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
    let unsealed = OwnedBeaconChainHeader::from_parts_into(
        &prefix(0),
        &result(),
        &consensus_info(),
        &child_shard_blocks_root,
        &consensus_parameters,
        &mut buffer,
    )
    .unwrap();
    let owned_unsealed = OwnedBeaconChainHeader::from_parts(
        &prefix(0),
        &result(),
        &consensus_info(),
        &child_shard_blocks_root,
        &consensus_parameters,
    )
    .unwrap();
    assert_eq!(unsealed.pre_seal_hash(), owned_unsealed.pre_seal_hash());
    unsealed.with_seal(seal);
    let header = owned_unsealed.with_seal(seal);
    assert_eq!(buffer.as_slice()[..3], bytes_before);
    assert_eq!(buffer.as_slice()[3..], *header.buffer().as_slice());

    let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
    let unsealed = OwnedIntermediateShardHeader::from_parts_into(
        &prefix(1),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &child_shard_blocks_root,
        &mut buffer,
    )
    .unwrap();
    let owned_unsealed = OwnedIntermediateShardHeader::from_parts(
        &prefix(1),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &child_shard_blocks_root,
    )
    .unwrap();
    assert_eq!(unsealed.pre_seal_hash(), owned_unsealed.pre_seal_hash());
    unsealed.with_seal(seal);
    let header = owned_unsealed.with_seal(seal);
    assert_eq!(buffer.as_slice()[..3], bytes_before);
    assert_eq!(buffer.as_slice()[3..], *header.buffer().as_slice());

    let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
    let unsealed = OwnedLeafShardHeader::from_parts_into(
        &prefix(1 | (1 << 10)),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &mut buffer,
    )
    .unwrap();
    let owned_unsealed = OwnedLeafShardHeader::from_parts(
        &prefix(1 | (1 << 10)),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
    )
    .unwrap();
    assert_eq!(unsealed.pre_seal_hash(), owned_unsealed.pre_seal_hash());
    unsealed.with_seal(seal);
    let header = owned_unsealed.with_seal(seal);
    assert_eq!(buffer.as_slice()[..3], bytes_before);
    assert_eq!(buffer.as_slice()[3..], *header.buffer().as_slice());
}

#[test]
fn from_parts_into_rejects_inconsistent_parts() {
    let child_shard_blocks_root = Blake3Hash::default();
    // Nothing must be written after these bytes on error
    let bytes_before = [1, 2, 3];

    for (prefix, error) in inconsistent_parts(prefix(0), RealShardKind::BeaconChain) {
        let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
        let header = OwnedBeaconChainHeader::from_parts_into(
            &prefix,
            &result(),
            &consensus_info(),
            &child_shard_blocks_root,
            &consensus_parameters(),
            &mut buffer,
        );
        let Err(OwnedBeaconChainHeaderError::InvalidParts { error: actual }) = header else {
            panic!("Unexpected header {header:?}");
        };
        assert_eq!(actual, error);
        assert_eq!(buffer.as_slice(), bytes_before);
    }

    for (prefix, error) in inconsistent_parts(prefix(1), RealShardKind::IntermediateShard) {
        let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
        let header = OwnedIntermediateShardHeader::from_parts_into(
            &prefix,
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &child_shard_blocks_root,
            &mut buffer,
        );
        let Err(OwnedIntermediateShardHeaderError::InvalidParts { error: actual }) = header else {
            panic!("Unexpected header {header:?}");
        };
        assert_eq!(actual, error);
        assert_eq!(buffer.as_slice(), bytes_before);
    }

    for (prefix, error) in inconsistent_parts(prefix(1 | (1 << 10)), RealShardKind::LeafShard) {
        let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
        let header = OwnedLeafShardHeader::from_parts_into(
            &prefix,
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &mut buffer,
        );
        let Err(OwnedLeafShardHeaderError::InvalidParts { error: actual }) = header else {
            panic!("Unexpected header {header:?}");
        };
        assert_eq!(actual, error);
        assert_eq!(buffer.as_slice(), bytes_before);
    }
}

#[test]
fn from_parts_into_writes_headers_that_parse() {
    let child_shard_blocks_root = Blake3Hash::new([1; _]);
    let super_segment_root = SuperSegmentRoot::from([1; _]);
    let pot_parameters_change = BlockHeaderPotParametersChange::from(PotParametersChange {
        slot: SlotNumber::ZERO,
        slot_iterations: NonZeroU32::MIN,
        entropy: Blake3Hash::default(),
    });
    let largest_consensus_parameters = OwnedBlockHeaderConsensusParameters {
        super_segment_root: Some(super_segment_root),
        next_solution_range: Some(SolutionRange::MAX),
        pot_parameters_change: Some(pot_parameters_change),
        ..consensus_parameters()
    };
    let seal = seal();
    let seal = BlockHeaderSeal::WotsPlusC(&seal);

    // Headers are written after 8-byte aligned numbers of bytes, which the parser requires
    for num_bytes_before in [0, 8, 16] {
        let bytes_before = vec![1; num_bytes_before];

        // Beacon chain headers have different sizes depending on consensus parameters
        for consensus_parameters in [consensus_parameters(), largest_consensus_parameters] {
            let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
            let unsealed = OwnedBeaconChainHeader::from_parts_into(
                &prefix(0),
                &result(),
                &consensus_info(),
                &child_shard_blocks_root,
                &consensus_parameters,
                &mut buffer,
            )
            .unwrap();
            unsealed.with_seal(seal);
            let header = OwnedBeaconChainHeader::from_parts(
                &prefix(0),
                &result(),
                &consensus_info(),
                &child_shard_blocks_root,
                &consensus_parameters,
            )
            .unwrap()
            .with_seal(seal);
            check_written_header(&buffer, &bytes_before, &header);
        }

        let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
        let unsealed = OwnedIntermediateShardHeader::from_parts_into(
            &prefix(1),
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &child_shard_blocks_root,
            &mut buffer,
        )
        .unwrap();
        unsealed.with_seal(seal);
        let header = OwnedIntermediateShardHeader::from_parts(
            &prefix(1),
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &child_shard_blocks_root,
        )
        .unwrap()
        .with_seal(seal);
        check_written_header(&buffer, &bytes_before, &header);

        let mut buffer = OwnedAlignedBuffer::from_bytes(&bytes_before);
        let unsealed = OwnedLeafShardHeader::from_parts_into(
            &prefix(1 | (1 << 10)),
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &mut buffer,
        )
        .unwrap();
        unsealed.with_seal(seal);
        let header = OwnedLeafShardHeader::from_parts(
            &prefix(1 | (1 << 10)),
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
        )
        .unwrap()
        .with_seal(seal);
        check_written_header(&buffer, &bytes_before, &header);
    }
}

#[test]
fn header_roots_commit_to_child_block_roots() {
    let consensus_parameters = OwnedBlockHeaderConsensusParameters {
        fixed_parameters: BlockHeaderFixedConsensusParameters {
            solution_range: SolutionRange::MAX,
            slot_iterations: NonZeroU32::MIN,
            num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
        },
        super_segment_root: None,
        next_solution_range: None,
        pot_parameters_change: None,
    };
    let seal = seal();
    let seal = BlockHeaderSeal::WotsPlusC(&seal);
    // Headers that only differ in the root of child block roots
    let child_shard_blocks_roots = [Blake3Hash::default(), Blake3Hash::new([1; _])];

    let [header_a, header_b] = child_shard_blocks_roots.map(|intermediate_shard_blocks_root| {
        OwnedBeaconChainHeader::from_parts(
            &prefix(0),
            &result(),
            &consensus_info(),
            &intermediate_shard_blocks_root,
            &consensus_parameters,
        )
        .unwrap()
        .with_seal(seal)
    });
    for (header, root) in [&header_a, &header_b]
        .into_iter()
        .zip(&child_shard_blocks_roots)
    {
        assert_eq!(header.header().intermediate_shard_blocks_root(), root);
    }
    assert_ne!(*header_a.root(), *header_b.root());
    assert_ne!(
        header_a.header().pre_seal_hash(),
        header_b.header().pre_seal_hash()
    );

    let [header_a, header_b] = child_shard_blocks_roots.map(|leaf_shard_blocks_root| {
        OwnedIntermediateShardHeader::from_parts(
            &prefix(1),
            &result(),
            &consensus_info(),
            &beacon_chain_reference(),
            &leaf_shard_blocks_root,
        )
        .unwrap()
        .with_seal(seal)
    });
    for (header, root) in [&header_a, &header_b]
        .into_iter()
        .zip(&child_shard_blocks_roots)
    {
        assert_eq!(header.header().leaf_shard_blocks_root(), root);
    }
    assert_ne!(*header_a.root(), *header_b.root());
    assert_ne!(
        header_a.header().pre_seal_hash(),
        header_b.header().pre_seal_hash()
    );
}

#[test]
fn fixed_consensus_parameters_from_unaligned_bytes() {
    let fixed_parameters = BlockHeaderFixedConsensusParameters {
        solution_range: SolutionRange::MAX,
        slot_iterations: NonZeroU32::MIN,
        num_shards: NumShards::new(NonZeroU16::new(2).unwrap(), NonZeroU16::new(3).unwrap())
            .unwrap(),
    };
    // Written like in headers, but after one byte of an aligned buffer, which puts the number of
    // shards at an odd address
    let bytes = [
        &[0][..],
        fixed_parameters.solution_range.as_bytes(),
        &fixed_parameters.slot_iterations.get().to_le_bytes(),
        NumShardsUnchecked::from(fixed_parameters.num_shards).as_bytes(),
        &[1],
    ]
    .concat();
    let buffer = OwnedAlignedBuffer::<Align16>::from_bytes(&bytes);

    assert_eq!(
        BlockHeaderFixedConsensusParameters::try_from_bytes(&buffer.as_slice()[1..]),
        Some((fixed_parameters, &[1][..]))
    );
}

#[test]
fn invalid_consensus_parameters_are_rejected() {
    let fixed_parameters_bytes = |slot_iterations: u32, num_shards: NumShardsUnchecked| {
        [
            &SolutionRange::MAX.as_bytes()[..],
            &slot_iterations.to_le_bytes(),
            num_shards.as_bytes(),
        ]
        .concat()
    };
    let num_shards = NumShardsUnchecked {
        intermediate_shards: 1,
        leaf_shards_per_intermediate_shard: 1,
    };
    assert_eq!(
        BlockHeaderFixedConsensusParameters::try_from_bytes(&fixed_parameters_bytes(1, num_shards)),
        Some((
            BlockHeaderFixedConsensusParameters {
                solution_range: SolutionRange::MAX,
                slot_iterations: NonZeroU32::MIN,
                num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
            },
            &[][..]
        ))
    );
    for (slot_iterations, num_shards) in [
        (0, num_shards),
        (
            1,
            NumShardsUnchecked {
                intermediate_shards: 0,
                ..num_shards
            },
        ),
        (
            1,
            NumShardsUnchecked {
                leaf_shards_per_intermediate_shard: 0,
                ..num_shards
            },
        ),
        // More intermediate shards than shard indices have room for
        (
            1,
            NumShardsUnchecked {
                intermediate_shards: 1024,
                ..num_shards
            },
        ),
    ] {
        assert!(
            BlockHeaderFixedConsensusParameters::try_from_bytes(&fixed_parameters_bytes(
                slot_iterations,
                num_shards
            ))
            .is_none(),
            "{slot_iterations} slot iterations, {num_shards:?}"
        );
    }
    {
        let mut bytes = fixed_parameters_bytes(1, num_shards);
        bytes[..SolutionRange::SIZE].fill(0);
        assert!(
            BlockHeaderFixedConsensusParameters::try_from_bytes(&bytes).is_none(),
            "Zero solution range"
        );
    }

    let pot_parameters_change_bytes = |slot_iterations: u32| {
        [
            &SlotNumber::from(1).to_bytes()[..],
            &slot_iterations.to_le_bytes(),
            Blake3Hash::new([2; _]).as_bytes(),
        ]
        .concat()
    };
    let valid_pot_parameters_change_bytes = pot_parameters_change_bytes(1);
    let (pot_parameters_change, remainder) =
        BlockHeaderPotParametersChange::try_from_bytes(&valid_pot_parameters_change_bytes).unwrap();
    assert!(remainder.is_empty());
    assert_eq!(
        PotParametersChange::from(*pot_parameters_change),
        PotParametersChange {
            slot: SlotNumber::from(1),
            slot_iterations: NonZeroU32::MIN,
            entropy: Blake3Hash::new([2; _]),
        }
    );
    assert!(
        BlockHeaderPotParametersChange::try_from_bytes(&pot_parameters_change_bytes(0)).is_none()
    );

    // Bytes for all optional parameters follow the bitflags, so only unexpected bitflags are
    // rejected
    let optional_parameters_bytes = [
        SuperSegmentRoot::from([3; _]).as_ref(),
        SolutionRange::new(4).unwrap().as_bytes(),
        &valid_pot_parameters_change_bytes,
    ]
    .concat();
    for bitflags in 0..=u8::MAX {
        let bytes = [
            fixed_parameters_bytes(1, num_shards).as_slice(),
            &[bitflags],
            &optional_parameters_bytes,
        ]
        .concat();
        assert_eq!(
            BlockHeaderConsensusParameters::try_from_bytes(&bytes).is_some(),
            bitflags
                & !(BlockHeaderConsensusParameters::SUPER_SEGMENT_ROOT_MASK
                    | BlockHeaderConsensusParameters::NEXT_SOLUTION_RANGE_MASK
                    | BlockHeaderConsensusParameters::POT_PARAMETERS_CHANGE_MASK)
                == 0,
            "Bitflags {bitflags:#010b}"
        );
    }

    let bytes = [
        fixed_parameters_bytes(1, num_shards).as_slice(),
        &[BlockHeaderConsensusParameters::NEXT_SOLUTION_RANGE_MASK],
        &[0; SolutionRange::SIZE],
    ]
    .concat();
    assert!(
        BlockHeaderConsensusParameters::try_from_bytes(&bytes).is_none(),
        "Zero next solution range"
    );
}

/// `to_owned()` of a parsed header copies the bytes it was parsed from, which are the bytes
/// written from its parts
fn check_to_owned_returns_the_same_bytes<Header>(header: &Header)
where
    Header: GenericOwnedBlockHeader,
{
    let bytes = header.buffer().as_slice();
    assert!(
        GenericBlockHeader::to_owned(header.header().clone())
            .buffer()
            .as_slice()
            == bytes,
        "Header in an owned buffer"
    );

    // The shard kind of a header of any kind is that of its shard index
    assert_eq!(
        BlockHeader::shard_kind_from_bytes(bytes),
        Some(Header::SHARD_KIND)
    );
    let owned_header = OwnedBlockHeader::from_buffer(header.buffer().clone()).unwrap();
    assert!(
        owned_header.buffer().as_slice() == bytes,
        "Header of any kind in an owned buffer"
    );

    // The parser only requires 8-byte alignment, and bytes after the header don't belong to it
    let extra_bytes = [1; 16];
    let bytes_with_extra_bytes =
        OwnedAlignedBuffer::<Align16>::from_bytes(&[&[0; 8], bytes, &extra_bytes].concat());
    let (parsed_header, remainder) =
        BlockHeader::try_from_bytes(&bytes_with_extra_bytes.as_slice()[8..]).unwrap();
    assert_eq!(remainder, extra_bytes);
    assert!(
        parsed_header.to_owned().buffer().as_slice() == bytes,
        "Header at an address that is not 16-byte aligned, followed by other bytes"
    );

    // But it doesn't accept headers at addresses that are not 8-byte aligned
    let misaligned_bytes = OwnedAlignedBuffer::<Align16>::from_bytes(&[&[0; 4], bytes].concat());
    assert!(BlockHeader::try_from_bytes(&misaligned_bytes.as_slice()[4..]).is_none());
}

#[test]
fn to_owned_of_headers_returns_the_bytes_written_from_parts() {
    let child_shard_blocks_root = Blake3Hash::new([1; _]);
    let super_segment_root = SuperSegmentRoot::from([2; _]);
    let pot_parameters_change = BlockHeaderPotParametersChange::from(PotParametersChange {
        slot: SlotNumber::from(3),
        slot_iterations: NonZeroU32::new(4).unwrap(),
        entropy: Blake3Hash::new([5; _]),
    });
    // WOTS+C is the only seal type
    let seal = seal();
    let seal = BlockHeaderSeal::WotsPlusC(&seal);

    // Beacon chain headers with and without each optional consensus parameter
    for super_segment_root in [None, Some(super_segment_root)] {
        for next_solution_range in [None, Some(SolutionRange::new(6).unwrap())] {
            for pot_parameters_change in [None, Some(pot_parameters_change)] {
                let consensus_parameters = OwnedBlockHeaderConsensusParameters {
                    super_segment_root,
                    next_solution_range,
                    pot_parameters_change,
                    ..consensus_parameters()
                };
                let header = OwnedBeaconChainHeader::from_parts(
                    &prefix(0),
                    &result(),
                    &consensus_info(),
                    &child_shard_blocks_root,
                    &consensus_parameters,
                )
                .unwrap()
                .with_seal(seal);
                check_to_owned_returns_the_same_bytes(&header);
                assert_eq!(
                    OwnedBlockHeaderConsensusParameters::from(
                        header.header().consensus_parameters()
                    ),
                    consensus_parameters
                );
            }
        }
    }

    let header = OwnedIntermediateShardHeader::from_parts(
        &prefix(1),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
        &child_shard_blocks_root,
    )
    .unwrap()
    .with_seal(seal);
    check_to_owned_returns_the_same_bytes(&header);

    let header = OwnedLeafShardHeader::from_parts(
        &prefix(1 | (1 << 10)),
        &result(),
        &consensus_info(),
        &beacon_chain_reference(),
    )
    .unwrap()
    .with_seal(seal);
    check_to_owned_returns_the_same_bytes(&header);
}
