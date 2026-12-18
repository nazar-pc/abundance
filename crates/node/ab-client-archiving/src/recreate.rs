//! Segment re-creation

use ab_archiving::archiver::{DeriveBlockError, DeriveProgress, DerivedSegment, SegmentDeriver};
use ab_client_api::{ChainInfo, ReadBlockError};
use ab_core_primitives::block::body::owned::GenericOwnedBlockBody;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::{GenericOwnedBlock, OwnedBeaconChainBlock};
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::pieces::SegmentProof;
use ab_core_primitives::segments::SegmentHeader;
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use tokio::task::{JoinError, spawn_blocking};

/// Re-create the genesis segment on demand.
///
/// This is a bit of a hack and is useful for deriving of the genesis beacon chain segment that is a
/// special case since we don't have enough data in the blockchain history itself during genesis to
/// do the archiving.
pub fn recreate_genesis_segment(
    owned_genesis_block: &OwnedBeaconChainBlock,
    erasure_coding: ErasureCoding,
) -> DerivedSegment {
    // Since there is a single segment in the genesis super segment, the segment proof is empty
    let progress = SegmentDeriver::new(
        ShardIndex::BEACON_CHAIN,
        erasure_coding,
        SegmentProof::default(),
    )
    .add_block(
        owned_genesis_block.header.buffer().clone(),
        owned_genesis_block.body.buffer().clone(),
    )
    .expect("Genesis block is smaller than `u32::MAX` bytes; qed");

    let DeriveProgress::Complete(derived_segment) = progress else {
        unreachable!("Beacon chain genesis block is padded to complete the first segment; qed");
    };

    derived_segment
}

/// Error for [`recreate_segment()`]
#[derive(Debug, thiserror::Error)]
pub enum RecreateSegmentError {
    /// Read block error
    #[error("Read block error: {0}")]
    ReadBlockError(#[from] ReadBlockError),
    /// Failed to derive a segment from a block
    #[error("Failed to derive a segment from block {block_number}: {error}")]
    DeriveBlock {
        /// Block number
        block_number: BlockNumber,
        /// Low-level error
        error: DeriveBlockError,
    },
    /// Blocking task join error
    #[error("Blocking task join error: {0}")]
    BlockingTaskJoinError(#[from] JoinError),
}

/// Re-create a segment on demand.
///
/// `last_segment_header` corresponds to the last segment before the segment being re-created and
/// indicates where segment archiving should start. `segment_proof` is the proof of the segment in
/// its super segment, which is written into all pieces.
///
/// Returns `Ok(None)` if one of the segment blocks is already pruned.
pub async fn recreate_segment<Block, CI>(
    last_segment_header: Option<SegmentHeader>,
    chain_info: &CI,
    erasure_coding: ErasureCoding,
    segment_proof: SegmentProof,
) -> Result<Option<DerivedSegment>, RecreateSegmentError>
where
    Block: GenericOwnedBlock,
    CI: ChainInfo<Block>,
{
    let best_header = chain_info.best_header();
    let best_block_root = *best_header.root();
    let shard_index = best_header.header().prefix.shard_index;

    let (mut segment_deriver, start_block_number) = match last_segment_header {
        Some(last_segment_header) => {
            let last_archived_block = last_segment_header.last_archived_block;
            let segment_deriver = SegmentDeriver::with_parent(
                shard_index,
                erasure_coding,
                last_segment_header,
                segment_proof,
            );
            // The segment starts with the rest of the last archived block of the parent segment if
            // it was partially archived
            let start_block_number = if last_archived_block.partial_archived().is_some() {
                last_archived_block.number()
            } else {
                last_archived_block
                    .number()
                    .saturating_add(BlockNumber::ONE)
            };

            (segment_deriver, start_block_number)
        }
        None => (
            SegmentDeriver::new(shard_index, erasure_coding, segment_proof),
            BlockNumber::ZERO,
        ),
    };

    for block_number in start_block_number.. {
        let Some(block) = read_block(chain_info, block_number, &best_block_root).await? else {
            return Ok(None);
        };
        let header = block.header().buffer().clone();
        let body = block.body().buffer().clone();

        let progress = spawn_blocking(move || {
            segment_deriver.add_block(header, body).map_err(|error| {
                RecreateSegmentError::DeriveBlock {
                    block_number,
                    error,
                }
            })
        })
        .await??;

        segment_deriver = match progress {
            DeriveProgress::NeedMoreBlocks(segment_deriver) => segment_deriver,
            DeriveProgress::Complete(derived_segment) => {
                return Ok(Some(derived_segment));
            }
        };
    }

    Ok(None)
}

/// Read the block with `block_number` that is an ancestor of the best block, returns `Ok(None)` if
/// there is no such block
async fn read_block<Block, CI>(
    chain_info: &CI,
    block_number: BlockNumber,
    best_block_root: &BlockRoot,
) -> Result<Option<Block>, ReadBlockError>
where
    Block: GenericOwnedBlock,
    CI: ChainInfo<Block>,
{
    let Some(block_root) = chain_info
        .ancestor_header(block_number, best_block_root)
        .map(|header| *header.root())
    else {
        return Ok(None);
    };

    chain_info.block(&block_root).await.map(Some)
}
