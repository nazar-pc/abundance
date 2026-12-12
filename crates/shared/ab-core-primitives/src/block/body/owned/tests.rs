use crate::address::Address;
use crate::block::body::owned::{
    GenericOwnedBlockBody, OwnedBeaconChainBody, OwnedBeaconChainBodyError, OwnedBlockBody,
    OwnedIntermediateShardBlockInfo, OwnedIntermediateShardBody, OwnedIntermediateShardBodyError,
    OwnedLeafShardBlockBodyBuilder, OwnedLeafShardBlockInfo, OwnedLeafShardBody,
    OwnedLeafShardBodyError,
};
use crate::block::body::{
    BeaconChainBody, BlockBody, GenericBlockBody, IntermediateShardBlockInfo,
    IntermediateShardBlocksInfo, IntermediateShardBody, LeafShardBlockInfo, LeafShardBlocksInfo,
    LeafShardBody, MAX_LEAF_SHARD_BLOCK_RECORD_SIZE, OwnSegments, fits_into_max_size,
};
use crate::block::header::owned::{
    OwnedBeaconChainHeader, OwnedIntermediateShardHeader, OwnedLeafShardHeader,
};
use crate::block::header::{
    BlockHeaderBeaconChainInfo, BlockHeaderConsensusInfo, BlockHeaderEd25519Seal,
    BlockHeaderFixedConsensusParameters, BlockHeaderPrefix, BlockHeaderResult, BlockHeaderSeal,
    GenericBlockHeader, LeafShardHeader, OwnedBlockHeaderConsensusParameters,
};
use crate::block::owned::{
    OwnedBeaconChainBlock, OwnedIntermediateShardBlock, OwnedLeafShardBlock,
};
use crate::block::{BeaconChainBlock, BlockNumber, BlockRoot, BlockTimestamp};
use crate::ed25519::{Ed25519PublicKey, Ed25519Signature};
use crate::hashes::Blake3Hash;
use crate::pot::{PotCheckpoints, PotOutput, SlotNumber};
use crate::segments::{LocalSegmentIndex, SegmentRoot};
use crate::shard::{NumShards, RealShardKind, ShardIndex};
use crate::solutions::{Solution, SolutionRange};
use crate::transaction::owned::OwnedTransaction;
use crate::transaction::{Gas, TransactionHeader, TransactionSlot};
use crate::trees::{
    ChildIntermediateShardBlocksMerkleTree, IntermediateShardBodyMerkleTree,
    IntermediateShardsSegmentsMerkleTree, LeafShardBodyMerkleTree, LeafShardsSegmentsMerkleTree,
};
use ab_aligned_buffer::alignment::Align16;
use ab_aligned_buffer::{OwnedAlignedBuffer, SharedAlignedBuffer};
use array_reshape::UnflattenEach;
use core::num::{NonZeroU16, NonZeroU32};
use core::{assert_matches, iter, ptr, slice};
use transparent_wrapper::TransparentWrapper;

fn transaction_header() -> TransactionHeader {
    TransactionHeader {
        version: TransactionHeader::TRANSACTION_VERSION,
        block_root: BlockRoot::default(),
        gas_limit: Gas::default(),
        contract: Address::SYSTEM_CODE,
    }
}

/// A transaction that ends 3 bytes after a 16-byte boundary, so padding follows it
fn transaction() -> OwnedTransaction {
    OwnedTransaction::from_parts(&transaction_header(), &[], &[], &[1], &[2, 3, 4]).unwrap()
}

/// Segments that start at `first_local_segment_index`, each with a different root
fn segments(
    first_local_segment_index: u64,
    num_segments: u8,
) -> (LocalSegmentIndex, Vec<SegmentRoot>) {
    (
        LocalSegmentIndex::from(first_local_segment_index),
        (0..num_segments)
            .map(|index| SegmentRoot::from([index.wrapping_add(10); _]))
            .collect(),
    )
}

fn header_prefix(shard_index: u32, number: u64) -> BlockHeaderPrefix {
    BlockHeaderPrefix {
        number: BlockNumber::from(number),
        shard_index: ShardIndex::new(shard_index).unwrap(),
        padding_0: [0; _],
        timestamp: BlockTimestamp::default(),
        parent_root: BlockRoot::default(),
        mmr_root: Blake3Hash::default(),
    }
}

fn header_result(body_root: Blake3Hash) -> BlockHeaderResult {
    BlockHeaderResult {
        body_root,
        state_root: Blake3Hash::default(),
    }
}

fn consensus_info() -> BlockHeaderConsensusInfo {
    BlockHeaderConsensusInfo {
        slot: SlotNumber::ZERO,
        proof_of_time: PotOutput::default(),
        future_proof_of_time: PotOutput::default(),
        // Its public key hash is that of the seal below
        solution: Solution::genesis_solution(),
    }
}

fn beacon_chain_info() -> BlockHeaderBeaconChainInfo {
    BlockHeaderBeaconChainInfo {
        number: BlockNumber::ZERO,
        root: BlockRoot::default(),
    }
}

fn seal() -> BlockHeaderEd25519Seal {
    BlockHeaderEd25519Seal {
        public_key: Ed25519PublicKey::default(),
        signature: Ed25519Signature::default(),
    }
}

fn leaf_shard_header(shard_index: u32, number: u64, body_root: Blake3Hash) -> OwnedLeafShardHeader {
    OwnedLeafShardHeader::from_parts(
        &header_prefix(shard_index, number),
        &header_result(body_root),
        &consensus_info(),
        &beacon_chain_info(),
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::Ed25519(&seal()))
    .unwrap()
}

fn intermediate_shard_header(
    shard_index: u32,
    number: u64,
    body_root: Blake3Hash,
    leaf_shard_blocks_root: &Blake3Hash,
) -> OwnedIntermediateShardHeader {
    OwnedIntermediateShardHeader::from_parts(
        &header_prefix(shard_index, number),
        &header_result(body_root),
        &consensus_info(),
        &beacon_chain_info(),
        leaf_shard_blocks_root,
    )
    .unwrap()
    .with_seal(BlockHeaderSeal::Ed25519(&seal()))
    .unwrap()
}

fn pad_to(bytes: &mut Vec<u8>, alignment: usize) {
    bytes.resize(bytes.len().next_multiple_of(alignment), 0);
}

fn append_segments(
    bytes: &mut Vec<u8>,
    (first_local_segment_index, segment_roots): &(LocalSegmentIndex, Vec<SegmentRoot>),
) {
    bytes.extend_from_slice(&u64::from(*first_local_segment_index).to_le_bytes());
    for segment_root in segment_roots {
        bytes.extend_from_slice(segment_root.as_ref());
    }
}

fn assert_segments_eq(
    actual: &OwnSegments<'_>,
    (first_local_segment_index, segment_roots): &(LocalSegmentIndex, Vec<SegmentRoot>),
) {
    assert_eq!(actual.first_local_segment_index, *first_local_segment_index);
    assert_eq!(actual.segment_roots, segment_roots.as_slice());
}

/// A copy of `bytes` that starts `offset` bytes after a 16-byte boundary
fn bytes_at(bytes: &[u8], offset: usize) -> SharedAlignedBuffer {
    let mut buffer = vec![0; offset];
    buffer.extend_from_slice(bytes);
    SharedAlignedBuffer::from_bytes(&buffer)
}

#[test]
fn owned_leaf_shard_body_multiple_transactions() {
    let header = transaction_header();
    let slot = TransactionSlot {
        owner: Address::from(100),
        contract: Address::SYSTEM_CODE,
    };
    // Different sizes and contents, with seals that require padding after them
    let transactions = [
        OwnedTransaction::from_parts(&header, &[slot], &[], &[1], &[2, 3, 4]).unwrap(),
        OwnedTransaction::from_parts(&header, &[], &[slot, slot], &[5, 6], &[7]).unwrap(),
        OwnedTransaction::from_parts(&header, &[], &[], &[], &[8, 9]).unwrap(),
    ];

    let mut builder = OwnedLeafShardBody::init(iter::empty()).unwrap();
    for transaction in &transactions {
        builder.add_transaction(transaction).unwrap();
    }
    let body = builder.finish();

    let body_transactions = body.body().transactions();
    assert_eq!(body_transactions.len(), transactions.len());
    for (body_transaction, transaction) in body_transactions.iter().zip(&transactions) {
        assert_eq!(
            body_transaction.encoded_size(),
            usize::try_from(transaction.buffer().len()).unwrap()
        );
        assert_eq!(
            body_transaction.write_slots,
            transaction.transaction().write_slots
        );
        assert_eq!(body_transaction.payload, transaction.transaction().payload);
        assert_eq!(body_transaction.seal, transaction.transaction().seal);
        assert_eq!(*body_transaction.hash(), *transaction.transaction().hash());
    }
}

#[test]
fn owned_leaf_shard_body_aligns_transactions_to_max_alignment() {
    // The fields before the first transaction take 5 bytes, so both transactions need padding
    // before them
    let transaction = transaction();
    let mut builder = OwnedLeafShardBody::init(iter::empty()).unwrap();
    builder.add_transaction(&transaction).unwrap();
    builder.add_transaction(&transaction).unwrap();
    let body = builder.finish();

    let buffer_start = body.buffer().as_ptr().addr();
    let body_transactions = body.body().transactions();
    assert_eq!(body_transactions.len(), 2);
    for body_transaction in body_transactions.iter() {
        let offset = ptr::from_ref(body_transaction.header).addr() - buffer_start;
        assert!(offset.is_multiple_of(16), "Offset {offset}");
        assert_eq!(body_transaction.payload, [1]);
        assert_eq!(body_transaction.seal, [2, 3, 4]);
    }
}

#[test]
fn leaf_shard_body_root_commits_to_transaction_field_boundaries() {
    let header = transaction_header();
    let slot = TransactionSlot {
        owner: Address::from(100),
        contract: Address::SYSTEM_CODE,
    };
    let [root_read, root_write] = [
        OwnedTransaction::from_parts(&header, &[slot], &[], &[], &[]).unwrap(),
        OwnedTransaction::from_parts(&header, &[], &[slot], &[], &[]).unwrap(),
    ]
    .map(|transaction| {
        let mut builder = OwnedLeafShardBody::init(iter::empty()).unwrap();
        builder.add_transaction(&transaction).unwrap();
        builder.finish().root()
    });

    assert_ne!(root_read, root_write);
}

/// The parser expects padding after the number of transactions also when there are none
#[test]
fn owned_leaf_shard_body_without_transactions_is_padded_after_their_number() {
    let own_segment = (LocalSegmentIndex::from(3), SegmentRoot::from([10; _]));
    for own_segment in [None, Some(own_segment)] {
        let mut expected = Vec::new();
        if let Some((first_local_segment_index, segment_root)) = own_segment {
            expected.push(1);
            append_segments(
                &mut expected,
                &(first_local_segment_index, vec![segment_root]),
            );
        } else {
            expected.push(0);
        }
        // Zero transactions
        expected.extend_from_slice(&0u32.to_le_bytes());
        pad_to(&mut expected, 16);

        let body = OwnedLeafShardBody::init(own_segment.into_iter())
            .unwrap()
            .finish();
        assert_eq!(body.buffer().as_slice(), expected.as_slice());
        assert!(body.body().transactions().is_empty());
    }
}

/// Padding in layouts depends on the address, so a body is only accepted at a 16-byte aligned
/// address, like in owned bodies, rather than with different padding at different addresses
#[test]
fn body_bytes_must_be_16_bytes_aligned() {
    for offset in 0..16_usize {
        // Empty bodies at `offset`, with zero padding up to the next boundary in memory after the
        // numbers of PoT checkpoints, own segment roots and child shard blocks or transactions
        for (shard_kind, unpadded_len, alignment) in [
            (RealShardKind::BeaconChain, 7, 8),
            (RealShardKind::IntermediateShard, 3, 8),
            (RealShardKind::LeafShard, 5, 16),
        ] {
            let len = (offset + unpadded_len).next_multiple_of(alignment) - offset;
            let bytes = bytes_at(&vec![0; len], offset);
            let bytes = &bytes.as_slice()[offset..];

            let expected = (offset == 0).then_some(0);
            assert_eq!(
                BlockBody::try_from_bytes(bytes, shard_kind)
                    .map(|(_body, remainder)| remainder.len()),
                expected,
                "{shard_kind:?} at offset {offset}"
            );
        }
    }
}

/// A transaction of a size that is 1 more than a multiple of 16 bytes, so 15 bytes of padding
/// follow it in a body
fn transaction_with_15_bytes_of_padding() -> OwnedTransaction {
    let header = transaction_header();
    let unsealed_len = OwnedTransaction::from_parts(&header, &[], &[], &[], &[])
        .unwrap()
        .buffer()
        .len();
    let seal_len = (17 - unsealed_len % 16) % 16;
    let transaction = OwnedTransaction::from_parts(
        &header,
        &[],
        &[],
        &[],
        &vec![1; usize::try_from(seal_len).unwrap()],
    )
    .unwrap();
    assert_eq!(transaction.buffer().len() % 16, 1);
    transaction
}

/// Padding at the end of bodies was accepted when cut off, which gave the same bodies several
/// encodings
#[test]
fn bodies_with_cut_off_padding_at_the_end_are_rejected() {
    let mut builder = OwnedLeafShardBody::init(iter::empty()).unwrap();
    builder
        .add_transaction(&transaction_with_15_bytes_of_padding())
        .unwrap();
    let leaf_shard_body_with_transaction = builder.finish();
    // Segments of 8 leaf shards, each of them takes 7 bytes more than a multiple of 8 bytes
    let leaf_shards_segments = (0..8)
        .map(|position| (position, 1 | ((u32::from(position) + 1) << 10), 1))
        .collect::<Vec<_>>();
    let beacon_chain_body_with_intermediate_shard_block = beacon_chain_body_bytes(
        &[TestIntermediateShardBlock::new(
            1,
            0,
            0,
            8,
            &leaf_shards_segments,
        )],
        &[],
    );
    // A segment root of a leaf shard is the last data and isn't zero, so zeroes after it are
    // padding
    let padding_after_intermediate_shard_block = beacon_chain_body_with_intermediate_shard_block
        .as_slice()
        .iter()
        .rev()
        .take_while(|&&byte| byte == 0)
        .count();
    assert_ne!(padding_after_intermediate_shard_block, 0);

    for (shard_kind, bytes, padding_len) in [
        // Without PoT checkpoints, padded after the number of intermediate shard blocks
        (
            RealShardKind::BeaconChain,
            beacon_chain_body_bytes(&[], &[]),
            1,
        ),
        // Without PoT checkpoints, padded after the only intermediate shard block
        (
            RealShardKind::BeaconChain,
            beacon_chain_body_with_intermediate_shard_block,
            padding_after_intermediate_shard_block,
        ),
        // Padded after the number of leaf shard blocks
        (
            RealShardKind::IntermediateShard,
            intermediate_shard_body_bytes(None, &[]),
            5,
        ),
        // Padded after the number of transactions, cutting all of it gives the encoding the
        // builder used to write for bodies without transactions
        (
            RealShardKind::LeafShard,
            OwnedLeafShardBody::init(iter::empty())
                .unwrap()
                .finish()
                .buffer()
                .clone(),
            11,
        ),
        // Padded after the only transaction
        (
            RealShardKind::LeafShard,
            leaf_shard_body_with_transaction.buffer().clone(),
            15,
        ),
    ] {
        OwnedBlockBody::from_buffer(bytes.clone(), shard_kind).unwrap();
        let bytes = bytes.as_slice();
        assert!(bytes.ends_with(&vec![0; padding_len]));

        for cut_len in 1..=padding_len {
            let cut_bytes = SharedAlignedBuffer::from_bytes(&bytes[..bytes.len() - cut_len]);
            assert!(
                BlockBody::try_from_bytes(cut_bytes.as_slice(), shard_kind).is_none(),
                "{shard_kind:?} with {cut_len} of {padding_len} bytes of padding cut off"
            );
            OwnedBlockBody::from_buffer(cut_bytes, shard_kind).unwrap_err();
        }
    }
}

/// The buffer of an owned body, which keeps the capacity it was allocated with unless it had to
/// grow
fn into_buffer<Body>(body: Body) -> OwnedAlignedBuffer
where
    Body: GenericOwnedBlockBody,
{
    let buffer = body.buffer().clone();
    // The buffer is not shared anymore after this, so it is reused rather than copied
    drop(body);
    buffer.into_owned()
}

#[test]
fn owned_bodies_without_child_shard_blocks_fit_into_their_capacity() {
    // As many own segment roots as bodies can have, and none
    for num_own_segment_roots in [u8::MAX, 0] {
        let own_segments = || {
            (0..num_own_segment_roots).map(|index| {
                (
                    LocalSegmentIndex::from(u64::from(index)),
                    SegmentRoot::default(),
                )
            })
        };

        let body = OwnedBeaconChainBody::new(
            own_segments(),
            iter::empty::<IntermediateShardBlockInfo<'_>>(),
            &[PotCheckpoints::default(); 3],
        )
        .unwrap();
        let buffer = into_buffer(body);
        assert_eq!(buffer.len(), buffer.capacity());

        let body = OwnedIntermediateShardBody::new(
            own_segments(),
            iter::empty::<LeafShardBlockInfo<'_>>(),
        )
        .unwrap();
        let buffer = into_buffer(body);
        assert_eq!(buffer.len(), buffer.capacity());

        // Transactions are added after the buffer is allocated, so there are none here
        let body = OwnedLeafShardBody::init(own_segments()).unwrap().finish();
        let buffer = into_buffer(body);
        assert_eq!(buffer.len(), buffer.capacity());
    }
}

/// A beacon chain block is only consistent when the root of intermediate shard block roots in its
/// header matches intermediate shard blocks in its body
#[test]
fn beacon_chain_blocks_with_inconsistent_intermediate_shard_blocks_root_are_rejected() {
    fn intermediate_shard_blocks_root(
        intermediate_shard_blocks: &[TestIntermediateShardBlock],
    ) -> Blake3Hash {
        let bytes = beacon_chain_body_bytes(intermediate_shard_blocks, &[]);
        let (body, _remainder) = BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();
        body.intermediate_shard_blocks().headers_root()
    }

    /// `body_root` is the root of `body`, which is the same for all headers it is checked with
    fn is_consistent(
        body: &SharedAlignedBuffer,
        body_root: Blake3Hash,
        intermediate_shard_blocks_root: &Blake3Hash,
    ) -> bool {
        let header = OwnedBeaconChainHeader::from_parts(
            &header_prefix(u32::from(ShardIndex::BEACON_CHAIN), 0),
            &header_result(body_root),
            &consensus_info(),
            intermediate_shard_blocks_root,
            &OwnedBlockHeaderConsensusParameters {
                fixed_parameters: BlockHeaderFixedConsensusParameters {
                    solution_range: SolutionRange::MAX,
                    slot_iterations: NonZeroU32::MIN,
                    num_shards: NumShards::new(NonZeroU16::MIN, NonZeroU16::MIN).unwrap(),
                },
                super_segment_root: None,
                next_solution_range: None,
                pot_parameters_change: None,
            },
        )
        .unwrap()
        .with_seal(BlockHeaderSeal::Ed25519(&seal()))
        .unwrap();
        let mut bytes = header.buffer().as_slice().to_vec();
        // The body starts at a 16-byte boundary
        pad_to(&mut bytes, 16);
        bytes.extend_from_slice(body.as_slice());
        let bytes = SharedAlignedBuffer::<Align16>::from_bytes(&bytes);

        let consistent = BeaconChainBlock::try_from_bytes(bytes.as_slice()).is_some();
        assert_eq!(
            OwnedBeaconChainBlock::from_buffers(header.buffer().clone(), body.clone()).is_ok(),
            consistent
        );
        consistent
    }

    // Header roots of intermediate shard blocks are expensive to compute under Miri, so there are
    // only two of them
    let intermediate_shard_blocks = (0..2)
        .map(|number| TestIntermediateShardBlock::new(1, number, 0, 0, &[]))
        .collect::<Vec<_>>();
    let other_root = intermediate_shard_blocks_root(&intermediate_shard_blocks[1..]);

    for num_blocks in [1, 2] {
        let intermediate_shard_blocks = &intermediate_shard_blocks[..num_blocks];
        let body = beacon_chain_body_bytes(intermediate_shard_blocks, &[]);
        // Header roots of intermediate shard blocks are expensive to compute under Miri, so the
        // body root is computed once rather than for every header
        let body_root = BeaconChainBody::try_from_bytes(body.as_slice())
            .unwrap()
            .0
            .root();
        assert!(is_consistent(
            &body,
            body_root,
            &intermediate_shard_blocks_root(intermediate_shard_blocks)
        ));

        for wrong_root in [
            Blake3Hash::new([1; _]),
            // The root without intermediate shard blocks
            Blake3Hash::default(),
            other_root,
            // The root of the first intermediate shard block
            **intermediate_shard_blocks[0].header.root(),
        ] {
            assert!(!is_consistent(&body, body_root, &wrong_root));
        }
    }
}

#[test]
fn beacon_chain_body_with_too_many_pot_checkpoints() {
    // Their size is 4 GiB, which doesn't fit into `usize` on 32-bit hosts
    let num_pot_checkpoints =
        u32::try_from((1u64 << u32::BITS) / u64::try_from(PotCheckpoints::SIZE).unwrap()).unwrap();
    let mut bytes = num_pot_checkpoints.to_le_bytes().to_vec();
    // No own segments and no intermediate shard blocks, followed by padding
    bytes.extend_from_slice(&[0; 4]);
    let bytes = SharedAlignedBuffer::<Align16>::from_bytes(&bytes);

    assert!(BeaconChainBody::try_from_bytes(bytes.as_slice()).is_none());
}

// Where `usize` is 32-bit, slices can't be longer than `u32::MAX` bytes, and the largest buffer is
// a multiple of 16 bytes, so a transaction that fits into it also leaves room for padding after it
#[test]
#[cfg(all(not(miri), target_pointer_width = "64"))]
#[ignore = "Allocates more than 4 GiB of memory"]
fn bodies_longer_than_u32_max_bytes_are_rejected() {
    use crate::transaction::{SerializedTransactionLengths, Transaction};
    use ab_io_type::trivial_type::TrivialType;

    // Intermediate shard bodies are not here: with at most `u16::MAX` leaf shard blocks with at
    // most `u8::MAX` segment roots each, they are far smaller than `u32::MAX` bytes, so there is
    // no body to reject
    let max_body_len = u64::from(u32::MAX);
    let to_usize = |len: u64| usize::try_from(len).unwrap();

    // Beacon chain body without own segments and intermediate shard blocks, so its length only
    // grows with PoT checkpoints after 8 bytes of numbers and padding
    let beacon_chain_body_len = |num_pot_checkpoints: u64| {
        8 + num_pot_checkpoints * u64::try_from(PotCheckpoints::SIZE).unwrap()
    };
    let max_num_pot_checkpoints =
        (max_body_len - beacon_chain_body_len(0)) / u64::try_from(PotCheckpoints::SIZE).unwrap();

    // Leaf shard body without own segments and with one transaction after 16 bytes of numbers
    // and padding
    let leaf_shard_len_without_transaction = 16;
    let transaction_header_size =
        size_of::<TransactionHeader>() + size_of::<SerializedTransactionLengths>();
    // The longest body that fits ends 16 bytes before `u32::MAX + 1` bytes, since its length is a
    // multiple of 16 bytes, and a seal of one byte makes it 16 bytes longer with padding
    let leaf_shard_body_len = |seal_len: u32| max_body_len + 1 - 16 + u64::from(seal_len) * 16;
    let payload_len = u32::try_from(
        leaf_shard_body_len(0)
            - u64::try_from(leaf_shard_len_without_transaction + transaction_header_size).unwrap(),
    )
    .unwrap();

    // One allocation of mostly untouched bytes for all cases, so that together they never take more
    // memory than one of them. Only the last case writes a buffer of the largest capacity on top.
    let len = beacon_chain_body_len(max_num_pot_checkpoints + 1).max(leaf_shard_body_len(1));
    let mut buffer = vec![0u8; to_usize(len) + 15];
    let offset = buffer.as_ptr().align_offset(16);
    let bytes = &mut buffer[offset..][..to_usize(len)];

    // The accepted body is within one encoding step of the bound and the rejected one is one step
    // longer, so the only difference between them is crossing the bound
    let check_lens = |accepted_len: u64, rejected_len: u64, step: u64| {
        assert!(accepted_len <= max_body_len);
        assert!(accepted_len + step > max_body_len);
        assert_eq!(rejected_len, accepted_len + step);
        assert!(rejected_len > max_body_len);
        // All bytes of the rejected body are present
        assert!(len >= rejected_len);
    };

    {
        let accepted_len = beacon_chain_body_len(max_num_pot_checkpoints);
        let rejected_len = beacon_chain_body_len(max_num_pot_checkpoints + 1);
        check_lens(
            accepted_len,
            rejected_len,
            u64::try_from(PotCheckpoints::SIZE).unwrap(),
        );

        for (num_pot_checkpoints, expected_len) in [
            (max_num_pot_checkpoints, Some(accepted_len)),
            (max_num_pot_checkpoints + 1, None),
        ] {
            bytes[..size_of::<u32>()]
                .copy_from_slice(&u32::try_from(num_pot_checkpoints).unwrap().to_le_bytes());
            let input = &*bytes;
            assert!(input.len() > to_usize(max_body_len));

            assert_eq!(
                BeaconChainBody::try_from_bytes(input)
                    .map(|(_body, remainder)| input.len() - remainder.len()),
                expected_len.map(to_usize),
                "Beacon chain body with {num_pot_checkpoints} PoT checkpoints"
            );
        }

        // The next case expects zero bytes, and only the number of PoT checkpoints was written
        bytes[..size_of::<u32>()].fill(0);
    }

    {
        let accepted_len = leaf_shard_body_len(0);
        let rejected_len = leaf_shard_body_len(1);
        check_lens(accepted_len, rejected_len, 16);

        bytes[1..][..size_of::<u32>()].copy_from_slice(&1u32.to_le_bytes());
        for (seal_len, expected_len) in [(0, Some(accepted_len)), (1, None)] {
            let lengths = SerializedTransactionLengths {
                read_slots: 0,
                write_slots: 0,
                payload: payload_len,
                seal: seal_len,
                padding: [0; _],
            };
            bytes[leaf_shard_len_without_transaction + size_of::<TransactionHeader>()..]
                [..size_of::<SerializedTransactionLengths>()]
                .copy_from_slice(lengths.as_bytes());
            let input = &*bytes;
            assert!(input.len() > to_usize(max_body_len));

            assert_eq!(
                LeafShardBody::try_from_bytes(input)
                    .map(|(_body, remainder)| input.len() - remainder.len()),
                expected_len.map(to_usize),
                "Leaf shard body with seal length {seal_len}"
            );
        }
    }

    // A transaction that ends where the largest buffer ends is appended to a leaf shard body, but
    // padding after it doesn't fit, so the body is left unchanged and can be used further
    {
        let max_capacity = usize::try_from(OwnedAlignedBuffer::<Align16>::MAX_CAPACITY).unwrap();
        assert_ne!(max_capacity % 16, 0, "Padding would fit");
        // The number of transactions and padding take 16 bytes before the first transaction
        let transaction_len = max_capacity - 16;
        assert!(len >= u64::try_from(transaction_len).unwrap());
        let lengths = SerializedTransactionLengths {
            read_slots: 0,
            write_slots: 0,
            payload: 0,
            seal: u32::try_from(transaction_len - transaction_header_size).unwrap(),
            padding: [0; _],
        };
        bytes[..size_of::<TransactionHeader>()].copy_from_slice(transaction_header().as_bytes());
        bytes[size_of::<TransactionHeader>()..][..size_of::<SerializedTransactionLengths>()]
            .copy_from_slice(lengths.as_bytes());
        let (large_transaction, remainder) =
            Transaction::try_from_bytes(&bytes[..transaction_len]).unwrap();
        assert!(remainder.is_empty());

        let mut builder = OwnedLeafShardBody::init(iter::empty()).unwrap();
        assert_matches!(
            builder.add_transaction(large_transaction),
            Err(OwnedLeafShardBodyError::BlockBodyIsTooLarge)
        );
        builder.add_transaction(&transaction()).unwrap();
        let mut expected = OwnedLeafShardBody::init(iter::empty()).unwrap();
        expected.add_transaction(&transaction()).unwrap();
        assert!(
            builder.finish().buffer().as_slice() == expected.finish().buffer().as_slice(),
            "Body with a transaction after the one that didn't fit"
        );
    }
}

/// Bodies that would be larger than the largest buffer are rejected:
/// * a transaction that is not too large on its own, but makes a leaf shard body too large, is
///   rejected as `BlockBodyIsTooLarge` and leaves the body unchanged
/// * a beacon chain body whose own segment roots and PoT checkpoints alone don't fit into a buffer
///   is rejected before anything is allocated or copied, in particular without trying to allocate a
///   buffer larger than the largest capacity, which panics where `usize` is 32-bit
///
/// The transaction and PoT checkpoints are views of the same zeroed allocation, of which only the
/// beginning is written, so the rest of it is never backed by memory, which makes the test cheap
/// enough to run everywhere, including under Miri. The cases share one allocation instead of each
/// test making its own, which matters where allocated memory is committed upfront, like on
/// Windows, and under Miri on 32-bit targets, where separate allocations run out of addresses,
/// since Miri doesn't always reuse addresses of freed allocations.
#[test]
fn bodies_larger_than_max_capacity_are_rejected() {
    use crate::transaction::{SerializedTransactionLengths, Transaction};
    use ab_io_type::trivial_type::TrivialType;

    let max_capacity = usize::try_from(OwnedAlignedBuffer::<Align16>::MAX_CAPACITY).unwrap();
    // A leaf shard body without own segments takes 16 bytes before its first transaction, so it
    // becomes one byte longer than the largest buffer
    let transaction_len = max_capacity - 15;
    let lengths = SerializedTransactionLengths {
        read_slots: 0,
        write_slots: 0,
        payload: 0,
        seal: u32::try_from(
            transaction_len
                - size_of::<TransactionHeader>()
                - size_of::<SerializedTransactionLengths>(),
        )
        .unwrap(),
        padding: [0; _],
    };
    // Zeroed allocation is not backed by memory until written to
    let mut buffer = vec![0u8; transaction_len + 15];
    let offset = buffer.as_ptr().align_offset(16);
    let bytes = &mut buffer[offset..][..transaction_len];
    bytes[..size_of::<TransactionHeader>()].copy_from_slice(transaction_header().as_bytes());
    bytes[size_of::<TransactionHeader>()..][..size_of::<SerializedTransactionLengths>()]
        .copy_from_slice(lengths.as_bytes());
    let bytes = &*bytes;

    {
        let (large_transaction, remainder) = Transaction::try_from_bytes(bytes).unwrap();
        assert!(remainder.is_empty());

        let mut builder = OwnedLeafShardBody::init(iter::empty()).unwrap();
        assert_matches!(
            builder.add_transaction(large_transaction),
            Err(OwnedLeafShardBodyError::BlockBodyIsTooLarge)
        );

        builder.add_transaction(&transaction()).unwrap();
        let body = builder.finish();
        let mut expected = OwnedLeafShardBody::init(iter::empty()).unwrap();
        expected.add_transaction(&transaction()).unwrap();
        assert_eq!(
            body.buffer().as_slice(),
            expected.finish().buffer().as_slice()
        );
    }

    {
        let (pot_checkpoints, _remainder) = bytes.as_chunks::<{ PotCheckpoints::SIZE }>();
        let pot_checkpoints = PotCheckpoints::wrap_slice(<[PotOutput; _]>::wrap_slice(
            pot_checkpoints.unflatten_each_ref(),
        ));
        // Numbers of PoT checkpoints, own segment roots and intermediate shard blocks, local
        // segment index of the first own segment root and padding take 16 bytes
        let num_own_segment_roots = 4;
        assert!(
            16 + num_own_segment_roots * SegmentRoot::SIZE + size_of_val(pot_checkpoints)
                > max_capacity
        );

        assert_matches!(
            OwnedBeaconChainBody::new(
                (0..u64::try_from(num_own_segment_roots).unwrap())
                    .map(|index| (LocalSegmentIndex::from(index), SegmentRoot::default())),
                iter::empty::<IntermediateShardBlockInfo<'_>>(),
                pot_checkpoints,
            ),
            Err(OwnedBeaconChainBodyError::BlockBodyIsTooLarge)
        );
    }
}

/// A leaf shard block inside an intermediate shard body
struct TestLeafShardBlock {
    header: OwnedLeafShardHeader,
    transactions_root: Blake3Hash,
    segments: Option<(LocalSegmentIndex, Vec<SegmentRoot>)>,
}

impl TestLeafShardBlock {
    fn new(shard_index: u32, number: u64, num_segments: u8) -> Self {
        let segments = (num_segments > 0).then(|| segments(number, num_segments));

        Self::with_segments(shard_index, number, segments)
    }

    fn with_segments(
        shard_index: u32,
        number: u64,
        segments: Option<(LocalSegmentIndex, Vec<SegmentRoot>)>,
    ) -> Self {
        let transactions_root = Blake3Hash::new([u8::try_from(number).unwrap(); _]);
        // Without checks, so that tests can compute roots of segments that parsers must reject
        let own_segments_root = segments.as_ref().map_or_else(
            Blake3Hash::default,
            |(first_local_segment_index, segment_roots)| {
                OwnSegments::new_unchecked(*first_local_segment_index, segment_roots).root()
            },
        );
        let body_root = Blake3Hash::new(LeafShardBodyMerkleTree::compute_root_only(
            (),
            &[*own_segments_root, *transactions_root],
        ));

        Self {
            header: leaf_shard_header(shard_index, number, body_root),
            transactions_root,
            segments,
        }
    }
}

/// Bytes of the record of a leaf shard block inside an intermediate shard body, which starts at an
/// 8-bytes boundary
fn leaf_shard_block_record_bytes(block: &TestLeafShardBlock) -> Vec<u8> {
    let mut bytes = block.header.buffer().as_slice().to_vec();
    pad_to(&mut bytes, 8);
    bytes.extend_from_slice(block.transactions_root.as_ref());
    if let Some(segments) = &block.segments {
        append_segments(&mut bytes, segments);
    }
    bytes
}

/// Bytes of a leaf shard block info, following the layout described in
/// `LeafShardBlockInfo::try_from_standalone_bytes()`
fn leaf_shard_block_info_bytes(block: &TestLeafShardBlock) -> SharedAlignedBuffer {
    let mut bytes = vec![
        block
            .segments
            .as_ref()
            .map_or(0, |(_first_local_segment_index, segment_roots)| {
                u8::try_from(segment_roots.len()).unwrap()
            }),
    ];
    pad_to(&mut bytes, 8);
    bytes.extend_from_slice(&leaf_shard_block_record_bytes(block));

    SharedAlignedBuffer::from_bytes(&bytes)
}

/// Bytes of an intermediate shard body with leaf shard blocks, following the layout described in
/// `LeafShardBlocksInfo::try_from_bytes()`
fn intermediate_shard_body_bytes(
    own_segments: Option<&(LocalSegmentIndex, Vec<SegmentRoot>)>,
    leaf_shard_blocks: &[TestLeafShardBlock],
) -> SharedAlignedBuffer {
    let mut bytes = Vec::new();
    if let Some(own_segments) = own_segments {
        let (_first_local_segment_index, own_segment_roots) = own_segments;
        bytes.push(u8::try_from(own_segment_roots.len()).unwrap());
        append_segments(&mut bytes, own_segments);
    } else {
        bytes.push(0);
    }

    bytes.extend_from_slice(
        &u16::try_from(leaf_shard_blocks.len())
            .unwrap()
            .to_le_bytes(),
    );
    for block in leaf_shard_blocks {
        bytes.push(block.segments.as_ref().map_or(
            0,
            |(_first_local_segment_index, segment_roots)| {
                u8::try_from(segment_roots.len()).unwrap()
            },
        ));
    }
    pad_to(&mut bytes, 8);
    for block in leaf_shard_blocks {
        bytes.extend_from_slice(&leaf_shard_block_record_bytes(block));
    }

    SharedAlignedBuffer::from_bytes(&bytes)
}

/// Check that a parsed `info` has the same contents as `block`
fn assert_leaf_shard_block_info_eq(info: &LeafShardBlockInfo<'_>, block: &TestLeafShardBlock) {
    // Header roots are too expensive to compute under Miri, so headers are compared by their bytes
    assert_eq!(info.header.bytes(), block.header.buffer().as_slice());
    assert_eq!(*info.transactions_root, block.transactions_root);
    match (&info.own_segments, &block.segments) {
        (Some(own_segments), Some(segments)) => {
            assert_segments_eq(own_segments, segments);
        }
        (None, None) => {}
        _ => panic!("Segments mismatch"),
    }
}

#[test]
fn intermediate_shard_body_with_leaf_shard_blocks() {
    let own_segments = segments(3, 1);
    // A few blocks of two leaf shards of the first intermediate shard
    let leaf_shard_blocks = [
        TestLeafShardBlock::new(1 | (1 << 10), 0, 0),
        TestLeafShardBlock::new(1 | (1 << 10), 1, 2),
        TestLeafShardBlock::new(1 | (2 << 10), 0, 1),
    ];

    // Different numbers of blocks need different padding after the numbers of segment roots
    for num_blocks in 1..=leaf_shard_blocks.len() {
        let leaf_shard_blocks = &leaf_shard_blocks[..num_blocks];
        let bytes = intermediate_shard_body_bytes(Some(&own_segments), leaf_shard_blocks);

        let (body, remainder) = IntermediateShardBody::try_from_bytes(bytes.as_slice()).unwrap();
        assert!(remainder.is_empty());
        assert_segments_eq(&body.own_segments().unwrap(), &own_segments);
        assert_eq!(body.leaf_shard_blocks().len(), num_blocks);
        for (info, block) in body.leaf_shard_blocks().iter().zip(leaf_shard_blocks) {
            assert_leaf_shard_block_info_eq(&info, block);

            // The info of the block on its own has the same contents
            let owned_info =
                OwnedLeafShardBlockInfo::from_buffer(leaf_shard_block_info_bytes(block)).unwrap();
            assert_leaf_shard_block_info_eq(owned_info.info(), block);
        }

        // The builder writes the same bytes
        assert_eq!(body.to_owned().buffer().as_slice(), bytes.as_slice());
        let owned_body = OwnedIntermediateShardBody::new(
            body.own_segments()
                .unwrap()
                .iter()
                .map(|(local_segment_index, segment_root)| (local_segment_index, *segment_root)),
            body.leaf_shard_blocks().iter(),
        )
        .unwrap();
        assert_eq!(owned_body.buffer().as_slice(), bytes.as_slice());
    }
}

#[test]
fn intermediate_shard_body_grows_by_the_largest_record_per_leaf_shard_block() {
    let own_segments = segments(0, u8::MAX);
    // The largest records, with as many own segment roots as a leaf shard block can have
    let leaf_shard_blocks = [
        TestLeafShardBlock::new(1 | (1 << 10), 0, u8::MAX),
        TestLeafShardBlock::new(1 | (2 << 10), 0, u8::MAX),
    ];
    for block in &leaf_shard_blocks {
        assert_eq!(block.header.buffer().len(), LeafShardHeader::MAX_SIZE);
    }

    let body_size = |num_blocks: usize| {
        let bytes =
            intermediate_shard_body_bytes(Some(&own_segments), &leaf_shard_blocks[..num_blocks]);
        OwnedIntermediateShardBody::from_buffer(bytes)
            .unwrap()
            .buffer()
            .len()
    };

    // The padding after the numbers of own segment roots of leaf shard blocks is the same for up to
    // two blocks, so each block adds exactly its record
    assert_eq!(
        body_size(1) - body_size(0),
        MAX_LEAF_SHARD_BLOCK_RECORD_SIZE
    );
    assert_eq!(
        body_size(2) - body_size(1),
        MAX_LEAF_SHARD_BLOCK_RECORD_SIZE
    );
}

/// Check that bodies of `Body` are accepted up to the max size and rejected above it
fn check_max_size<'a, Body>()
where
    Body: GenericBlockBody<'a>,
{
    assert!(fits_into_max_size::<Body>(Body::MAX_SIZE as usize));
    assert!(!fits_into_max_size::<Body>(Body::MAX_SIZE as usize + 1));
}

// Bodies just over the max size take about 4 GiB, so the check shared by parsers, the beacon chain
// body constructor and the leaf shard body builder is tested directly
#[test]
fn bodies_larger_than_max_size_are_rejected() {
    check_max_size::<BeaconChainBody<'_>>();
    check_max_size::<IntermediateShardBody<'_>>();
    check_max_size::<LeafShardBody<'_>>();
}

/// Segments of a leaf shard block inside a beacon chain body: the position of the block among
/// leaf shard blocks of the intermediate shard block, its shard index and segments
type TestLeafShardSegments = (u16, ShardIndex, (LocalSegmentIndex, Vec<SegmentRoot>));

/// An intermediate shard block inside a beacon chain body
struct TestIntermediateShardBlock {
    header: OwnedIntermediateShardHeader,
    own_segments: Option<(LocalSegmentIndex, Vec<SegmentRoot>)>,
    num_leaf_shard_blocks: u16,
    leaf_shards_segments: Vec<TestLeafShardSegments>,
}

impl TestIntermediateShardBlock {
    /// `leaf_shards_segments` are positions among `num_leaf_shard_blocks`, shard indices and
    /// numbers of segments of leaf shard blocks with segments
    fn new(
        shard_index: u32,
        number: u64,
        num_own_segments: u8,
        num_leaf_shard_blocks: u16,
        leaf_shards_segments: &[(u16, u32, u8)],
    ) -> Self {
        let own_segments = (num_own_segments > 0).then(|| segments(number, num_own_segments));
        let leaf_shards_segments = leaf_shards_segments
            .iter()
            .map(|&(position, leaf_shard_index, num_segments)| {
                (
                    position,
                    ShardIndex::new(leaf_shard_index).unwrap(),
                    segments(number, num_segments),
                )
            })
            .collect::<Vec<_>>();

        Self::with_segments(
            shard_index,
            number,
            own_segments,
            num_leaf_shard_blocks,
            leaf_shards_segments,
        )
    }

    fn with_segments(
        shard_index: u32,
        number: u64,
        own_segments: Option<(LocalSegmentIndex, Vec<SegmentRoot>)>,
        num_leaf_shard_blocks: u16,
        leaf_shards_segments: Vec<TestLeafShardSegments>,
    ) -> Self {
        let leaf_shard_blocks_root = Blake3Hash::new([u8::try_from(number).unwrap(); _]);
        // Without checks, so that tests can compute roots of segments that parsers must reject
        let own_segments_root = own_segments.as_ref().map_or_else(
            Blake3Hash::default,
            |(first_local_segment_index, segment_roots)| {
                OwnSegments::new_unchecked(*first_local_segment_index, segment_roots).root()
            },
        );
        // A zero leaf for each leaf shard block without segments, computed with the dense tree
        let mut leaf_shards_leaves = vec![[0; _]; usize::from(num_leaf_shard_blocks)];
        for (position, leaf_shard_index, (first_local_segment_index, segment_roots)) in
            &leaf_shards_segments
        {
            leaf_shards_leaves[usize::from(*position)] =
                *OwnSegments::new_unchecked(*first_local_segment_index, segment_roots)
                    .root_with_shard_index(*leaf_shard_index);
        }
        let leaf_shards_root = LeafShardsSegmentsMerkleTree::compute_root_only::<
            { u64::from(u16::MAX) },
            _,
            _,
        >((), leaf_shards_leaves.iter().copied())
        .unwrap_or_default();
        let body_root = Blake3Hash::new(IntermediateShardBodyMerkleTree::compute_root_only_array(
            (),
            &[
                *own_segments_root,
                leaf_shards_root,
                *leaf_shard_blocks_root,
            ],
        ));

        Self {
            header: intermediate_shard_header(
                shard_index,
                number,
                body_root,
                &leaf_shard_blocks_root,
            ),
            own_segments,
            num_leaf_shard_blocks,
            leaf_shards_segments,
        }
    }

    /// An intermediate shard block with `body`, with entries derived from it the way a producer
    /// derives them
    fn from_body(shard_index: u32, number: u64, body: &IntermediateShardBody<'_>) -> Self {
        let leaf_shards_segments = body
            .leaf_shard_blocks()
            .iter()
            .zip(0..)
            .filter_map(|(leaf_shard_block, position)| {
                let LeafShardBlockInfo {
                    header,
                    transactions_root: _,
                    own_segments,
                } = leaf_shard_block;
                own_segments.map(|own_segments| {
                    (
                        position,
                        header.prefix.shard_index,
                        (
                            own_segments.first_local_segment_index,
                            own_segments.segment_roots.to_vec(),
                        ),
                    )
                })
            })
            .collect();
        // Header roots of leaf shard blocks are expensive to compute under Miri, so they are only
        // computed once
        let leaf_shard_blocks_root = body.leaf_shard_blocks().headers_root();

        Self {
            header: intermediate_shard_header(
                shard_index,
                number,
                body.root_with_leaf_shard_blocks_root(&leaf_shard_blocks_root),
                &leaf_shard_blocks_root,
            ),
            own_segments: body.own_segments().map(|own_segments| {
                (
                    own_segments.first_local_segment_index,
                    own_segments.segment_roots.to_vec(),
                )
            }),
            num_leaf_shard_blocks: u16::try_from(body.leaf_shard_blocks().len()).unwrap(),
            leaf_shards_segments,
        }
    }
}

/// Bytes of segments of leaf shards of an intermediate shard block inside a beacon chain body
fn leaf_shards_segments_bytes(block: &TestIntermediateShardBlock) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (_position, _leaf_shard_index, (_first_local_segment_index, segment_roots)) in
        &block.leaf_shards_segments
    {
        bytes.push(u8::try_from(segment_roots.len()).unwrap());
    }
    for (position, leaf_shard_index, segments) in &block.leaf_shards_segments {
        bytes.extend_from_slice(&position.to_le_bytes());
        bytes.extend_from_slice(&u32::from(*leaf_shard_index).to_le_bytes());
        append_segments(&mut bytes, segments);
    }
    bytes
}

/// Numbers of own segment roots, leaf shard blocks and leaf shard blocks with segments of an
/// intermediate shard block, which a beacon chain body stores separately from its record
fn intermediate_shard_block_counts_bytes(block: &TestIntermediateShardBlock) -> Vec<u8> {
    let mut bytes = vec![block.own_segments.as_ref().map_or(
        0,
        |(_first_local_segment_index, own_segment_roots)| {
            u8::try_from(own_segment_roots.len()).unwrap()
        },
    )];
    bytes.extend_from_slice(&block.num_leaf_shard_blocks.to_le_bytes());
    bytes.extend_from_slice(
        &u16::try_from(block.leaf_shards_segments.len())
            .unwrap()
            .to_le_bytes(),
    );
    bytes
}

/// Bytes of the record of an intermediate shard block inside a beacon chain body, which starts at
/// an 8-bytes boundary, with padding after it
fn intermediate_shard_block_record_bytes(block: &TestIntermediateShardBlock) -> Vec<u8> {
    let mut bytes = block.header.buffer().as_slice().to_vec();
    if let Some(own_segments) = &block.own_segments {
        append_segments(&mut bytes, own_segments);
    }
    bytes.extend_from_slice(&leaf_shards_segments_bytes(block));
    pad_to(&mut bytes, 8);
    bytes
}

/// Bytes of an intermediate shard block info, following the layout described in
/// `IntermediateShardBlockInfo::try_from_standalone_bytes()`
fn intermediate_shard_block_info_bytes(block: &TestIntermediateShardBlock) -> SharedAlignedBuffer {
    let mut bytes = intermediate_shard_block_counts_bytes(block);
    pad_to(&mut bytes, 8);
    bytes.extend_from_slice(&intermediate_shard_block_record_bytes(block));

    SharedAlignedBuffer::from_bytes(&bytes)
}

/// Bytes of a beacon chain body with intermediate shard blocks, following the layout described in
/// `IntermediateShardBlocksInfo::try_from_bytes()`
fn beacon_chain_body_bytes(
    intermediate_shard_blocks: &[TestIntermediateShardBlock],
    pot_checkpoints: &[PotCheckpoints],
) -> SharedAlignedBuffer {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u32::try_from(pot_checkpoints.len()).unwrap().to_le_bytes());
    // No own segments
    bytes.push(0);

    bytes.extend_from_slice(
        &u16::try_from(intermediate_shard_blocks.len())
            .unwrap()
            .to_le_bytes(),
    );
    for block in intermediate_shard_blocks {
        bytes.extend_from_slice(&intermediate_shard_block_counts_bytes(block));
    }
    pad_to(&mut bytes, 8);
    for block in intermediate_shard_blocks {
        bytes.extend_from_slice(&intermediate_shard_block_record_bytes(block));
    }

    for pot_checkpoints in pot_checkpoints {
        for pot_output in pot_checkpoints.iter() {
            bytes.extend_from_slice(pot_output.as_ref());
        }
    }

    SharedAlignedBuffer::from_bytes(&bytes)
}

/// Check that a parsed `info` has the same contents as `block`
fn assert_intermediate_shard_block_info_eq(
    info: &IntermediateShardBlockInfo<'_>,
    block: &TestIntermediateShardBlock,
) {
    // Roots are too expensive to compute under Miri, so headers are compared by their bytes, and
    // the parser with checks has already compared the body root with the one in the header
    assert_eq!(info.header.bytes(), block.header.buffer().as_slice());
    match (&info.own_segments, &block.own_segments) {
        (Some(info_own_segments), Some(own_segments)) => {
            assert_segments_eq(info_own_segments, own_segments);
        }
        (None, None) => {}
        _ => panic!("Own segments mismatch"),
    }
    assert_eq!(info.num_leaf_shard_blocks(), block.num_leaf_shard_blocks);
    assert_eq!(
        info.leaf_shards_segments().len(),
        block.leaf_shards_segments.len()
    );
    for ((info_position, info_shard_index, info_segments), (position, shard_index, segments)) in
        info.leaf_shards_segments().zip(&block.leaf_shards_segments)
    {
        assert_eq!(info_position, *position);
        assert_eq!(info_shard_index, *shard_index);
        assert_segments_eq(&info_segments, segments);
    }
}

/// Parse `intermediate_shard_blocks` and check that the body has the same contents and that the
/// builder writes the same bytes, and that infos of the blocks on their own have the same contents
fn check_beacon_chain_body_with_intermediate_shard_blocks(
    intermediate_shard_blocks: &[TestIntermediateShardBlock],
    pot_checkpoints: &[PotCheckpoints],
) {
    let bytes = beacon_chain_body_bytes(intermediate_shard_blocks, pot_checkpoints);

    let (body, remainder) = BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();
    assert!(remainder.is_empty());
    assert!(body.own_segments().is_none());
    assert_eq!(body.pot_checkpoints(), pot_checkpoints);
    assert_eq!(
        body.intermediate_shard_blocks().len(),
        intermediate_shard_blocks.len()
    );
    for (info, block) in body
        .intermediate_shard_blocks()
        .iter()
        .zip(intermediate_shard_blocks)
    {
        assert_intermediate_shard_block_info_eq(&info, block);

        let owned_info = OwnedIntermediateShardBlockInfo::from_buffer(
            intermediate_shard_block_info_bytes(block),
        )
        .unwrap();
        assert_intermediate_shard_block_info_eq(owned_info.info(), block);
    }

    let owned_body = OwnedBeaconChainBody::new(
        iter::empty(),
        body.intermediate_shard_blocks().iter(),
        pot_checkpoints,
    )
    .unwrap();
    assert_eq!(owned_body.buffer().as_slice(), bytes.as_slice());
}

#[test]
fn beacon_chain_body_with_intermediate_shard_blocks() {
    // A few blocks of the first three intermediate shards with and without segments, and with
    // and without leaf shard blocks without segments
    let intermediate_shard_blocks = [
        TestIntermediateShardBlock::new(1, 0, 0, 3, &[]),
        TestIntermediateShardBlock::new(
            1,
            1,
            1,
            4,
            &[(1, 1 | (1 << 10), 2), (3, 1 | (2 << 10), 1)],
        ),
        TestIntermediateShardBlock::new(2, 0, 0, 1, &[(0, 2 | (1 << 10), 1)]),
        TestIntermediateShardBlock::new(2, 1, 2, 2, &[]),
        TestIntermediateShardBlock::new(3, 0, 0, 2, &[(1, 3 | (1 << 10), 1)]),
        TestIntermediateShardBlock::new(3, 1, 0, 0, &[]),
    ];
    let pot_checkpoints = [PotCheckpoints::default()];

    // Different numbers of blocks need different padding after the numbers of segment roots,
    // there is none for five blocks
    for num_blocks in 1..=intermediate_shard_blocks.len() {
        check_beacon_chain_body_with_intermediate_shard_blocks(
            &intermediate_shard_blocks[..num_blocks],
            &pot_checkpoints,
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Hashes segments of 256 leaf shard blocks, too slow under Miri"
)]
fn beacon_chain_body_with_many_leaf_shards_segments() {
    // More leaf shard blocks with segments than fit into `u8`, each after a leaf shard block
    // without segments
    let many_leaf_shards_segments = (1..=256)
        .map(|leaf_shard| {
            (
                u16::try_from(leaf_shard * 2 - 1).unwrap(),
                3 | (leaf_shard << 10),
                1,
            )
        })
        .collect::<Vec<_>>();
    let intermediate_shard_blocks = [TestIntermediateShardBlock::new(
        3,
        0,
        0,
        512,
        &many_leaf_shards_segments,
    )];

    check_beacon_chain_body_with_intermediate_shard_blocks(
        &intermediate_shard_blocks,
        &[PotCheckpoints::default()],
    );
}

#[test]
fn owned_intermediate_shard_body_with_inconsistent_leaf_shard_blocks() {
    let leaf_shard_blocks = [
        TestLeafShardBlock::new(1 | (1 << 10), 0, 1),
        TestLeafShardBlock::new(1 | (1 << 10), 1, 1),
        TestLeafShardBlock::new(1 | (2 << 10), 0, 1),
    ];
    let new_body = |leaf_shard_blocks: Vec<LeafShardBlockInfo<'_>>| {
        OwnedIntermediateShardBody::new(iter::empty(), leaf_shard_blocks.into_iter())
    };

    // Blocks of a parsed body, which are in order there
    let bytes = intermediate_shard_body_bytes(Some(&segments(3, 1)), &leaf_shard_blocks);
    let (body, _remainder) = IntermediateShardBody::try_from_bytes(bytes.as_slice()).unwrap();
    let infos = body.leaf_shard_blocks().iter().collect::<Vec<_>>();
    new_body(infos.clone()).unwrap();
    // Block numbers of the same shard and then shard indices out of order
    for (first, second) in [(1, 0), (2, 0)] {
        assert_matches!(
            new_body(vec![infos[first].clone(), infos[second].clone()]),
            Err(OwnedIntermediateShardBodyError::InconsistentLeafShardBlocks)
        );
    }

    // Blocks of the same shard with equal numbers, and local segment indices that don't increase,
    // also across a block without segments
    for (blocks, consistent) in [
        (&[(0, Some(5)), (1, None), (2, Some(6))][..], true),
        (&[(0, None), (0, None)], false),
        (&[(0, Some(5)), (1, Some(5))], false),
        (&[(0, Some(5)), (1, None), (2, Some(5))], false),
    ] {
        let leaf_shard_blocks = blocks
            .iter()
            .map(|&(number, first_local_segment_index)| {
                TestLeafShardBlock::with_segments(
                    1 | (1 << 10),
                    number,
                    first_local_segment_index.map(|index| segments(index, 1)),
                )
            })
            .collect::<Vec<_>>();
        let bytes = intermediate_shard_body_bytes(None, &leaf_shard_blocks);
        assert_eq!(
            IntermediateShardBody::try_from_bytes(bytes.as_slice()).is_some(),
            consistent,
            "{blocks:?}"
        );
    }
}

/// Check that the intermediate shard body with `leaf_shard_blocks` is rejected by the parser, and
/// that the info of the block at `inconsistent_block` on its own is rejected by its parser
fn assert_inconsistent_leaf_shard_blocks(
    leaf_shard_blocks: &[TestLeafShardBlock],
    inconsistent_block: usize,
) {
    let bytes = intermediate_shard_body_bytes(None, leaf_shard_blocks);
    assert!(IntermediateShardBody::try_from_bytes(bytes.as_slice()).is_none());
    OwnedLeafShardBlockInfo::from_buffer(leaf_shard_block_info_bytes(
        &leaf_shard_blocks[inconsistent_block],
    ))
    .unwrap_err();
}

#[test]
fn intermediate_shard_body_checks_leaf_shard_blocks_without_segments() {
    // Leaf shard blocks without segments around one with segments
    let leaf_shard_blocks = || {
        [
            TestLeafShardBlock::new(1 | (1 << 10), 0, 0),
            TestLeafShardBlock::new(1 | (1 << 10), 1, 1),
            TestLeafShardBlock::new(1 | (2 << 10), 0, 0),
        ]
    };
    let bytes = intermediate_shard_body_bytes(None, &leaf_shard_blocks());
    let (body, _remainder) = IntermediateShardBody::try_from_bytes(bytes.as_slice()).unwrap();
    let owned_body =
        OwnedIntermediateShardBody::new(iter::empty(), body.leaf_shard_blocks().iter()).unwrap();
    assert_eq!(owned_body.buffer().as_slice(), bytes.as_slice());

    // Segments of a leaf shard block dropped, with its transactions root
    let mut blocks = leaf_shard_blocks();
    blocks[1].segments = None;
    assert_inconsistent_leaf_shard_blocks(&blocks, 1);

    // Segments added to a leaf shard block without segments
    let mut blocks = leaf_shard_blocks();
    blocks[2].segments = Some(segments(0, 1));
    assert_inconsistent_leaf_shard_blocks(&blocks, 2);

    // Another transactions root of leaf shard blocks with and without segments
    for index in [0, 1, 2] {
        let mut blocks = leaf_shard_blocks();
        blocks[index].transactions_root = Blake3Hash::new([0xff; _]);
        assert_inconsistent_leaf_shard_blocks(&blocks, index);
    }
}

#[test]
fn owned_beacon_chain_body_with_inconsistent_intermediate_shard_blocks() {
    let intermediate_shard_blocks = [
        TestIntermediateShardBlock::new(1, 0, 1, 1, &[]),
        TestIntermediateShardBlock::new(1, 1, 1, 2, &[(1, 1 | (1 << 10), 1)]),
        TestIntermediateShardBlock::new(2, 0, 1, 0, &[]),
    ];
    let bytes = beacon_chain_body_bytes(&intermediate_shard_blocks, &[]);
    let (body, _remainder) = BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();
    let infos = body.intermediate_shard_blocks().iter().collect::<Vec<_>>();
    let new_body = |intermediate_shard_blocks: Vec<IntermediateShardBlockInfo<'_>>| {
        OwnedBeaconChainBody::new(iter::empty(), intermediate_shard_blocks.into_iter(), &[])
    };
    new_body(infos.clone()).unwrap();

    // Block numbers of the same shard and then shard indices out of order
    for (first, second) in [(1, 0), (2, 0)] {
        assert_matches!(
            new_body(vec![infos[first].clone(), infos[second].clone()]),
            Err(OwnedBeaconChainBodyError::InconsistentIntermediateShardBlocks)
        );
    }

    // Blocks of the same shard with equal numbers, and local segment indices that don't increase,
    // also across a block without segments
    for (blocks, consistent) in [
        (&[(0, Some(5)), (1, None), (2, Some(6))][..], true),
        (&[(0, None), (0, None)], false),
        (&[(0, Some(5)), (1, Some(5))], false),
        (&[(0, Some(5)), (1, None), (2, Some(5))], false),
    ] {
        let intermediate_shard_blocks = blocks
            .iter()
            .map(|&(number, first_local_segment_index)| {
                TestIntermediateShardBlock::with_segments(
                    1,
                    number,
                    first_local_segment_index.map(|index| segments(index, 1)),
                    0,
                    Vec::new(),
                )
            })
            .collect::<Vec<_>>();
        let bytes = beacon_chain_body_bytes(&intermediate_shard_blocks, &[]);
        assert_eq!(
            BeaconChainBody::try_from_bytes(bytes.as_slice()).is_some(),
            consistent,
            "{blocks:?}"
        );
    }
}

#[test]
fn beacon_chain_body_checks_segments_against_the_header_root() {
    // No segments, own segments, segments of a leaf shard block and both
    for block in [
        TestIntermediateShardBlock::new(1, 1, 0, 2, &[]),
        TestIntermediateShardBlock::new(1, 1, 1, 0, &[]),
        TestIntermediateShardBlock::new(1, 1, 0, 1, &[(0, 1 | (1 << 10), 1)]),
        TestIntermediateShardBlock::new(
            1,
            1,
            2,
            3,
            &[(0, 1 | (1 << 10), 1), (2, 1 | (2 << 10), 2)],
        ),
    ] {
        let bytes = beacon_chain_body_bytes(slice::from_ref(&block), &[]);
        BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();

        // The same segments and body root, but a header that stores a different root of leaf
        // shard blocks than the one the body root was built with
        let mut block = block;
        block.header = intermediate_shard_header(
            1,
            1,
            block.header.header().result.body_root,
            &Blake3Hash::new([0xff; _]),
        );
        assert_inconsistent_intermediate_shard_block(&block);
    }
}

/// Bodies of intermediate shard blocks of shard 1 with segments of leaf shard blocks at different
/// positions, with and without own segments and leaf shard blocks
fn intermediate_shard_bodies() -> Vec<SharedAlignedBuffer> {
    let with_segments = |shard_index, number| TestLeafShardBlock::new(shard_index, number, 1);
    let without_segments = |shard_index, number| TestLeafShardBlock::new(shard_index, number, 0);

    [
        (
            Some(segments(10, 1)),
            vec![
                without_segments(1 | (1 << 10), 0),
                with_segments(1 | (1 << 10), 1),
                without_segments(1 | (1 << 10), 2),
                with_segments(1 | (2 << 10), 0),
            ],
        ),
        (
            Some(segments(20, 2)),
            vec![
                without_segments(1 | (1 << 10), 0),
                without_segments(1 | (2 << 10), 0),
            ],
        ),
        (
            None,
            vec![
                with_segments(1 | (1 << 10), 0),
                with_segments(1 | (1 << 10), 1),
            ],
        ),
        (
            None,
            vec![
                without_segments(1 | (1 << 10), 0),
                without_segments(1 | (1 << 10), 1),
                without_segments(1 | (2 << 10), 0),
            ],
        ),
        (Some(segments(30, 1)), Vec::new()),
        (None, Vec::new()),
    ]
    .iter()
    .map(|(own_segments, leaf_shard_blocks)| {
        intermediate_shard_body_bytes(own_segments.as_ref(), leaf_shard_blocks)
    })
    .collect()
}

#[test]
fn beacon_chain_body_accepts_intermediate_shard_blocks_built_from_their_bodies() {
    let bodies = intermediate_shard_bodies();
    let intermediate_shard_blocks = bodies
        .iter()
        .zip(0..)
        .map(|(bytes, number)| {
            let (body, _remainder) =
                IntermediateShardBody::try_from_bytes(bytes.as_slice()).unwrap();
            TestIntermediateShardBlock::from_body(1, number, &body)
        })
        .collect::<Vec<_>>();

    // Each block is checked on its own by the parser, so checking all of them in the same body
    // also checks each of them
    check_beacon_chain_body_with_intermediate_shard_blocks(&intermediate_shard_blocks, &[]);
}

#[test]
fn beacon_chain_segments_root_commits_to_intermediate_shard_body_nodes() {
    for bytes in intermediate_shard_bodies() {
        let (intermediate_shard_body, _remainder) =
            IntermediateShardBody::try_from_bytes(bytes.as_slice()).unwrap();
        let block = TestIntermediateShardBlock::from_body(1, 0, &intermediate_shard_body);
        let bytes = beacon_chain_body_bytes(slice::from_ref(&block), &[]);
        let (body, _remainder) = BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();

        // The inner node over own segments and segments of leaf shards in the body tree of the
        // intermediate shard block
        let segments_node = IntermediateShardBodyMerkleTree::compute_root_only_array(
            (),
            &[
                *intermediate_shard_body
                    .own_segments()
                    .as_ref()
                    .map_or_default(OwnSegments::root),
                *intermediate_shard_body.leaf_shard_blocks().segments_root(),
            ],
        );
        // The header of the block stores the root of leaf shard blocks and the body root, which
        // are expensive to compute again under Miri
        let header = block.header.header();
        assert_eq!(
            IntermediateShardBodyMerkleTree::compute_root_only_array(
                (),
                &[segments_node, **header.leaf_shard_blocks_root()]
            ),
            *header.result.body_root
        );

        assert_eq!(
            *body.intermediate_shard_blocks().segments_root(),
            IntermediateShardsSegmentsMerkleTree::compute_root_only::<
                { u64::from(u16::MAX) },
                _,
                _,
            >((), [segments_node])
            .unwrap()
        );
    }
}

#[test]
fn intermediate_shard_block_roots_are_tree_roots_of_header_roots() {
    let intermediate_shard_blocks = (0..3)
        .map(|number| TestIntermediateShardBlock::new(1, number, 0, 1, &[]))
        .collect::<Vec<_>>();

    for num_blocks in [1, 3] {
        let intermediate_shard_blocks = &intermediate_shard_blocks[..num_blocks];
        let bytes = beacon_chain_body_bytes(intermediate_shard_blocks, &[]);
        let (body, _remainder) = BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();
        let block_roots = intermediate_shard_blocks
            .iter()
            .map(|block| **block.header.root())
            .collect::<Vec<_>>();

        let headers_root = body.intermediate_shard_blocks().headers_root();
        assert_eq!(
            *headers_root,
            ChildIntermediateShardBlocksMerkleTree::compute_root_only::<
                { u64::from(u16::MAX) },
                _,
                _,
            >((), block_roots.iter().copied())
            .unwrap()
        );
        if let [block_root] = block_roots.as_slice() {
            // The root of a tree with a single leaf is not the leaf itself
            assert_ne!(headers_root, *block_root);
        }
    }
}

/// Check that the beacon chain body with `block` and the info of `block` on its own are rejected by
/// the parsers
fn assert_inconsistent_intermediate_shard_block(block: &TestIntermediateShardBlock) {
    let bytes = beacon_chain_body_bytes(slice::from_ref(block), &[]);
    assert!(BeaconChainBody::try_from_bytes(bytes.as_slice()).is_none());
    OwnedIntermediateShardBlockInfo::from_buffer(intermediate_shard_block_info_bytes(block))
        .unwrap_err();
}

#[test]
fn beacon_chain_body_with_wrong_leaf_shard_segments_positions() {
    let block = || {
        TestIntermediateShardBlock::new(1, 1, 1, 6, &[(1, 1 | (1 << 10), 1), (4, 1 | (3 << 10), 2)])
    };
    check_beacon_chain_body_with_intermediate_shard_blocks(&[block()], &[]);

    // Another number of leaf shard blocks
    for num_leaf_shard_blocks in [5, 7] {
        let mut block = block();
        block.num_leaf_shard_blocks = num_leaf_shard_blocks;
        assert_inconsistent_intermediate_shard_block(&block);
    }

    // An entry moved to a neighbouring position of a leaf shard block without segments
    for (index, position) in [(0, 0), (0, 2), (1, 3), (1, 5)] {
        let mut block = block();
        let (entry_position, _leaf_shard_index, _segments) = &mut block.leaf_shards_segments[index];
        *entry_position = position;
        assert_inconsistent_intermediate_shard_block(&block);
    }

    // An entry dropped
    for index in [0, 1] {
        let mut block = block();
        block.leaf_shards_segments.remove(index);
        assert_inconsistent_intermediate_shard_block(&block);
    }

    // An entry duplicated at a position of a leaf shard block without segments, and an entry of
    // another leaf shard added there
    let mut block_with_duplicate = block();
    let (_position, leaf_shard_index, segments) =
        block_with_duplicate.leaf_shards_segments[1].clone();
    block_with_duplicate
        .leaf_shards_segments
        .push((5, leaf_shard_index, segments.clone()));
    let mut block_with_another = block();
    block_with_another.leaf_shards_segments.push((
        5,
        ShardIndex::new(1 | (4 << 10)).unwrap(),
        segments,
    ));
    for block in [block_with_duplicate, block_with_another] {
        assert_inconsistent_intermediate_shard_block(&block);
    }

    // An entry of another child leaf shard, which keeps the order of shard indices
    let mut block_with_another_shard = block();
    let (_position, leaf_shard_index, _segments) =
        &mut block_with_another_shard.leaf_shards_segments[0];
    *leaf_shard_index = ShardIndex::new(1 | (2 << 10)).unwrap();
    assert_inconsistent_intermediate_shard_block(&block_with_another_shard);

    // Positions that aren't increasing or not smaller than the number of leaf shard blocks are
    // rejected by both parsers
    for positions in [[4, 1], [1, 1], [1, 6]] {
        let mut block = block();
        for ((position, _leaf_shard_index, _segments), new_position) in
            block.leaf_shards_segments.iter_mut().zip(positions)
        {
            *position = new_position;
        }
        assert_inconsistent_intermediate_shard_block(&block);
    }
}

#[test]
fn beacon_chain_body_checks_intermediate_shard_blocks_without_segments() {
    // Leaf shard blocks without segments, but no segments at all
    check_beacon_chain_body_with_intermediate_shard_blocks(
        &[TestIntermediateShardBlock::new(1, 1, 0, 3, &[])],
        &[],
    );

    // Own segments dropped
    let mut block = TestIntermediateShardBlock::new(1, 1, 1, 3, &[]);
    block.own_segments = None;
    assert_inconsistent_intermediate_shard_block(&block);

    // Segments of a leaf shard block dropped
    let mut block = TestIntermediateShardBlock::new(1, 1, 0, 3, &[(1, 1 | (1 << 10), 1)]);
    block.leaf_shards_segments.clear();
    assert_inconsistent_intermediate_shard_block(&block);

    // Another number of leaf shard blocks without segments
    for num_leaf_shard_blocks in [0, 2, 4] {
        let mut block = TestIntermediateShardBlock::new(1, 1, 0, 3, &[]);
        block.num_leaf_shard_blocks = num_leaf_shard_blocks;
        assert_inconsistent_intermediate_shard_block(&block);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Hashes trees of 65535 leaf shard blocks, too slow under Miri"
)]
fn beacon_chain_body_with_many_empty_leaf_shard_blocks() {
    // The largest number of leaf shard blocks, without segments and with segments in the last one
    for leaf_shards_segments in [&[][..], &[(u16::MAX - 1, 1 | (1 << 10), 1)]] {
        check_beacon_chain_body_with_intermediate_shard_blocks(
            &[TestIntermediateShardBlock::new(
                1,
                1,
                0,
                u16::MAX,
                leaf_shards_segments,
            )],
            &[],
        );
    }
}

#[test]
fn beacon_chain_body_with_leaf_shard_segments_without_segment_roots() {
    // Segments of a leaf shard block with one segment root and with none
    for (num_segment_roots, valid) in [(1, true), (0, false)] {
        let block =
            TestIntermediateShardBlock::new(1, 0, 0, 1, &[(0, 1 | (1 << 10), num_segment_roots)]);
        let bytes = beacon_chain_body_bytes(slice::from_ref(&block), &[]);
        assert_eq!(
            BeaconChainBody::try_from_bytes(bytes.as_slice()).is_some(),
            valid
        );
        assert_eq!(
            OwnedIntermediateShardBlockInfo::from_buffer(intermediate_shard_block_info_bytes(
                &block
            ))
            .is_ok(),
            valid
        );
    }
}

#[test]
fn beacon_chain_body_checks_leaf_shards_of_intermediate_shard_blocks() {
    let leaf_shard_index = |leaf_shard: u32| ShardIndex::new(1 | (leaf_shard << 10)).unwrap();
    // Leaf shard blocks with segments at the first and the last of three positions, with their
    // shard indices and local segment indices
    let block = |leaf_shards_segments: [(ShardIndex, u64); 2]| {
        TestIntermediateShardBlock::with_segments(
            1,
            1,
            None,
            3,
            leaf_shards_segments
                .into_iter()
                .zip([0, 2])
                .map(
                    |((leaf_shard_index, first_local_segment_index), position)| {
                        (
                            position,
                            leaf_shard_index,
                            segments(first_local_segment_index, 1),
                        )
                    },
                )
                .collect(),
        )
    };

    // Leaf shards ordered by shard index, and segments of the same leaf shard by local segment
    // index
    for leaf_shards_segments in [
        [(leaf_shard_index(1), 5), (leaf_shard_index(2), 5)],
        [(leaf_shard_index(1), 5), (leaf_shard_index(1), 6)],
    ] {
        check_beacon_chain_body_with_intermediate_shard_blocks(&[block(leaf_shards_segments)], &[]);
    }

    // Leaf shards out of order, segments of the same leaf shard out of order or with the same
    // local segment index, and a leaf shard of another intermediate shard
    for leaf_shards_segments in [
        [(leaf_shard_index(2), 5), (leaf_shard_index(1), 5)],
        [(leaf_shard_index(1), 6), (leaf_shard_index(1), 5)],
        [(leaf_shard_index(1), 5), (leaf_shard_index(1), 5)],
        [
            (leaf_shard_index(1), 5),
            (ShardIndex::new(2 | (1 << 10)).unwrap(), 5),
        ],
    ] {
        assert_inconsistent_intermediate_shard_block(&block(leaf_shards_segments));
    }
}

#[test]
fn owned_intermediate_shard_block_info_checks_its_bytes() {
    // Own segments and segments of two leaf shard blocks
    let block = TestIntermediateShardBlock::new(
        1,
        1,
        1,
        6,
        &[(1, 1 | (1 << 10), 1), (4, 1 | (3 << 10), 2)],
    );
    let bytes = intermediate_shard_block_info_bytes(&block);
    let bytes = bytes.as_slice();
    OwnedIntermediateShardBlockInfo::from_buffer(SharedAlignedBuffer::from_bytes(bytes)).unwrap();
    let assert_rejected = |bytes: &[u8]| {
        OwnedIntermediateShardBlockInfo::from_buffer(SharedAlignedBuffer::from_bytes(bytes))
            .unwrap_err();
    };

    // Counts with padding, the header and own segments come before segments of leaf shards
    let leaf_shards_segments_offset = 8 + block.header.buffer().as_slice().len() + 8 + 32;
    let len_without_padding =
        leaf_shards_segments_offset + leaf_shards_segments_bytes(&block).len();
    assert!(!len_without_padding.is_multiple_of(8));
    assert_eq!(bytes.len(), len_without_padding.next_multiple_of(8));

    // Extra bytes after the info, and padding at the end cut off
    assert_rejected(&[bytes, &[0; 8]].concat());
    assert_rejected(&bytes[..bytes.len() - 1]);

    // Non-zero padding after counts and at the end
    for offset in [5, 7, bytes.len() - 1] {
        let mut bytes = bytes.to_vec();
        bytes[offset] = 1;
        assert_rejected(&bytes);
    }

    // No segment roots in segments of a leaf shard block, and the last byte of the last segment
    // root changed
    for (offset, byte) in [
        (leaf_shards_segments_offset, 0),
        (len_without_padding - 1, bytes[len_without_padding - 1] ^ 1),
    ] {
        let mut bytes = bytes.to_vec();
        bytes[offset] = byte;
        assert_rejected(&bytes);
    }
}

/// Intermediate shard blocks of shard 1 with bodies from `intermediate_shard_bodies()`, together
/// with the same blocks for writing bytes by hand
fn intermediate_shard_blocks() -> Vec<(OwnedIntermediateShardBlock, TestIntermediateShardBlock)> {
    intermediate_shard_bodies()
        .into_iter()
        .zip(0..)
        .map(|(body_bytes, number)| {
            let (body, _remainder) =
                IntermediateShardBody::try_from_bytes(body_bytes.as_slice()).unwrap();
            let test_block = TestIntermediateShardBlock::from_body(1, number, &body);
            let block = OwnedIntermediateShardBlock::from_buffers(
                test_block.header.buffer().clone(),
                body_bytes,
            )
            .unwrap();

            (block, test_block)
        })
        .collect()
}

#[test]
fn owned_intermediate_shard_block_info_from_block() {
    // With and without own segments and leaf shard blocks, and with segments in some, none and
    // all leaf shard blocks
    for (block, test_block) in intermediate_shard_blocks() {
        let info = OwnedIntermediateShardBlockInfo::from_block(&block.block());
        assert_eq!(
            info.buffer().as_slice(),
            intermediate_shard_block_info_bytes(&test_block).as_slice()
        );
        assert_intermediate_shard_block_info_eq(info.info(), &test_block);

        let parsed_info =
            OwnedIntermediateShardBlockInfo::from_buffer(info.buffer().clone()).unwrap();
        assert_intermediate_shard_block_info_eq(parsed_info.info(), &test_block);
    }
}

#[test]
fn beacon_chain_body_with_owned_intermediate_shard_block_infos() {
    let (blocks, test_blocks) = intermediate_shard_blocks()
        .into_iter()
        .unzip::<_, _, Vec<_>, Vec<_>>();
    let infos = blocks
        .iter()
        .map(|block| OwnedIntermediateShardBlockInfo::from_block(&block.block()))
        .collect::<Vec<_>>();

    let body = OwnedBeaconChainBody::new(
        iter::empty(),
        infos.iter().map(|info| info.info().clone()),
        &[],
    )
    .unwrap();
    let bytes = body.buffer().as_slice();
    // The same bytes as written by hand, and as built from infos of the parsed body
    assert_eq!(bytes, beacon_chain_body_bytes(&test_blocks, &[]).as_slice());
    assert_eq!(
        OwnedBeaconChainBody::new(
            iter::empty(),
            body.body().intermediate_shard_blocks().iter(),
            &[],
        )
        .unwrap()
        .buffer()
        .as_slice(),
        bytes
    );

    // Counts of infos follow the number of PoT checkpoints, the zero number of own segment roots
    // and the number of blocks, and the rest of infos follow padding after them
    let counts_offset = size_of::<u32>() + size_of::<u8>() + size_of::<u16>();
    let records_offset = (counts_offset + infos.len() * 5).next_multiple_of(8);
    assert_eq!(
        &bytes[counts_offset..][..infos.len() * 5],
        infos
            .iter()
            .flat_map(|info| &info.buffer().as_slice()[..5])
            .copied()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        &bytes[records_offset..],
        infos
            .iter()
            .flat_map(|info| &info.buffer().as_slice()[8..])
            .copied()
            .collect::<Vec<_>>()
    );
}

#[test]
fn owned_leaf_shard_block_info_checks_its_bytes() {
    // Own segments with two segment roots
    let block = TestLeafShardBlock::new(1 | (1 << 10), 1, 2);
    let bytes = leaf_shard_block_info_bytes(&block);
    let bytes = bytes.as_slice();
    OwnedLeafShardBlockInfo::from_buffer(SharedAlignedBuffer::from_bytes(bytes)).unwrap();
    let assert_rejected = |bytes: &[u8]| {
        OwnedLeafShardBlockInfo::from_buffer(SharedAlignedBuffer::from_bytes(bytes)).unwrap_err();
    };

    // The number of own segment roots with padding and the header come before padding and the
    // root of transactions, which own segments follow
    let header_len = block.header.buffer().as_slice().len();
    assert!(!header_len.is_multiple_of(8));
    let transactions_root_offset = (8 + header_len).next_multiple_of(8);
    assert_eq!(bytes.len(), transactions_root_offset + 32 + 8 + 2 * 32);

    // Extra bytes after the info, and the end of the last segment root cut off
    assert_rejected(&[bytes, &[0; 8]].concat());
    assert_rejected(&bytes[..bytes.len() - 1]);

    // Non-zero padding after the number of own segment roots and after the header
    for offset in [1, 7, transactions_root_offset - 1] {
        let mut bytes = bytes.to_vec();
        bytes[offset] = 1;
        assert_rejected(&bytes);
    }

    // No own segment roots, fewer and more of them, and the root of transactions and the last byte
    // of the last segment root changed
    for (offset, byte) in [
        (0, 0),
        (0, 1),
        (0, 3),
        (
            transactions_root_offset,
            bytes[transactions_root_offset] ^ 1,
        ),
        (bytes.len() - 1, bytes[bytes.len() - 1] ^ 1),
    ] {
        let mut bytes = bytes.to_vec();
        bytes[offset] = byte;
        assert_rejected(&bytes);
    }
}

/// Leaf shard blocks of two leaf shards of the first intermediate shard, with and without own
/// segments and transactions, together with the same blocks for writing bytes by hand
fn leaf_shard_blocks() -> Vec<(OwnedLeafShardBlock, TestLeafShardBlock)> {
    [
        (1 | (1 << 10), 0, None, false),
        (1 | (1 << 10), 1, Some(segments(10, 2)), true),
        (1 | (2 << 10), 0, Some(segments(20, 1)), false),
        (1 | (2 << 10), 1, None, true),
    ]
    .into_iter()
    .map(|(shard_index, number, segments, with_transaction)| {
        let (first_local_segment_index, segment_roots) = segments
            .clone()
            .unwrap_or((LocalSegmentIndex::ZERO, Vec::new()));
        let mut builder = OwnedLeafShardBody::init(segment_roots.iter().enumerate().map(
            |(position, &segment_root)| {
                let position = LocalSegmentIndex::from(u64::try_from(position).unwrap());
                (first_local_segment_index + position, segment_root)
            },
        ))
        .unwrap();
        if with_transaction {
            builder.add_transaction(&transaction()).unwrap();
        }
        let body = builder.finish();
        let header = leaf_shard_header(shard_index, number, body.root());
        let block =
            OwnedLeafShardBlock::from_buffers(header.buffer().clone(), body.buffer().clone())
                .unwrap();
        let test_block = TestLeafShardBlock {
            header,
            transactions_root: body.body().transactions().root(),
            segments,
        };

        (block, test_block)
    })
    .collect()
}

#[test]
fn owned_leaf_shard_block_info_from_block() {
    // With and without own segments and transactions
    for (block, test_block) in leaf_shard_blocks() {
        let info = OwnedLeafShardBlockInfo::from_block(&block.block());
        assert_eq!(
            info.buffer().as_slice(),
            leaf_shard_block_info_bytes(&test_block).as_slice()
        );
        assert_leaf_shard_block_info_eq(info.info(), &test_block);

        let parsed_info = OwnedLeafShardBlockInfo::from_buffer(info.buffer().clone()).unwrap();
        assert_leaf_shard_block_info_eq(parsed_info.info(), &test_block);
    }
}

#[test]
fn intermediate_shard_body_with_owned_leaf_shard_block_infos() {
    let (blocks, test_blocks) = leaf_shard_blocks()
        .into_iter()
        .unzip::<_, _, Vec<_>, Vec<_>>();
    let infos = blocks
        .iter()
        .map(|block| OwnedLeafShardBlockInfo::from_block(&block.block()))
        .collect::<Vec<_>>();

    let body = OwnedIntermediateShardBody::new(
        iter::empty(),
        infos.iter().map(|info| info.info().clone()),
    )
    .unwrap();
    let bytes = body.buffer().as_slice();
    // The same bytes as written by hand, and as built from infos of the parsed body
    assert_eq!(
        bytes,
        intermediate_shard_body_bytes(None, &test_blocks).as_slice()
    );
    assert_eq!(
        OwnedIntermediateShardBody::new(iter::empty(), body.body().leaf_shard_blocks().iter())
            .unwrap()
            .buffer()
            .as_slice(),
        bytes
    );

    // Numbers of own segment roots of infos follow the zero number of own segment roots and the
    // number of blocks, and the rest of infos follow padding after them
    let counts_offset = size_of::<u8>() + size_of::<u16>();
    let records_offset = (counts_offset + infos.len()).next_multiple_of(8);
    assert_eq!(
        &bytes[counts_offset..][..infos.len()],
        infos
            .iter()
            .map(|info| info.buffer().as_slice()[0])
            .collect::<Vec<_>>()
    );
    assert_eq!(
        &bytes[records_offset..],
        infos
            .iter()
            .flat_map(|info| &info.buffer().as_slice()[8..])
            .copied()
            .collect::<Vec<_>>()
    );
}

/// Two segment roots that start at the largest index for which the index after the last root
/// still fits into `u64`, and two that start one index later, each with whether they are valid
fn segments_near_u64_max() -> [((LocalSegmentIndex, Vec<SegmentRoot>), bool); 2] {
    [
        (segments(u64::MAX - 2, 2), true),
        (segments(u64::MAX - 1, 2), false),
    ]
}

#[test]
fn own_segments_constructor_checks_invariants() {
    // Between 1 and `u8::MAX` segment roots
    let segment_roots = [SegmentRoot::default(); 256];
    assert!(OwnSegments::new(LocalSegmentIndex::ZERO, &[]).is_none());
    assert!(OwnSegments::new(LocalSegmentIndex::ZERO, &segment_roots).is_none());
    for num_segment_roots in [1, u8::MAX] {
        let own_segments = OwnSegments::new(
            LocalSegmentIndex::ZERO,
            &segment_roots[..usize::from(num_segment_roots)],
        )
        .unwrap();
        assert_eq!(own_segments.num_segment_roots().get(), num_segment_roots);
    }

    // The local segment index after the last segment root fits into `u64` or doesn't
    for ((first_local_segment_index, segment_roots), valid) in segments_near_u64_max() {
        let own_segments = OwnSegments::new(first_local_segment_index, &segment_roots);
        assert_eq!(own_segments.is_some(), valid);
        if let Some(own_segments) = own_segments {
            // The last segment root is right before `u64::MAX`, which the iterator doesn't need to
            // compute
            assert_eq!(
                own_segments.iter().collect::<Vec<_>>(),
                [
                    (LocalSegmentIndex::from(u64::MAX - 2), &segment_roots[0]),
                    (LocalSegmentIndex::from(u64::MAX - 1), &segment_roots[1]),
                ]
            );
        }
    }
}

#[test]
fn builders_reject_too_many_own_segment_roots_and_child_shard_blocks() {
    // Numbers are checked before anything is iterated, so iterators of any length are cheap
    let own_segments = || iter::repeat_n((LocalSegmentIndex::ZERO, SegmentRoot::default()), 256);
    assert_matches!(
        OwnedBeaconChainBody::new(
            own_segments(),
            iter::empty::<IntermediateShardBlockInfo<'_>>(),
            &[]
        ),
        Err(OwnedBeaconChainBodyError::TooManyOwnSegmentRoots { actual: 256 })
    );
    assert_matches!(
        OwnedIntermediateShardBody::new(own_segments(), iter::empty::<LeafShardBlockInfo<'_>>()),
        Err(OwnedIntermediateShardBodyError::TooManyOwnSegmentRoots { actual: 256 })
    );
    assert_matches!(
        OwnedLeafShardBody::init(own_segments()),
        Err(OwnedLeafShardBodyError::TooManyOwnSegmentRoots { actual: 256 })
    );

    let bytes = beacon_chain_body_bytes(&[TestIntermediateShardBlock::new(1, 0, 0, 0, &[])], &[]);
    let (body, _remainder) = BeaconChainBody::try_from_bytes(bytes.as_slice()).unwrap();
    let intermediate_shard_block = body.intermediate_shard_blocks().iter().next().unwrap();
    assert_matches!(
        OwnedBeaconChainBody::new(
            iter::empty(),
            iter::repeat_n(intermediate_shard_block, 65536),
            &[]
        ),
        Err(OwnedBeaconChainBodyError::TooManyIntermediateShardBlocks { actual: 65536 })
    );

    let bytes =
        intermediate_shard_body_bytes(None, &[TestLeafShardBlock::new(1 | (1 << 10), 0, 0)]);
    let (body, _remainder) = IntermediateShardBody::try_from_bytes(bytes.as_slice()).unwrap();
    let leaf_shard_block = body.leaf_shard_blocks().iter().next().unwrap();
    assert_matches!(
        OwnedIntermediateShardBody::new(iter::empty(), iter::repeat_n(leaf_shard_block, 65536)),
        Err(OwnedIntermediateShardBodyError::TooManyLeafShardBlocks { actual: 65536 })
    );
}

#[test]
fn own_segments_with_local_segment_indices_near_u64_max() {
    // `OwnSegments::iter()` relies on parsers rejecting own segments that go past `u64::MAX`
    for (own_segments, valid) in segments_near_u64_max() {
        // No PoT checkpoints and no intermediate shard blocks
        let mut bytes = 0u32.to_le_bytes().to_vec();
        bytes.push(2);
        append_segments(&mut bytes, &own_segments);
        bytes.extend_from_slice(&0u16.to_le_bytes());
        pad_to(&mut bytes, 8);
        let bytes = SharedAlignedBuffer::<Align16>::from_bytes(&bytes);
        let body = BeaconChainBody::try_from_bytes(bytes.as_slice());
        assert_eq!(body.is_some(), valid);
        if let Some((body, _remainder)) = body {
            assert_eq!(body.to_owned().buffer().as_slice(), bytes.as_slice());
        }

        let bytes = intermediate_shard_body_bytes(Some(&own_segments), &[]);
        let body = IntermediateShardBody::try_from_bytes(bytes.as_slice());
        assert_eq!(body.is_some(), valid);
        if let Some((body, _remainder)) = body {
            assert_eq!(body.to_owned().buffer().as_slice(), bytes.as_slice());
        }

        // No transactions
        let mut bytes = vec![2];
        append_segments(&mut bytes, &own_segments);
        bytes.extend_from_slice(&0u32.to_le_bytes());
        pad_to(&mut bytes, 16);
        let bytes = SharedAlignedBuffer::<Align16>::from_bytes(&bytes);
        let body = LeafShardBody::try_from_bytes(bytes.as_slice());
        assert_eq!(body.is_some(), valid);
        if let Some((body, _remainder)) = body {
            assert_eq!(body.to_owned().buffer().as_slice(), bytes.as_slice());
        }
    }
}

#[test]
fn leaf_shard_blocks_with_local_segment_indices_near_u64_max() {
    for (leaf_shard_segments, valid) in segments_near_u64_max() {
        let leaf_shard_block =
            TestLeafShardBlock::with_segments(1 | (1 << 10), 0, Some(leaf_shard_segments));
        let info =
            OwnedLeafShardBlockInfo::from_buffer(leaf_shard_block_info_bytes(&leaf_shard_block));
        assert_eq!(info.is_ok(), valid);

        let bytes = intermediate_shard_body_bytes(Some(&segments(3, 1)), &[leaf_shard_block]);
        let body = IntermediateShardBody::try_from_bytes(bytes.as_slice());
        assert_eq!(body.is_some(), valid);
        if let Some((body, _remainder)) = body {
            assert_eq!(body.to_owned().buffer().as_slice(), bytes.as_slice());
        }

        // Leaf shard blocks follow the number of own segment roots, the local segment index of the
        // first one and the only root
        let leaf_shard_blocks_bytes = &bytes.as_slice()
            [size_of::<u8>() + size_of::<LocalSegmentIndex>() + SegmentRoot::SIZE..];
        assert_eq!(
            LeafShardBlocksInfo::try_from_bytes(leaf_shard_blocks_bytes).is_some(),
            valid
        );
    }
}

#[test]
fn intermediate_shard_blocks_with_local_segment_indices_near_u64_max() {
    let leaf_shard_index = ShardIndex::new(1 | (1 << 10)).unwrap();
    for (near_max_segments, valid) in segments_near_u64_max() {
        // Own segments and segments of a leaf shard
        for intermediate_shard_block in [
            TestIntermediateShardBlock::with_segments(
                1,
                0,
                Some(near_max_segments.clone()),
                0,
                Vec::new(),
            ),
            TestIntermediateShardBlock::with_segments(
                1,
                0,
                None,
                1,
                vec![(0, leaf_shard_index, near_max_segments.clone())],
            ),
        ] {
            let info_bytes = intermediate_shard_block_info_bytes(&intermediate_shard_block);
            let info = OwnedIntermediateShardBlockInfo::from_buffer(info_bytes);
            assert_eq!(info.is_ok(), valid);

            let bytes = beacon_chain_body_bytes(&[intermediate_shard_block], &[]);
            let body = BeaconChainBody::try_from_bytes(bytes.as_slice());
            assert_eq!(body.is_some(), valid);
            if let Some((body, _remainder)) = body {
                assert_eq!(body.to_owned().buffer().as_slice(), bytes.as_slice());
            }

            // Intermediate shard blocks follow the number of PoT checkpoints and the zero number
            // of own segment roots
            let intermediate_shard_blocks_bytes =
                &bytes.as_slice()[size_of::<u32>() + size_of::<u8>()..];
            assert_eq!(
                IntermediateShardBlocksInfo::try_from_bytes(intermediate_shard_blocks_bytes)
                    .is_some(),
                valid
            );
        }
    }
}

#[test]
fn owned_bodies_with_local_segment_indices_near_u64_max() {
    for ((first_local_segment_index, segment_roots), valid) in segments_near_u64_max() {
        // Every index fits into `u64` here, only the index after the last root may not
        let own_segments = || {
            segment_roots
                .iter()
                .enumerate()
                .map(|(position, &segment_root)| {
                    let position = LocalSegmentIndex::from(u64::try_from(position).unwrap());
                    (first_local_segment_index + position, segment_root)
                })
        };

        let beacon_chain_body = OwnedBeaconChainBody::new(
            own_segments(),
            iter::empty::<IntermediateShardBlockInfo<'_>>(),
            &[],
        );
        let intermediate_shard_body = OwnedIntermediateShardBody::new(
            own_segments(),
            iter::empty::<LeafShardBlockInfo<'_>>(),
        );
        let leaf_shard_body =
            OwnedLeafShardBody::init(own_segments()).map(OwnedLeafShardBlockBodyBuilder::finish);

        if valid {
            let own_segments = (first_local_segment_index, segment_roots.clone());
            assert_segments_eq(
                &beacon_chain_body.unwrap().body().own_segments().unwrap(),
                &own_segments,
            );
            assert_segments_eq(
                &intermediate_shard_body
                    .unwrap()
                    .body()
                    .own_segments()
                    .unwrap(),
                &own_segments,
            );
            assert_segments_eq(
                &leaf_shard_body.unwrap().body().own_segments().unwrap(),
                &own_segments,
            );
        } else {
            let Err(OwnedBeaconChainBodyError::OwnSegmentIndexOverflow {
                first_local_segment_index: index,
            }) = beacon_chain_body
            else {
                panic!("Unexpected beacon chain body {beacon_chain_body:?}");
            };
            assert_eq!(index, first_local_segment_index);
            let Err(OwnedIntermediateShardBodyError::OwnSegmentIndexOverflow {
                first_local_segment_index: index,
            }) = intermediate_shard_body
            else {
                panic!("Unexpected intermediate shard body {intermediate_shard_body:?}");
            };
            assert_eq!(index, first_local_segment_index);
            let Err(OwnedLeafShardBodyError::OwnSegmentIndexOverflow {
                first_local_segment_index: index,
            }) = leaf_shard_body
            else {
                panic!("Unexpected leaf shard body {leaf_shard_body:?}");
            };
            assert_eq!(index, first_local_segment_index);
        }
    }
}

/// Builders only store the first local segment index, so the others must follow it one by one
#[test]
fn owned_bodies_with_non_consecutive_local_segment_indices() {
    let (_first_local_segment_index, segment_roots) = segments(0, 3);
    for (local_segment_indices, inconsistency) in [
        (&[5, 6, 7][..], None),
        (&[5, 9], Some((5, 9))),
        (&[5, 6, 8], Some((6, 8))),
        (&[5, 5], Some((5, 5))),
        (&[5, 4], Some((5, 4))),
    ] {
        let own_segments = || {
            local_segment_indices.iter().zip(&segment_roots).map(
                |(&local_segment_index, &segment_root)| {
                    (LocalSegmentIndex::from(local_segment_index), segment_root)
                },
            )
        };

        let beacon_chain_body = OwnedBeaconChainBody::new(
            own_segments(),
            iter::empty::<IntermediateShardBlockInfo<'_>>(),
            &[],
        );
        let intermediate_shard_body = OwnedIntermediateShardBody::new(
            own_segments(),
            iter::empty::<LeafShardBlockInfo<'_>>(),
        );
        let leaf_shard_body =
            OwnedLeafShardBody::init(own_segments()).map(OwnedLeafShardBlockBodyBuilder::finish);

        let Some((previous, unexpected)) = inconsistency else {
            assert!(beacon_chain_body.is_ok());
            assert!(intermediate_shard_body.is_ok());
            assert!(leaf_shard_body.is_ok());
            continue;
        };
        let previous = LocalSegmentIndex::from(previous);
        let unexpected = LocalSegmentIndex::from(unexpected);
        let Err(OwnedBeaconChainBodyError::NonConsecutiveOwnSegmentIndices {
            previous_local_segment_index,
            local_segment_index,
        }) = beacon_chain_body
        else {
            panic!("Unexpected beacon chain body {beacon_chain_body:?}");
        };
        assert_eq!(
            (previous_local_segment_index, local_segment_index),
            (previous, unexpected)
        );
        let Err(OwnedIntermediateShardBodyError::NonConsecutiveOwnSegmentIndices {
            previous_local_segment_index,
            local_segment_index,
        }) = intermediate_shard_body
        else {
            panic!("Unexpected intermediate shard body {intermediate_shard_body:?}");
        };
        assert_eq!(
            (previous_local_segment_index, local_segment_index),
            (previous, unexpected)
        );
        let Err(OwnedLeafShardBodyError::NonConsecutiveOwnSegmentIndices {
            previous_local_segment_index,
            local_segment_index,
        }) = leaf_shard_body
        else {
            panic!("Unexpected leaf shard body {leaf_shard_body:?}");
        };
        assert_eq!(
            (previous_local_segment_index, local_segment_index),
            (previous, unexpected)
        );
    }
}

/// `to_owned()` of a parsed body copies the bytes it was parsed from, which are the bytes the
/// builder wrote
fn check_to_owned_returns_the_same_bytes<Body>(body: &Body)
where
    Body: GenericOwnedBlockBody,
{
    let bytes = body.buffer().as_slice();
    assert!(
        GenericBlockBody::to_owned(*body.body()).buffer().as_slice() == bytes,
        "Body in an owned buffer"
    );

    // Other bytes after the body don't belong to it
    let extra_bytes = [1; 16];
    let bytes_with_extra_bytes =
        SharedAlignedBuffer::<Align16>::from_bytes(&[bytes, &extra_bytes].concat());
    let (parsed_body, remainder) =
        BlockBody::try_from_bytes(bytes_with_extra_bytes.as_slice(), Body::SHARD_KIND).unwrap();
    assert_eq!(remainder, extra_bytes);
    assert!(
        parsed_body.to_owned().buffer().as_slice() == bytes,
        "Body followed by other bytes"
    );
}

#[test]
fn to_owned_of_bodies_returns_the_bytes_written_by_builders() {
    let own_segments = segments(10, 2);
    let own_segments = || {
        let (first_local_segment_index, segment_roots) = &own_segments;
        segment_roots
            .iter()
            .enumerate()
            .map(|(position, &segment_root)| {
                let position = LocalSegmentIndex::from(u64::try_from(position).unwrap());
                (*first_local_segment_index + position, segment_root)
            })
    };
    let beacon_chain_body_bytes = beacon_chain_body_bytes(
        &[
            TestIntermediateShardBlock::new(1, 0, 1, 2, &[(1, 1 | (1 << 10), 1)]),
            TestIntermediateShardBlock::new(2, 0, 0, 0, &[]),
        ],
        &[],
    );
    let (beacon_chain_body, _remainder) =
        BeaconChainBody::try_from_bytes(beacon_chain_body_bytes.as_slice()).unwrap();
    let intermediate_shard_body_bytes = intermediate_shard_body_bytes(
        None,
        &[
            TestLeafShardBlock::new(1 | (1 << 10), 0, 1),
            TestLeafShardBlock::new(1 | (2 << 10), 0, 0),
        ],
    );
    let (intermediate_shard_body, _remainder) =
        IntermediateShardBody::try_from_bytes(intermediate_shard_body_bytes.as_slice()).unwrap();
    // Seals of all lengths up to 16 bytes give transactions with all amounts of padding after them
    let transactions = (0..=16)
        .map(|seal_len| {
            OwnedTransaction::from_parts(&transaction_header(), &[], &[], &[1], &vec![2; seal_len])
                .unwrap()
        })
        .collect::<Vec<_>>();

    for with_own_segments in [false, true] {
        let own_segments = || own_segments().take(if with_own_segments { 2 } else { 0 });

        for (intermediate_shard_blocks, pot_checkpoints) in [
            (None, &[][..]),
            (None, &[PotCheckpoints::default(); 2][..]),
            (Some(beacon_chain_body.intermediate_shard_blocks()), &[][..]),
        ] {
            let body = if let Some(intermediate_shard_blocks) = intermediate_shard_blocks {
                OwnedBeaconChainBody::new(
                    own_segments(),
                    intermediate_shard_blocks.iter(),
                    pot_checkpoints,
                )
            } else {
                OwnedBeaconChainBody::new(
                    own_segments(),
                    iter::empty::<IntermediateShardBlockInfo<'_>>(),
                    pot_checkpoints,
                )
            }
            .unwrap();
            check_to_owned_returns_the_same_bytes(&body);
        }

        let body = OwnedIntermediateShardBody::new(
            own_segments(),
            iter::empty::<LeafShardBlockInfo<'_>>(),
        )
        .unwrap();
        check_to_owned_returns_the_same_bytes(&body);
        let body = OwnedIntermediateShardBody::new(
            own_segments(),
            intermediate_shard_body.leaf_shard_blocks().iter(),
        )
        .unwrap();
        check_to_owned_returns_the_same_bytes(&body);

        let body = OwnedLeafShardBody::init(own_segments()).unwrap().finish();
        check_to_owned_returns_the_same_bytes(&body);
        let mut builder = OwnedLeafShardBody::init(own_segments()).unwrap();
        for transaction in &transactions {
            builder.add_transaction(transaction).unwrap();
        }
        let body = builder.finish();
        check_to_owned_returns_the_same_bytes(&body);

        // Builders write transactions of a parsed body the same way
        let mut builder = OwnedLeafShardBody::init(own_segments()).unwrap();
        for transaction in body.body().transactions().iter() {
            builder.add_transaction(transaction).unwrap();
        }
        assert!(
            builder.finish().buffer().as_slice() == body.buffer().as_slice(),
            "Body with transactions of a parsed body"
        );
    }
}
