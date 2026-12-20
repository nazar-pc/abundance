//! Segment archiving task.
//!
//! Implements the archiving process that converts blockchain history (blocks) into archived history
//! (segments). Only segment headers are produced here, pieces of segments are derived separately
//! once a super segment includes them, see [`recreate_segment()`](crate::recreate::recreate_segment).
//!
//! The main entry point here is [`create_segment_archiver_task`] that will create a task, which
//! while driven will perform the archiving itself.
//!
//! Archiving itself will also wait for acknowledgement by various subscribers before proceeding,
//! which includes farmer subscription, in case of reference implementation via RPC.
//!
//! All segment headers of the archived segments are available to other parts of the protocol that
//! need to know what the correct archival history of the blockchain looks like through
//! [`ChainInfo`]. For example, it is used during node sync and farmer plotting to verify pieces of
//! archival history received from other network participants. Future segment header might also be
//! already known in the case of Snap sync.

#[cfg(test)]
mod tests;

use ab_archiving::archiver::{
    ArchiveBlockError, ArchiveBlockOutcome, Archiver, ArchiverInstantiationError,
};
use ab_client_api::{ChainInfo, ChainInfoWrite, PersistSegmentHeadersError, ReadBlockError};
use ab_client_consensus_common::{BlockImportingNotification, ConsensusConstants};
use ab_core_primitives::block::body::owned::GenericOwnedBlockBody;
use ab_core_primitives::block::header::GenericBlockHeader;
use ab_core_primitives::block::header::owned::GenericOwnedBlockHeader;
use ab_core_primitives::block::owned::GenericOwnedBlock;
use ab_core_primitives::block::{BlockNumber, BlockRoot};
use ab_core_primitives::segments::{LocalSegmentIndex, SegmentHeader};
use ab_erasure_coding::ErasureCoding;
use bytesize::ByteSize;
use futures::channel::mpsc;
use futures::prelude::*;
use std::time::Duration;
use tracing::{debug, info, trace, warn};

/// Do not wait for acknowledgements beyond this time limit
const ACKNOWLEDGEMENT_TIMEOUT: Duration = Duration::from_mins(2);

/// Notification with a new archived segment that was just archived.
///
/// Pieces of the segment are not complete until it is confirmed by the beacon chain, they are
/// derived later when needed.
#[derive(Debug)]
pub struct ArchivedSegmentNotification {
    /// Header of the archived segment
    pub segment_header: SegmentHeader,
    /// Sender that signified the fact of receiving an archived segment by farmer.
    ///
    /// This must be used to send a message, or else the block import pipeline will get stuck.
    pub acknowledgement_sender: mpsc::Sender<()>,
}

async fn find_last_archived_block<Block, CI>(
    chain_info: &CI,
    best_block_number_to_archive: BlockNumber,
    best_block_root: &BlockRoot,
) -> Option<(SegmentHeader, Block)>
where
    Block: GenericOwnedBlock,
    CI: ChainInfo<Block>,
{
    let max_local_segment_index = chain_info.last_segment_header()?.index.as_inner();

    for segment_header in (LocalSegmentIndex::ZERO..=max_local_segment_index)
        .rev()
        .filter_map(|segment_index| chain_info.get_segment_header(segment_index))
    {
        let last_archived_block_number = segment_header.last_archived_block.number();

        if last_archived_block_number > best_block_number_to_archive {
            // Last archived block in segment header is too high for the current state of the chain
            // (segment headers store may know about more blocks in existence than is currently
            // imported)
            continue;
        }

        let Some(last_archived_block_header) =
            chain_info.ancestor_header(last_archived_block_number, best_block_root)
        else {
            // This block number is not in our chain yet (segment headers store may know about more
            // blocks in existence than is currently imported)
            continue;
        };

        let last_archived_block_root = &*last_archived_block_header.root();

        let Ok(last_archived_block) = chain_info.block(last_archived_block_root).await else {
            // Block might have been pruned between ancestor search and disk read
            continue;
        };

        return Some((segment_header, last_archived_block));
    }

    None
}

/// Segment archiver task error
#[derive(Debug, thiserror::Error)]
pub enum SegmentArchiverTaskError {
    /// Archiver instantiation error
    #[error("Archiver instantiation error: {error}")]
    Instantiation {
        /// Low-level error
        #[from]
        error: ArchiverInstantiationError,
    },
    /// Failed to persist a new segment header
    #[error("Failed to persist a new segment header: {error}")]
    PersistSegmentHeaders {
        /// Low-level error
        #[from]
        error: PersistSegmentHeadersError,
    },
    /// Block that must be archived is missing in the chain
    #[error("Block {block_number} that must be archived is missing in the chain")]
    BlockMissing {
        /// Block number
        block_number: BlockNumber,
    },
    /// Failed to read a block that must be archived
    #[error("Failed to read block {block_number} that must be archived: {error}")]
    ReadBlock {
        /// Block number
        block_number: BlockNumber,
        /// Low-level error
        error: ReadBlockError,
    },
    /// Failed to archive a block
    #[error("Failed to archive block {block_number}: {error}")]
    ArchiveBlock {
        /// Block number
        block_number: BlockNumber,
        /// Low-level error
        error: ArchiveBlockError,
    },
    /// Attempt to switch to a different fork beyond archiving depth
    #[error(
        "Attempt to switch to a different fork beyond archiving depth: parent block root \
        {parent_block_root}, best archived block root {best_archived_block_root}"
    )]
    ArchivingReorg {
        /// Parent block root
        parent_block_root: BlockRoot,
        /// Best archived block root
        best_archived_block_root: BlockRoot,
    },
    /// Re-initialization left a gap before the block to archive
    #[error(
        "Re-initialization left a gap before the block to archive (best archived block number \
        {best_archived_block_number}, block number to archive {block_number_to_archive}, block \
        about to be imported {importing_block_number})"
    )]
    BlockGap {
        /// Best archived block number
        best_archived_block_number: BlockNumber,
        /// Block number to archive
        block_number_to_archive: BlockNumber,
        /// Importing block number
        importing_block_number: BlockNumber,
    },
}

/// Add `block` with `block_number` to `archiver`
fn add_block<Block>(
    archiver: &mut Archiver,
    block: &Block,
    block_number: BlockNumber,
) -> Result<ArchiveBlockOutcome, SegmentArchiverTaskError>
where
    Block: GenericOwnedBlock,
{
    let header = block.header().buffer().clone();
    let body = block.body().buffer().clone();
    debug!(
        %block_number,
        size = %ByteSize::b(u64::from(header.len()) + u64::from(body.len())).display().iec(),
        "Adding block to archiver"
    );

    archiver
        .add_block(header, body, Vec::new())
        .map_err(|error| SegmentArchiverTaskError::ArchiveBlock {
            block_number,
            error,
        })
}

struct InitializedArchiver {
    archiver: Archiver,
    best_archived_block: (BlockRoot, BlockNumber),
}

async fn initialize_archiver<Block, CI>(
    chain_info: &CI,
    block_confirmation_depth: BlockNumber,
    erasure_coding: ErasureCoding,
) -> Result<InitializedArchiver, SegmentArchiverTaskError>
where
    Block: GenericOwnedBlock,
    CI: ChainInfoWrite<Block>,
{
    let best_block_header = chain_info.best_header();
    let best_block_root = *best_block_header.root();
    let best_block_number: BlockNumber = best_block_header.header().prefix.number;

    let mut best_block_to_archive = best_block_number.saturating_sub(block_confirmation_depth);

    if (best_block_to_archive..best_block_number).any(|block_number| {
        chain_info
            .ancestor_header(block_number, &best_block_root)
            .is_none()
    }) {
        // If there are blocks missing headers between best block to archive and best block of the
        // blockchain it means newer block was inserted by Snap sync and as such is by definition
        // valid, so we can simply assume that is our best block to archive instead
        best_block_to_archive = best_block_number;
    }

    let maybe_last_archived_block =
        find_last_archived_block(chain_info, best_block_to_archive, &best_block_root).await;

    let have_last_segment_header = maybe_last_archived_block.is_some();
    let mut best_archived_block = None::<(BlockRoot, BlockNumber)>;

    let mut archiver =
        if let Some((last_segment_header, last_archived_block)) = maybe_last_archived_block {
            // Continuing from existing initial state
            let last_archived_block_number = last_segment_header.last_archived_block.number;
            info!(
                %last_archived_block_number,
                "Resuming archiver from last archived block",
            );

            let last_archived_block_header = last_archived_block.header().header();
            // Set initial value, this is needed in case only genesis block was archived and there
            // is nothing else available
            best_archived_block.replace((
                *last_archived_block_header.root(),
                last_archived_block_header.prefix.number,
            ));

            let (archiver, outcome) = Archiver::with_initial_state(
                best_block_header.header().prefix.shard_index,
                erasure_coding,
                last_segment_header,
                last_archived_block.header().buffer().clone(),
                last_archived_block.body().buffer().clone(),
                Vec::new(),
            )?;

            // The rest of the last archived block completes segments if the node stopped before
            // persisting all segments of that block
            if !outcome.segment_headers.is_empty() {
                chain_info
                    .persist_segment_headers(outcome.segment_headers)
                    .await?;
            }

            archiver
        } else {
            info!("Starting archiving from genesis");

            Archiver::new(
                best_block_header.header().prefix.shard_index,
                erasure_coding,
            )
        };

    // Process blocks since last fully archived block up to
    // `best_block_number - block_confirmation_depth`
    {
        let blocks_to_archive_from = archiver
            .last_archived_block_number()
            .map_or_default(|n| n + BlockNumber::ONE);
        let blocks_to_archive_to = best_block_number
            .checked_sub(block_confirmation_depth)
            .filter(|&blocks_to_archive_to| blocks_to_archive_to >= blocks_to_archive_from)
            .or({
                if have_last_segment_header {
                    None
                } else {
                    // If not continuation, archive genesis block
                    Some(BlockNumber::ZERO)
                }
            });

        if let Some(blocks_to_archive_to) = blocks_to_archive_to {
            info!(
                "Archiving already produced blocks {}..={}",
                blocks_to_archive_from, blocks_to_archive_to,
            );

            for block_number_to_archive in blocks_to_archive_from..=blocks_to_archive_to {
                // Blocks are missing if segment headers don't match the chain, for example when
                // Snap sync didn't store them first (see `create_segment_archiver_task()`)
                let header = chain_info
                    .ancestor_header(block_number_to_archive, &best_block_root)
                    .ok_or(SegmentArchiverTaskError::BlockMissing {
                        block_number: block_number_to_archive,
                    })?;

                let block = chain_info.block(&header.root()).await.map_err(|error| {
                    SegmentArchiverTaskError::ReadBlock {
                        block_number: block_number_to_archive,
                        error,
                    }
                })?;

                let block_outcome = add_block(&mut archiver, &block, block_number_to_archive)?;
                if !block_outcome.segment_headers.is_empty() {
                    chain_info
                        .persist_segment_headers(block_outcome.segment_headers)
                        .await?;
                }

                if block_number_to_archive == blocks_to_archive_to {
                    best_archived_block.replace((*header.root(), block_number_to_archive));
                }
            }
        }
    }

    Ok(InitializedArchiver {
        archiver,
        best_archived_block: best_archived_block
            .expect("Must always set if there is no logical error; qed"),
    })
}

// TODO: Public API for re-archiving of blocks with ability to produce object mappings
/// Create a segment archiver task.
///
/// Archiver task will listen for importing blocks and archive confirmed blocks, producing segment
/// headers. It produces local segments initially, which after confirmation by the beacon chain are
/// given a global segment index and a segment proof that pieces derived from them include.
///
/// NOTE: Archiver is doing blocking operations and must run in a dedicated task.
///
/// Archiver is only able to move forward and doesn't support reorgs. Upon restart, it will check
/// segments in [`ChainInfo`] and chain history to reconstruct the "current" state it was in before
/// the last shutdown and continue incrementally archiving blockchain history from there.
///
/// Archiving is triggered by block importing notification (`block_importing_notification_receiver`)
/// and tries to archive the block that the block being imported confirms (see
/// [`ConsensusConstants::block_confirmation_depth`]). Block importing will then wait for archiver
/// to acknowledge processing, which is necessary for ensuring that when a child of the block being
/// imported is imported, the newly archived segment is already available deterministically.
///
/// Once a new segment is archived, a notification (`archived_segment_notification_sender`) will be
/// sent and archiver will be paused until all receivers have provided an acknowledgement for it (or
/// a very generous timeout has passed). After a restart, a segment that was already announced can
/// be announced again: blocks that the database didn't write to disk yet (above its
/// `soft_confirmation_depth`) are lost and imported again, and the blocks they confirm are archived
/// again.
///
/// Snap sync must store all known segment headers before any block is imported, and a block that it
/// inserts directly, without its ancestors, must be the last archived block of one of those
/// segments. Re-initialization then resumes archiving from the latest of those segments whose last
/// archived block is in the chain.
pub async fn create_segment_archiver_task<Block, CI>(
    chain_info: CI,
    mut block_importing_notification_receiver: mpsc::Receiver<BlockImportingNotification>,
    mut archived_segment_notification_sender: mpsc::Sender<ArchivedSegmentNotification>,
    consensus_constants: ConsensusConstants,
    erasure_coding: ErasureCoding,
) -> Result<
    impl Future<Output = Result<(), SegmentArchiverTaskError>> + Send + 'static,
    SegmentArchiverTaskError,
>
where
    Block: GenericOwnedBlock,
    CI: ChainInfoWrite<Block> + 'static,
{
    let maybe_archiver = if chain_info.last_segment_header().is_none() {
        let initialize_archiver_fut = initialize_archiver(
            &chain_info,
            consensus_constants.block_confirmation_depth,
            erasure_coding.clone(),
        );
        Some(initialize_archiver_fut.await?)
    } else {
        None
    };

    Ok(async move {
        let archiver = if let Some(archiver) = maybe_archiver {
            archiver
        } else {
            let initialize_archiver_fut = initialize_archiver(
                &chain_info,
                consensus_constants.block_confirmation_depth,
                erasure_coding.clone(),
            );
            initialize_archiver_fut.await?
        };

        let InitializedArchiver {
            mut archiver,
            best_archived_block,
        } = archiver;
        let (mut best_archived_block_root, mut best_archived_block_number) = best_archived_block;

        while let Some(block_importing_notification) =
            block_importing_notification_receiver.next().await
        {
            let importing_block_number = block_importing_notification.block_number;
            let Some(block_number_to_archive) =
                importing_block_number.checked_sub(consensus_constants.block_confirmation_depth)
            else {
                // Too early to archive blocks
                continue;
            };

            // There is no segment header yet when the genesis block doesn't fill a segment, which
            // is the case on intermediate and leaf shards
            let maybe_last_archived_block_number = chain_info
                .last_segment_header()
                .map(|last_segment_header| last_segment_header.last_archived_block.number());
            trace!(
                %importing_block_number,
                %block_number_to_archive,
                %best_archived_block_number,
                last_archived_block_number = ?maybe_last_archived_block_number,
                "Checking if block needs to be skipped"
            );

            // Skip archived blocks
            let skip_last_archived_blocks =
                maybe_last_archived_block_number.is_some_and(|last_archived_block_number| {
                    last_archived_block_number > block_number_to_archive
                });
            if best_archived_block_number >= block_number_to_archive || skip_last_archived_blocks {
                // This block was already archived, skip
                debug!(
                    %importing_block_number,
                    %block_number_to_archive,
                    %best_archived_block_number,
                    last_archived_block_number = ?maybe_last_archived_block_number,
                    "Skipping already archived block",
                );
                continue;
            }

            let best_block_root = chain_info.best_root();

            // The best archived block is behind the block to archive when Snap sync inserted a
            // block directly, or when blocks below the last archived block of the last stored
            // segment were skipped above (after a restart that lost blocks, for example).
            // Re-initialize the archiver from stored segments and the chain (see
            // `create_segment_archiver_task()`).
            if best_archived_block_number + BlockNumber::ONE != block_number_to_archive {
                let initialize_archiver_fut = initialize_archiver(
                    &chain_info,
                    consensus_constants.block_confirmation_depth,
                    erasure_coding.clone(),
                );
                InitializedArchiver {
                    archiver,
                    best_archived_block: (best_archived_block_root, best_archived_block_number),
                } = initialize_archiver_fut.await?;

                if best_archived_block_number + BlockNumber::ONE == block_number_to_archive {
                    // As expected, can archive this block
                } else if best_archived_block_number >= block_number_to_archive {
                    // This block was already archived, skip
                    continue;
                } else {
                    // Re-initialization leaves the best archived block at
                    // `best_block_number - block_confirmation_depth` or higher, and the best block
                    // it reads is the parent of the block being imported, so there can't be a gap
                    // here unless there is a logic error elsewhere. A block that Snap sync inserts
                    // directly is found archived, since its segment header is stored first.
                    return Err(SegmentArchiverTaskError::BlockGap {
                        best_archived_block_number,
                        block_number_to_archive,
                        importing_block_number,
                    });
                }
            }

            (best_archived_block_root, best_archived_block_number) = archive_block(
                &mut archiver,
                &chain_info,
                &mut archived_segment_notification_sender,
                best_archived_block_root,
                block_number_to_archive,
                &best_block_root,
            )
            .await?;
        }

        Ok(())
    })
}

/// Tries to archive `block_number` and returns new (or old if not changed) best archived block
async fn archive_block<Block, CI>(
    archiver: &mut Archiver,
    chain_info: &CI,
    archived_segment_notification_sender: &mut mpsc::Sender<ArchivedSegmentNotification>,
    best_archived_block_root: BlockRoot,
    block_number_to_archive: BlockNumber,
    best_block_root: &BlockRoot,
) -> Result<(BlockRoot, BlockNumber), SegmentArchiverTaskError>
where
    Block: GenericOwnedBlock,
    CI: ChainInfoWrite<Block>,
{
    let header = chain_info
        .ancestor_header(block_number_to_archive, best_block_root)
        .ok_or(SegmentArchiverTaskError::BlockMissing {
            block_number: block_number_to_archive,
        })?;

    let parent_block_root = header.header().prefix.parent_root;
    if parent_block_root != best_archived_block_root {
        return Err(SegmentArchiverTaskError::ArchivingReorg {
            parent_block_root,
            best_archived_block_root,
        });
    }

    let block_root_to_archive = *header.root();

    let block = chain_info
        .block(&block_root_to_archive)
        .await
        .map_err(|error| SegmentArchiverTaskError::ReadBlock {
            block_number: block_number_to_archive,
            error,
        })?;

    debug!("Archiving block {block_number_to_archive} ({block_root_to_archive})");

    let block_outcome = add_block(archiver, &block, block_number_to_archive)?;
    for segment_header in block_outcome.segment_headers {
        chain_info
            .persist_segment_headers(vec![segment_header])
            .await?;

        send_archived_segment_notification(archived_segment_notification_sender, segment_header)
            .await;
    }

    Ok((block_root_to_archive, block_number_to_archive))
}

async fn send_archived_segment_notification(
    archived_segment_notification_sender: &mut mpsc::Sender<ArchivedSegmentNotification>,
    segment_header: SegmentHeader,
) {
    let segment_index = segment_header.index;
    let (acknowledgement_sender, mut acknowledgement_receiver) = mpsc::channel(1);
    let archived_segment_notification = ArchivedSegmentNotification {
        segment_header,
        acknowledgement_sender,
    };

    if let Err(error) = archived_segment_notification_sender
        .send(archived_segment_notification)
        .await
    {
        warn!(
            %error,
            "Failed to send archived segment notification"
        );
    }

    let wait_fut = async {
        while acknowledgement_receiver.next().await.is_some() {
            debug!(
                "Archived segment notification acknowledged: {}",
                segment_index
            );
        }
    };

    if tokio::time::timeout(ACKNOWLEDGEMENT_TIMEOUT, wait_fut)
        .await
        .is_err()
    {
        warn!(
            "Archived segment notification was not acknowledged and reached timeout, continue \
            regardless"
        );
    }
}
