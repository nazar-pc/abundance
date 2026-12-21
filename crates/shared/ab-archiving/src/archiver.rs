use crate::objects::{BlockObject, GlobalObject};
use crate::{BLOCK_ITEM_OVERHEAD, BlockSizes, MIN_DATA_ITEM_SIZE, SegmentItemKind};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{
    InnerPiece, PieceHeader, PiecePosition, Record, RecordChunksRoot, RecordProof, SegmentProof,
};
use ab_core_primitives::segments::{
    ArchivedBlockProgress, ArchivedHistorySegment, LastArchivedBlock, LocalSegmentIndex,
    RecordedHistorySegment, SegmentHeader, SegmentRoot,
};
use ab_core_primitives::shard::ShardIndex;
use ab_erasure_coding::ErasureCoding;
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use ab_merkle_tree::blake3::BalancedMerkleTree;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::mem;
use core::num::NonZeroU32;
#[cfg(feature = "parallel")]
use rayon::prelude::*;

/// The outcome of adding a block to the archiver.
#[derive(Debug, Default, Clone, Eq, PartialEq)]
pub struct ArchiveBlockOutcome {
    /// Headers of new segments archived after adding the block.
    /// There can be zero or more segments created after each block.
    pub segment_headers: Vec<SegmentHeader>,

    // TODO: The API for global objects needs to change and be associated with segments rather than
    //  blocks
    /// Object mappings of block objects in bytes written into segments, including the segment that
    /// is not complete yet.
    /// There can be zero or more mappings created after each block.
    pub global_objects: Vec<GlobalObject>,
}

/// Archiver instantiation error
#[derive(Debug, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, thiserror::Error)]
pub enum ArchiverInstantiationError {
    /// Invalid last archived block, its size is the same as the block
    /// (so it should have been completely archived, not partially archived)
    #[error("Invalid last archived block, its size {0} bytes is the same as the block")]
    InvalidLastArchivedBlock(u32),
    /// Invalid block, its size is smaller than the already archived number of bytes
    #[error(
        "Invalid block, its size {block_bytes} bytes is smaller than the already archived block \
        {archived_block_bytes} bytes"
    )]
    InvalidBlockSmallSize {
        /// Full block size
        block_bytes: u32,
        /// Already archived portion of the block
        archived_block_bytes: u32,
    },
    /// Invalid block, its size is larger than [`u32::MAX`] bytes
    #[error("Invalid block, its size {block_bytes} bytes is larger than `u32::MAX`")]
    InvalidBlockLargeSize {
        /// Full block size
        block_bytes: u64,
    },
}

/// Error for [`Archiver::add_block()`]
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum ArchiveBlockError {
    /// Block is larger than [`u32::MAX`] bytes
    #[error("Block is too large: {size} bytes")]
    BlockTooLarge {
        /// Size of the header and body together
        size: u64,
    },
}

/// Outcome of [`SegmentWriter::write_block()`]
#[derive(Debug)]
struct BlockWriteOutcome<'a> {
    /// Offset in the segment of the first written byte of the block
    offset_in_segment: usize,
    /// Number of written bytes of the header followed by the body
    written_bytes: u32,
    /// The rest of the header and body that didn't fit, the segment is full in this case
    remainder: Option<(&'a [u8], &'a [u8])>,
    /// Whether there is no space left for another item
    segment_full: bool,
}

/// Segment that is being filled.
///
/// Source data is written as contiguous bytes into the beginning of the archived history segment
/// and is moved into records of source pieces once the segment is complete.
#[derive(Debug, Default)]
struct SegmentWriter {
    pieces: ArchivedHistorySegment,
    /// Offset in the source data, bytes after it are not part of the segment yet
    offset: usize,
}

impl Clone for SegmentWriter {
    #[inline]
    fn clone(&self) -> Self {
        let mut pieces = ArchivedHistorySegment::default();

        // Only source data before the offset is part of the segment
        let mut source = InnerPiece::slice_as_bytes(self.pieces.as_slice());
        let written = source
            .split_off(..self.offset)
            .expect("Offset never exceeds the segment size; qed");
        let mut target = InnerPiece::slice_as_bytes_mut(pieces.as_mut_slice());
        target
            .split_off_mut(..self.offset)
            .expect("Offset never exceeds the segment size; qed")
            .copy_from_slice(written);

        Self {
            pieces,
            offset: self.offset,
        }
    }
}

impl SegmentWriter {
    /// Number of bytes that can still be written
    #[inline(always)]
    fn remaining(&self) -> usize {
        RecordedHistorySegment::SIZE
            .checked_sub(self.offset)
            .expect("Offset never exceeds the segment size; qed")
    }

    /// Source data, which is the beginning of the archived history segment
    #[inline(always)]
    fn source_data(&mut self) -> &mut [u8] {
        let mut bytes = InnerPiece::slice_as_bytes_mut(self.pieces.as_mut_slice());
        bytes
            .split_off_mut(..RecordedHistorySegment::SIZE)
            .expect("Source records are half of the archived history segment; qed")
    }

    /// Pad the segment with zeros until the end
    #[inline]
    fn pad_to_end(&mut self) {
        let offset = self.offset;
        let mut source_data = self.source_data();
        let padding = source_data
            .split_off_mut(offset..)
            .expect("Offset never exceeds the segment size; qed");
        // Filling chunks rather than individual bytes is much faster, especially under Miri
        let (chunks, remainder) = padding.as_chunks_mut::<256>();
        chunks.fill([0; _]);
        remainder.fill(0);
        self.offset = RecordedHistorySegment::SIZE;
    }

    /// Move source data of the complete segment into records of source pieces
    #[inline]
    fn move_source_data_into_records(&mut self) {
        let bytes = InnerPiece::slice_as_bytes_mut(self.pieces.as_mut_slice());
        // Records move to higher offsets, moving the last record first never overwrites source
        // data that was not moved yet
        for record_index in (0..RecordedHistorySegment::NUM_RAW_RECORDS).rev() {
            let source_data_offset = record_index * Record::SIZE;
            let record_offset =
                record_index * size_of::<InnerPiece>() + mem::offset_of!(InnerPiece, record);
            bytes.copy_within(
                source_data_offset..source_data_offset + Record::SIZE,
                record_offset,
            );
        }
    }

    /// Write a block item with as many bytes of `header` followed by `body` as fit into the
    /// segment.
    ///
    /// The item is a block continuation if `continuation` is `true`, otherwise it is a whole block
    /// or a block start, depending on whether all bytes fit.
    #[inline]
    fn write_block<'a>(
        &mut self,
        header: &'a [u8],
        body: &'a [u8],
        continuation: bool,
    ) -> BlockWriteOutcome<'a> {
        let item_overhead = if continuation {
            // Kind and the number of block bytes
            size_of::<SegmentItemKind>() + size_of::<u32>()
        } else {
            BLOCK_ITEM_OVERHEAD
        };
        let available = self.remaining().checked_sub(item_overhead).expect(
            "Segment always has space for an item with at least one byte of a block, see \
            `MIN_DATA_ITEM_SIZE`; qed",
        );
        let (header_now, header_later) =
            header.split_at_checked(available).unwrap_or((header, &[]));
        let available = available
            .checked_sub(header_now.len())
            .expect("Not larger than the number of available bytes; qed");
        let (body_now, body_later) = body.split_at_checked(available).unwrap_or((body, &[]));
        let complete = header_later.is_empty() && body_later.is_empty();
        let written_bytes = u32::try_from(header_now.len() + body_now.len())
            .expect("Smaller than the segment; qed");

        if continuation {
            self.write_bytes(SegmentItemKind::BlockContinuation.as_bytes());
            self.write_bytes(written_bytes.as_bytes());
        } else {
            let kind = if complete {
                SegmentItemKind::Block
            } else {
                SegmentItemKind::BlockStart
            };
            let sizes = BlockSizes {
                header_size: u32::try_from(header.len())
                    .expect("Block header is a buffer whose size fits into `u32`; qed"),
                body_size: u32::try_from(body.len())
                    .expect("Block body is a buffer whose size fits into `u32`; qed"),
            };
            self.write_bytes(kind.as_bytes());
            self.write_bytes(sizes.as_bytes());
        }

        let offset_in_segment = self.offset;
        self.write_bytes(header_now);
        self.write_bytes(body_now);

        BlockWriteOutcome {
            offset_in_segment,
            written_bytes,
            remainder: (!complete).then_some((header_later, body_later)),
            segment_full: self.remaining() < MIN_DATA_ITEM_SIZE,
        }
    }

    /// Start the next segment in the same allocation, it starts with the header of the parent
    /// segment
    #[inline]
    fn start_next(&mut self, parent_segment_header: &SegmentHeader) {
        self.offset = 0;
        self.write_parent_segment_header(parent_segment_header);
    }

    /// Write the parent segment header item, which is the first item of every segment except the
    /// first one
    #[inline]
    fn write_parent_segment_header(&mut self, segment_header: &SegmentHeader) {
        self.write_bytes(SegmentItemKind::ParentSegmentHeader.as_bytes());
        self.write_bytes(segment_header.as_bytes());
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        let offset = self.offset;
        let mut free_bytes = self
            .source_data()
            .split_off_mut(offset..)
            .expect("Offset never exceeds the segment size; qed");
        free_bytes
            .split_off_mut(..bytes.len())
            .expect("Writes never exceed the segment size; qed")
            .copy_from_slice(bytes);
        self.offset = offset
            .checked_add(bytes.len())
            .expect("Writes never exceed the segment size; qed");
    }
}

/// Part of a partially archived block that was not archived yet
#[derive(Debug)]
struct PartiallyArchivedBlock<'a> {
    header: &'a [u8],
    body: &'a [u8],
    /// Number of bytes of the header followed by the body that were archived before
    archived_bytes: u32,
}

/// Block archiver.
///
/// It takes blocks confirmed at `block_confirmation_depth` and writes them into segments of
/// [`RecordedHistorySegment::SIZE`] size, which consist of source records of [`Record::SIZE`].
/// Records of a complete segment are erasure coded, and the root of the segment over them is in the
/// segment header that is returned.
///
/// Pieces of segments are not returned, they are not complete until the segment proof is known and
/// [`SegmentDeriver`] derives them when needed. The same allocation is reused for all segments,
/// block headers and bodies are copied into it. The contents of segments are described in the
/// [crate documentation](crate).
#[derive(Debug, Clone)]
pub struct Archiver {
    shard_index: ShardIndex,
    /// Segment that is being filled
    segment: SegmentWriter,
    /// Erasure coding data structure
    erasure_coding: ErasureCoding,
    /// An index of the current segment
    segment_index: LocalSegmentIndex,
    /// Hash of the segment header of the previous segment
    prev_segment_header_hash: Blake3Hash,
    /// Last archived block
    last_archived_block: Option<LastArchivedBlock>,
}

impl Archiver {
    /// Create a new instance
    pub fn new(shard_index: ShardIndex, erasure_coding: ErasureCoding) -> Self {
        Self {
            shard_index,
            segment: SegmentWriter::default(),
            erasure_coding,
            segment_index: LocalSegmentIndex::ZERO,
            prev_segment_header_hash: Blake3Hash::default(),
            last_archived_block: None,
        }
    }

    /// Create a new instance of the archiver with the initial state in case of restart.
    ///
    /// `header` and `body` are of the last archived block of `segment_header` and will be
    /// processed according to its state. Block objects are the same as in [`Self::add_block()`].
    ///
    /// The rest of a partially archived block may complete segments, which are returned alongside
    /// the archiver.
    pub fn with_initial_state(
        shard_index: ShardIndex,
        erasure_coding: ErasureCoding,
        segment_header: SegmentHeader,
        header: SharedAlignedBuffer,
        body: SharedAlignedBuffer,
        mut block_objects: Vec<BlockObject>,
    ) -> Result<(Self, ArchiveBlockOutcome), ArchiverInstantiationError> {
        let mut archiver = Self::with_parent(shard_index, erasure_coding, segment_header);

        let outcome = match Self::partially_archived_block(
            segment_header.last_archived_block,
            &header,
            &body,
        )? {
            Some(PartiallyArchivedBlock {
                header,
                body,
                archived_bytes,
            }) => {
                block_objects.retain(|block_object| block_object.offset >= archived_bytes);
                archiver.archive_block(header, body, archived_bytes, block_objects)
            }
            None => ArchiveBlockOutcome::default(),
        };

        Ok((archiver, outcome))
    }

    /// Get the last archived block if there was any
    pub fn last_archived_block_number(&self) -> Option<BlockNumber> {
        self.last_archived_block
            .map(|last_archived_block| last_archived_block.number())
    }

    /// Adds a new block, potentially producing segment headers and object mappings.
    ///
    /// Offsets of block objects are offsets in the block header followed by the block body, objects
    /// outside the block are ignored.
    pub fn add_block(
        &mut self,
        header: SharedAlignedBuffer,
        body: SharedAlignedBuffer,
        block_objects: Vec<BlockObject>,
    ) -> Result<ArchiveBlockOutcome, ArchiveBlockError> {
        self.start_new_block(&header, &body)?;

        Ok(self.archive_block(&header, &body, 0, block_objects))
    }

    /// Instance for the segment that follows `parent_segment_header`, which the segment starts with
    fn with_parent(
        shard_index: ShardIndex,
        erasure_coding: ErasureCoding,
        parent_segment_header: SegmentHeader,
    ) -> Self {
        let mut archiver = Self::new(shard_index, erasure_coding);

        archiver.segment_index = parent_segment_header.index.as_inner() + LocalSegmentIndex::ONE;
        archiver.prev_segment_header_hash = parent_segment_header.hash();
        archiver.last_archived_block = Some(parent_segment_header.last_archived_block);
        archiver
            .segment
            .write_parent_segment_header(&parent_segment_header);

        archiver
    }

    /// Part of `header` followed by `body` of `last_archived_block` that was not archived yet.
    ///
    /// Returns `None` if the block was archived completely.
    fn partially_archived_block<'a>(
        last_archived_block: LastArchivedBlock,
        mut header: &'a [u8],
        mut body: &'a [u8],
    ) -> Result<Option<PartiallyArchivedBlock<'a>>, ArchiverInstantiationError> {
        let Some(archived_bytes) = last_archived_block.partial_archived() else {
            return Ok(None);
        };
        let archived_bytes = archived_bytes.get();

        let block_bytes = block_size(header, body);
        let block_size = u32::try_from(block_bytes)
            .map_err(|_error| ArchiverInstantiationError::InvalidBlockLargeSize { block_bytes })?;
        match block_size.cmp(&archived_bytes) {
            Ordering::Less => {
                return Err(ArchiverInstantiationError::InvalidBlockSmallSize {
                    block_bytes: block_size,
                    archived_block_bytes: archived_bytes,
                });
            }
            Ordering::Equal => {
                return Err(ArchiverInstantiationError::InvalidLastArchivedBlock(
                    block_size,
                ));
            }
            Ordering::Greater => {}
        }

        let archived_bytes_usize = usize::try_from(archived_bytes)
            .expect("`u32` always fits into `usize` on supported platforms; qed");
        // Archived bytes are at the beginning of the header followed by the body
        let archived_header = header
            .split_off(..archived_bytes_usize.min(header.len()))
            .expect("Not larger than the header; qed");
        let archived_body_bytes = archived_bytes_usize
            .checked_sub(archived_header.len())
            .expect("Not larger than archived bytes; qed");
        body.split_off(..archived_body_bytes)
            .expect("Archived bytes are less than the block size, checked above; qed");

        Ok(Some(PartiallyArchivedBlock {
            header,
            body,
            archived_bytes,
        }))
    }

    /// Make the block with `header` and `body` the last archived block
    fn start_new_block(&mut self, header: &[u8], body: &[u8]) -> Result<(), ArchiveBlockError> {
        let size = block_size(header, body);
        if u32::try_from(size).is_err() {
            return Err(ArchiveBlockError::BlockTooLarge { size });
        }

        let number = self
            .last_archived_block
            .map_or(BlockNumber::ZERO, |last_archived_block| {
                last_archived_block.number() + BlockNumber::ONE
            });
        self.last_archived_block = Some(LastArchivedBlock {
            number: Unaligned::new(number),
            archived_progress: ArchivedBlockProgress::new_complete(),
        });

        Ok(())
    }

    /// Write `header` followed by `body` of the last archived block into segments, producing
    /// segments as they are filled and global objects for block objects. `archived_bytes` of the
    /// block were archived before.
    fn archive_block<'a>(
        &mut self,
        mut header: &'a [u8],
        mut body: &'a [u8],
        mut archived_bytes: u32,
        mut block_objects: Vec<BlockObject>,
    ) -> ArchiveBlockOutcome {
        let mut outcome = ArchiveBlockOutcome::default();

        loop {
            let archived_bytes_before = archived_bytes;
            let write_outcome = self.write_block(header, body, &mut archived_bytes);

            outcome.global_objects.extend(
                block_objects
                    .extract_if(.., |block_object| block_object.offset < archived_bytes)
                    .map(|block_object| {
                        let offset_in_written_bytes = block_object
                            .offset
                            .checked_sub(archived_bytes_before)
                            .expect("Objects before archived bytes were removed already; qed");
                        let offset_in_segment = write_outcome.offset_in_segment
                            + usize::try_from(offset_in_written_bytes)
                                .expect("`u32` always fits into `usize` on supported platforms; qed");
                        let piece_position = u8::try_from(offset_in_segment / Record::SIZE).expect(
                            "Objects are inside block bytes that are in the segment, whose number of \
                            records fits into `u8`; qed",
                        );
                        let offset = u32::try_from(offset_in_segment % Record::SIZE)
                            .expect("Offset within a record always fits into `u32`; qed");

                        GlobalObject {
                            hash: block_object.hash,
                            piece_position: PiecePosition::from(piece_position),
                            offset,
                        }
                    }),
            );

            if write_outcome.segment_full {
                outcome.segment_headers.push(self.produce_segment());
            }

            let Some(remainder) = write_outcome.remainder else {
                return outcome;
            };
            (header, body) = remainder;
        }
    }

    /// Write as many bytes of `header` followed by `body` of the last archived block as fit into
    /// the segment.
    ///
    /// `archived_bytes` of the block were archived before, it is updated along with the progress of
    /// the last archived block.
    ///
    /// The first segment of the beacon chain is full after the genesis block, which is followed by
    /// padding until the end of the segment if it doesn't fill the segment, such that there is
    /// something to plot when the chain starts.
    fn write_block<'a>(
        &mut self,
        header: &'a [u8],
        body: &'a [u8],
        archived_bytes: &mut u32,
    ) -> BlockWriteOutcome<'a> {
        let mut write_outcome = self.segment.write_block(header, body, *archived_bytes != 0);

        *archived_bytes = archived_bytes
            .checked_add(write_outcome.written_bytes)
            .expect("Not larger than the block size; qed");

        let last_archived_block = self
            .last_archived_block
            .as_mut()
            .expect("Block is the last archived block when it is written; qed");
        if write_outcome.remainder.is_some() {
            last_archived_block.set_partial_archived(
                NonZeroU32::new(*archived_bytes)
                    .expect("Segment always has space for at least one byte of a block; qed"),
            );
        } else {
            last_archived_block.set_complete();
        }

        write_outcome.segment_full |= self.is_beacon_chain_genesis_segment();

        write_outcome
    }

    /// Whether the segment is the first segment of the beacon chain and the genesis block is the
    /// last archived block
    fn is_beacon_chain_genesis_segment(&self) -> bool {
        self.shard_index.is_beacon_chain()
            && self.segment_index == LocalSegmentIndex::ZERO
            && self.last_archived_block.is_some_and(|last_archived_block| {
                last_archived_block.number() == BlockNumber::ZERO
            })
    }

    /// Complete the segment and start the next segment in the same allocation, returns the header
    /// of the complete segment
    fn produce_segment(&mut self) -> SegmentHeader {
        let (segment_header, _record_roots) = self.complete_segment();
        self.segment.start_next(&segment_header);

        segment_header
    }

    /// Pad the complete segment, erasure code it and produce its header, returns it along with
    /// roots of all records.
    ///
    /// Pieces of the segment have records and parity chunks roots, the rest of piece headers
    /// contains arbitrary bytes.
    fn complete_segment(
        &mut self,
    ) -> (
        SegmentHeader,
        [[u8; Blake3Hash::SIZE]; ArchivedHistorySegment::NUM_PIECES],
    ) {
        self.segment.pad_to_end();
        self.segment.move_source_data_into_records();
        let pieces = &mut self.segment.pieces;

        {
            let (source_records, parity_records) = pieces.split_records_mut();

            #[cfg(not(feature = "parallel"))]
            let extend = ErasureCoding::extend_scattered;
            #[cfg(feature = "parallel")]
            let extend = ErasureCoding::par_extend_scattered;

            extend(
                &self.erasure_coding,
                source_records.map(|record| &*record),
                parity_records,
            )
            .expect("Statically correct parameters; qed");
        }

        // Collect hashes to roots from all records
        let mut record_roots = [[0; _]; ArchivedHistorySegment::NUM_PIECES];
        {
            // Here we build a tree of record chunks, with the first half being source chunks as
            // they are originally and the second half being parity chunks. While we build tree
            // threes here (for source chunks, parity chunks and combined for the whole record), it
            // could have been a single tree, and it would end up with the same root. Building them
            // separately requires less RAM and allows capturing parity chunks root more easily.
            //
            // `parity_chunks` is only used for deriving a root and is fully overwritten by erasure
            // coding, so it is reused between pieces.
            let process_piece = |parity_chunks: &mut Record,
                                 piece: &mut InnerPiece,
                                 record_root: &mut [u8; _]| {
                self.erasure_coding
                    .extend(&piece.record, parity_chunks)
                    .expect(
                        "Erasure coding instance is deliberately configured to support this \
                            input; qed",
                    );

                let source_chunks_root = *piece.record.source_chunks_root();
                let parity_chunks_root = BalancedMerkleTree::compute_root_only((), parity_chunks);

                *record_root = BalancedMerkleTree::compute_root_only(
                    (),
                    &[source_chunks_root, parity_chunks_root],
                );

                piece.header.parity_chunks_root = RecordChunksRoot::from(parity_chunks_root);
            };

            #[cfg(not(feature = "parallel"))]
            {
                let mut parity_chunks = Record::new_boxed();
                pieces
                    .iter_mut()
                    .zip(&mut record_roots)
                    .for_each(|(piece, record_root)| {
                        process_piece(&mut parity_chunks, piece, record_root);
                    });
            }
            #[cfg(feature = "parallel")]
            pieces
                .par_iter_mut()
                .zip_eq(&mut record_roots)
                .for_each_init(Record::new_boxed, |parity_chunks, (piece, record_root)| {
                    process_piece(parity_chunks, piece, record_root);
                });
        }

        let segment_header = SegmentHeader {
            index: Unaligned::new(self.segment_index),
            root: SegmentRoot::from(BalancedMerkleTree::compute_root_only((), &record_roots)),
            prev_segment_header_hash: self.prev_segment_header_hash,
            last_archived_block: self
                .last_archived_block
                .expect("Never empty by the time segment is complete; qed"),
        };

        self.segment_index += LocalSegmentIndex::ONE;
        self.prev_segment_header_hash = segment_header.hash();

        (segment_header, record_roots)
    }
}

/// Error for [`SegmentDeriver::add_block()`]
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum DeriveBlockError {
    /// Failed to archive a new block
    #[error("Failed to archive a new block: {0}")]
    ArchiveBlock(#[from] ArchiveBlockError),
    /// Invalid rest of the partially archived last block of the parent segment
    #[error("Invalid rest of the partially archived last block of the parent segment: {0}")]
    PartiallyArchivedBlock(#[from] ArchiverInstantiationError),
}

/// Segment derived by [`SegmentDeriver`]
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct DerivedSegment {
    /// Segment header
    pub segment_header: SegmentHeader,
    /// Complete pieces of the segment
    pub pieces: ArchivedHistorySegment,
}

/// Progress of [`SegmentDeriver`]
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "Moving the deriver is negligible compared to writing a block, it is not worth an \
    allocation"
)]
pub enum DeriveProgress {
    /// The segment is not complete yet, more blocks need to be added
    NeedMoreBlocks(SegmentDeriver),
    /// The segment is complete
    Complete(DerivedSegment),
}

/// Derives complete pieces of a single segment from blocks.
///
/// Blocks are written into the segment the same way as in [`Archiver`], once the segment is
/// complete its pieces are returned with all fields of piece headers filled in. Block objects are
/// not supported, object mappings are produced by [`Archiver`].
#[derive(Debug)]
pub struct SegmentDeriver {
    archiver: Archiver,
    /// Proof of the segment in its super segment
    segment_proof: SegmentProof,
}

impl SegmentDeriver {
    /// Derive the first segment of a shard, which starts with its genesis block
    pub fn new(
        shard_index: ShardIndex,
        erasure_coding: ErasureCoding,
        segment_proof: SegmentProof,
    ) -> Self {
        Self {
            archiver: Archiver::new(shard_index, erasure_coding),
            segment_proof,
        }
    }

    /// Derive the segment that follows `parent_segment_header`.
    ///
    /// If the last archived block of the parent segment was partially archived, the segment starts
    /// with the rest of it, so that block must be the first block added with [`Self::add_block()`].
    pub fn with_parent(
        shard_index: ShardIndex,
        erasure_coding: ErasureCoding,
        parent_segment_header: SegmentHeader,
        segment_proof: SegmentProof,
    ) -> Self {
        Self {
            archiver: Archiver::with_parent(shard_index, erasure_coding, parent_segment_header),
            segment_proof,
        }
    }

    /// Add the next block of the segment
    pub fn add_block(
        mut self,
        header: SharedAlignedBuffer,
        body: SharedAlignedBuffer,
    ) -> Result<DeriveProgress, DeriveBlockError> {
        let maybe_partially_archived_block = match self.archiver.last_archived_block {
            Some(last_archived_block) => {
                Archiver::partially_archived_block(last_archived_block, &header, &body)?
            }
            None => None,
        };

        if let Some(PartiallyArchivedBlock {
            header,
            body,
            archived_bytes,
        }) = maybe_partially_archived_block
        {
            return Ok(self.derive(header, body, archived_bytes));
        }

        self.archiver.start_new_block(&header, &body)?;
        Ok(self.derive(&header, &body, 0))
    }

    /// Write `header` followed by `body` of the last archived block into the segment, deriving the
    /// segment once it is complete. `archived_bytes` of the block were archived before.
    fn derive(mut self, header: &[u8], body: &[u8], mut archived_bytes: u32) -> DeriveProgress {
        // Bytes of the block that don't fit belong to the next segment
        let write_outcome = self.archiver.write_block(header, body, &mut archived_bytes);

        if !write_outcome.segment_full {
            return DeriveProgress::NeedMoreBlocks(self);
        }

        let (segment_header, record_roots) = self.archiver.complete_segment();
        let mut pieces = self.archiver.segment.pieces;

        let segment_merkle_tree = BalancedMerkleTree::new_boxed((), &record_roots);
        pieces
            .iter_mut()
            .zip(segment_merkle_tree.all_proofs())
            .for_each(|(piece, record_proof)| {
                piece.header = PieceHeader {
                    shard_index: Unaligned::new(self.archiver.shard_index),
                    local_segment_index: segment_header.index,
                    segment_root: segment_header.root,
                    segment_proof: self.segment_proof,
                    parity_chunks_root: piece.header.parity_chunks_root,
                    record_proof: RecordProof::from(record_proof),
                };
            });

        DeriveProgress::Complete(DerivedSegment {
            segment_header,
            pieces: pieces.to_shared(),
        })
    }
}

/// Size of a block with `header` and `body`
#[inline(always)]
fn block_size(header: &[u8], body: &[u8]) -> u64 {
    let header_size = u64::try_from(header.len())
        .expect("`usize` always fits into `u64` on supported platforms; qed");
    let body_size = u64::try_from(body.len())
        .expect("`usize` always fits into `u64` on supported platforms; qed");
    header_size
        .checked_add(body_size)
        .expect("Slices are smaller than `isize::MAX` bytes; qed")
}
