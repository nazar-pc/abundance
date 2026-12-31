use crate::BlockBuilderError;
use crate::shared::create_header_prefix;
use ab_core_primitives::block::header::BlockHeaderPrefix;
use ab_core_primitives::block::{BlockNumber, BlockRoot, BlockTimestamp};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::shard::ShardIndex;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use core::assert_matches;

fn parent_header_prefix(timestamp: BlockTimestamp) -> BlockHeaderPrefix {
    BlockHeaderPrefix {
        number: BlockNumber::from(10),
        shard_index: ShardIndex::new(1).unwrap(),
        padding_0: [0; _],
        timestamp,
        parent_root: BlockRoot::default(),
        mmr_root: Blake3Hash::default(),
    }
}

#[test]
fn header_prefix_continues_parent() {
    let parent_block_root = BlockRoot::new(Blake3Hash::new([1; _]));
    let mut mmr_with_parent_block = BlockMerkleMountainRange::default();
    assert!(mmr_with_parent_block.add_leaf(&parent_block_root));

    // Parent timestamp far in the future, so it determines the timestamp
    let parent_timestamp = BlockTimestamp::from_millis(u64::MAX - 1);
    assert_eq!(
        create_header_prefix(
            &parent_header_prefix(parent_timestamp),
            &parent_block_root,
            &mmr_with_parent_block,
        )
        .unwrap(),
        BlockHeaderPrefix {
            number: BlockNumber::from(11),
            shard_index: ShardIndex::new(1).unwrap(),
            padding_0: [0; _],
            timestamp: BlockTimestamp::from_millis(u64::MAX),
            parent_root: parent_block_root,
            mmr_root: Blake3Hash::new(mmr_with_parent_block.root().unwrap()),
        }
    );
}

#[test]
fn invalid_parent_mmr() {
    assert_matches!(
        create_header_prefix(
            &parent_header_prefix(BlockTimestamp::default()),
            &BlockRoot::default(),
            &BlockMerkleMountainRange::default(),
        ),
        Err(BlockBuilderError::InvalidParentMmr)
    );
}
