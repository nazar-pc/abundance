use crate::{BlockSizes, SegmentItemKind};
use ab_aligned_buffer::{OwnedAlignedBuffer, SharedAlignedBuffer};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::pieces::Piece;
use ab_core_primitives::segments::{
    ArchivedHistorySegment, LastArchivedBlock, LocalSegmentIndex, RecordedHistorySegment,
    SegmentHeader,
};
use ab_erasure_coding::{ErasureCoding, ErasureCodingError, ShardsBitmap};
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::array;

/// Reconstructor-related instantiation error
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ReconstructorError {
    /// Error during data shards reconstruction
    #[error("Error during data shards reconstruction: {0}")]
    DataShardsReconstruction(#[from] ErasureCodingError),
    /// Not enough shards
    #[error("Not enough shards: {num_shards}")]
    NotEnoughShards { num_shards: usize },
    /// Unknown segment item kind
    #[error("Unknown segment item kind {kind}")]
    UnknownItemKind {
        /// Segment item kind
        kind: u8,
    },
    /// Segment item doesn't fit into the segment
    #[error("Segment item of kind {kind} doesn't fit into the segment")]
    TruncatedItem {
        /// Segment item kind
        kind: u8,
    },
    /// Non-zero byte in padding
    #[error("Non-zero byte in padding")]
    NonZeroPadding,
    /// Block start contains either no bytes or all bytes of the block
    #[error("Block start contains {bytes} bytes of a block of {block_size} bytes")]
    InvalidBlockStart {
        /// Number of bytes in the block start
        bytes: usize,
        /// Block size
        block_size: u64,
    },
    /// Incorrect segment order, each next segment must directly follow the previous one
    #[error(
        "Incorrect segment order, expected index {expected_segment_index}, actual \
        {actual_segment_index}"
    )]
    IncorrectSegmentOrder {
        expected_segment_index: LocalSegmentIndex,
        actual_segment_index: LocalSegmentIndex,
    },
    /// Parent segment header is not the first item of the segment
    #[error("Parent segment header is not the first item of the segment")]
    UnexpectedParentSegmentHeader,
    /// Block that started in a previous segment doesn't continue
    #[error("Block that started in a previous segment doesn't continue")]
    MissingBlockContinuation,
    /// Block continuation is larger than the rest of the block
    #[error("Block continuation of {bytes} bytes is larger than the rest of the block")]
    BlockContinuationTooLarge {
        /// Number of bytes in the block continuation
        bytes: usize,
    },
    /// Failed to allocate memory for a block that continues in the following segments
    #[error(
        "Failed to allocate memory for a block with header of {header_size} bytes and body of \
        {body_size} bytes"
    )]
    BlockAllocation {
        /// Size of the block header
        header_size: u32,
        /// Size of the block body
        body_size: u32,
    },
    /// Segment index overflow, no segment can follow the segment with the maximum index
    #[error("Segment index overflow, no segment can follow the segment with the maximum index")]
    SegmentIndexOverflow,
    /// Block number overflow
    #[error("Block number overflow")]
    BlockNumberOverflow,
    /// Block is larger than the max block size
    #[error("Block is too large: {block_size} bytes, max block size is {max_block_size} bytes")]
    BlockTooLarge {
        /// Size of the block header and body together
        block_size: u64,
        /// Max block size
        max_block_size: u32,
    },
}

/// Block reconstructed from segments
#[derive(Debug, Clone)]
pub struct ReconstructedBlock {
    /// Block number
    pub number: BlockNumber,
    /// Block header
    pub header: SharedAlignedBuffer,
    /// Block body
    pub body: SharedAlignedBuffer,
}

/// Data structure that contains information reconstructed from given segment (potentially using
/// information from segments that were added previously)
#[derive(Debug, Default, Clone)]
pub struct ReconstructedContents {
    /// Segment header stored in a segment
    pub segment_header: Option<SegmentHeader>,
    /// Blocks that were completed in the segment
    pub blocks: Vec<ReconstructedBlock>,
}

/// Block whose beginning was reconstructed, but not the rest of it yet
#[derive(Debug)]
struct PartialBlock {
    /// Header with the capacity of the header size
    header: OwnedAlignedBuffer,
    /// Body with the capacity of the body size
    body: OwnedAlignedBuffer,
}

impl Clone for PartialBlock {
    #[inline]
    fn clone(&self) -> Self {
        // `OwnedAlignedBuffer::clone()` only allocates the length of the buffer, while the capacity
        // is the size of the header or body here
        let clone_buffer = |buffer: &OwnedAlignedBuffer| {
            let mut clone = OwnedAlignedBuffer::with_capacity(buffer.capacity());
            clone
                .append(buffer.as_slice())
                .expect("Capacity is the same as of the original buffer; qed");
            clone
        };

        Self {
            header: clone_buffer(&self.header),
            body: clone_buffer(&self.body),
        }
    }
}

impl PartialBlock {
    fn new(header_size: u32, body_size: u32) -> Option<Self> {
        Some(Self {
            header: OwnedAlignedBuffer::try_with_capacity(header_size).ok()?,
            body: OwnedAlignedBuffer::try_with_capacity(body_size).ok()?,
        })
    }

    /// Append the following `bytes` of the header followed by the body, returns `false` if they
    /// exceed the size of the block
    fn append(&mut self, bytes: &[u8]) -> bool {
        let header_remaining = self
            .header
            .capacity()
            .checked_sub(self.header.len())
            .expect("Never appended beyond the capacity; qed");
        let header_remaining = usize::try_from(header_remaining)
            .expect("`u32` always fits into `usize` on supported platforms; qed");
        let body_remaining = self
            .body
            .capacity()
            .checked_sub(self.body.len())
            .expect("Never appended beyond the capacity; qed");
        let body_remaining = usize::try_from(body_remaining)
            .expect("`u32` always fits into `usize` on supported platforms; qed");

        let (header_bytes, body_bytes) = bytes
            .split_at_checked(header_remaining)
            .unwrap_or((bytes, &[]));
        if body_bytes.len() > body_remaining {
            return false;
        }

        self.header
            .append(header_bytes)
            .expect("Capacity for the whole header is allocated in the constructor; qed");
        self.body
            .append(body_bytes)
            .expect("Capacity for the whole body is allocated in the constructor; qed");

        true
    }

    fn is_complete(&self) -> bool {
        self.header.len() == self.header.capacity() && self.body.len() == self.body.capacity()
    }

    fn into_reconstructed_block(self, number: BlockNumber) -> ReconstructedBlock {
        ReconstructedBlock {
            number,
            header: self.header.into_shared(),
            body: self.body.into_shared(),
        }
    }
}

/// Reconstructor helps to retrieve blocks from archived pieces.
#[derive(Debug, Clone)]
pub struct Reconstructor {
    /// Erasure coding data structure
    erasure_coding: ErasureCoding,
    /// Blocks larger than this are rejected
    max_block_size: u32,
    /// Index of the last segment added to reconstructor
    last_segment_index: Option<LocalSegmentIndex>,
    /// Partially reconstructed block waiting for more data
    partial_block: Option<PartialBlock>,
}

impl Reconstructor {
    /// Create a new instance.
    ///
    /// Segments with blocks larger than `max_block_size` are rejected, which also limits the memory
    /// allocated for a block that spans segments.
    pub fn new(erasure_coding: ErasureCoding, max_block_size: u32) -> Self {
        Self {
            erasure_coding,
            max_block_size,
            last_segment_index: None,
            partial_block: None,
        }
    }

    /// Given a set of pieces of a segment of the archived history (any half of all pieces are
    /// required to be present, the rest will be recovered automatically due to use of erasure
    /// coding if needed), reconstructs and returns the segment itself.
    ///
    /// Does not modify the internal state of the reconstructor.
    fn reconstruct_segment(
        &self,
        // TODO: Improve API to not use `Option` anymore
        segment_pieces: &[Option<Piece>],
    ) -> Result<Box<RecordedHistorySegment>, ReconstructorError> {
        if segment_pieces.len() < ArchivedHistorySegment::NUM_PIECES {
            return Err(ReconstructorError::NotEnoughShards {
                num_shards: segment_pieces.len(),
            });
        }
        let mut segment_data = RecordedHistorySegment::new_boxed();

        if !segment_pieces
            .iter()
            .zip(segment_data.iter_mut())
            .all(|(maybe_piece, record)| {
                if let Some(piece) = maybe_piece {
                    // Fancy way to insert value to avoid going through stack (if naive
                    // dereferencing is used) and potentially causing stack overflow as the result
                    record.copy_from_slice(&*piece.record);
                    true
                } else {
                    false
                }
            })
        {
            // If not all data pieces are available, need to reconstruct data shards using erasure
            // coding
            let (source_segment_pieces, parity_segment_pieces) =
                segment_pieces.split_at(RecordedHistorySegment::NUM_RAW_RECORDS);

            let mut source_present = ShardsBitmap::none();
            for (index, (output_record, maybe_source_piece)) in segment_data
                .iter_mut()
                .zip(source_segment_pieces)
                .enumerate()
            {
                if let Some(input_piece) = maybe_source_piece {
                    // Fancy way to insert value to avoid going through stack (if naive
                    // dereferencing is used) and potentially causing stack overflow as the result
                    output_record.copy_from_slice(&*input_piece.record);
                    source_present.set(index);
                }
            }

            // Parity records are read-only here, so missing ones simply have no memory
            let parity_records = array::from_fn(|index| {
                parity_segment_pieces[index]
                    .as_ref()
                    .map(|input_piece| &input_piece.record)
            });

            #[cfg(not(feature = "parallel"))]
            let recover_source = ErasureCoding::recover_source_scattered;
            #[cfg(feature = "parallel")]
            let recover_source = ErasureCoding::par_recover_source_scattered;

            recover_source(
                &self.erasure_coding,
                {
                    let records: &mut [_; RecordedHistorySegment::NUM_RAW_RECORDS] =
                        segment_data.as_mut();
                    let mut records = records.iter_mut();

                    array::from_fn::<_, { RecordedHistorySegment::NUM_RAW_RECORDS }, _>(|_| {
                        records
                            .next()
                            .expect("Number of records matches the array size; qed")
                    })
                },
                &source_present,
                parity_records,
            )?;
        }

        Ok(segment_data)
    }

    /// Given a set of pieces of a segment of the archived history (any half of all pieces are
    /// required to be present, the rest will be recovered automatically due to use of erasure
    /// coding if needed), reconstructs and returns segment header and a list of blocks completed in
    /// the segment with corresponding block numbers.
    ///
    /// The reconstructor is consumed and returned together with reconstructed contents if the
    /// segment was added successfully. It is possible to start with any segment, but when next
    /// segment is pushed, it needs to follow the previous one or else error will be returned.
    pub fn add_segment(
        mut self,
        segment_pieces: &[Option<Piece>],
    ) -> Result<(Self, ReconstructedContents), ReconstructorError> {
        let segment = self.reconstruct_segment(segment_pieces)?;
        let mut bytes = AsRef::<[u8]>::as_ref(&*segment);

        let mut reconstructed_contents = ReconstructedContents::default();
        // `None` if the number would overflow, which is only an error if there is a block for it
        let mut next_block_number = Some(BlockNumber::ZERO);

        // Only the first segment has no parent segment header, all other segments start with it
        if let Some(remaining_bytes) =
            bytes.strip_prefix(SegmentItemKind::ParentSegmentHeader.as_bytes())
        {
            let Some((parent_segment_header, remaining_bytes)) =
                Unaligned::<SegmentHeader>::from_bytes(remaining_bytes)
            else {
                let [kind] = *SegmentItemKind::ParentSegmentHeader.as_bytes();
                return Err(ReconstructorError::TruncatedItem { kind });
            };
            bytes = remaining_bytes;
            reconstructed_contents
                .segment_header
                .replace(parent_segment_header.as_inner());
        }

        let segment_index =
            if let Some(parent_segment_header) = reconstructed_contents.segment_header {
                parent_segment_header
                    .index
                    .as_inner()
                    .checked_add(LocalSegmentIndex::ONE)
                    .ok_or(ReconstructorError::SegmentIndexOverflow)?
            } else {
                LocalSegmentIndex::ZERO
            };

        if let Some(last_segment_index) = self.last_segment_index {
            let expected_segment_index = last_segment_index
                .checked_add(LocalSegmentIndex::ONE)
                .ok_or(ReconstructorError::SegmentIndexOverflow)?;

            if segment_index != expected_segment_index {
                return Err(ReconstructorError::IncorrectSegmentOrder {
                    expected_segment_index,
                    actual_segment_index: segment_index,
                });
            }
        }

        self.last_segment_index.replace(segment_index);

        // Number of the block that started in a previous segment and continues in this one
        let mut continued_block_number = None;
        if let Some(parent_segment_header) = reconstructed_contents.segment_header {
            let LastArchivedBlock {
                number,
                archived_progress,
            } = parent_segment_header.last_archived_block;
            let number = number.as_inner();

            // The last archived block either ended with the previous segment or continues here,
            // either way the next block that starts here follows it
            next_block_number = number.checked_add(BlockNumber::ONE);

            if archived_progress.partial().is_some() {
                continued_block_number = Some(number);
            } else if self.partial_block.is_some() {
                return Err(ReconstructorError::MissingBlockContinuation);
            }
        }

        while let Some(&kind_byte) = bytes.first() {
            let Some((&kind, remaining_bytes)) = SegmentItemKind::try_from_bytes(bytes) else {
                return Err(ReconstructorError::UnknownItemKind { kind: kind_byte });
            };
            bytes = remaining_bytes;

            match kind {
                SegmentItemKind::Padding => {
                    // Checking chunks rather than individual bytes allows vectorization, which is
                    // much faster
                    let (chunks, remainder) = bytes.as_chunks::<256>();
                    if !(chunks.iter().all(|chunk| chunk == &[0; _])
                        && remainder.iter().all(|&byte| byte == 0))
                    {
                        return Err(ReconstructorError::NonZeroPadding);
                    }

                    break;
                }
                SegmentItemKind::Block => {
                    let decoded: Option<_> = try {
                        let (sizes, mut remaining_bytes) =
                            Unaligned::<BlockSizes>::from_bytes(bytes)?;
                        let BlockSizes {
                            header_size,
                            body_size,
                        } = sizes.as_inner();
                        let header =
                            remaining_bytes.split_off(..usize::try_from(header_size).ok()?)?;
                        let body = remaining_bytes.split_off(..usize::try_from(body_size).ok()?)?;
                        (header, body, remaining_bytes)
                    };
                    let Some((header, body, remaining_bytes)) = decoded else {
                        return Err(ReconstructorError::TruncatedItem { kind: kind_byte });
                    };
                    bytes = remaining_bytes;

                    let block_size = u64::try_from(header.len() + body.len())
                        .expect("`usize` always fits into `u64` on supported platforms; qed");
                    if block_size > u64::from(self.max_block_size) {
                        return Err(ReconstructorError::BlockTooLarge {
                            block_size,
                            max_block_size: self.max_block_size,
                        });
                    }

                    if self.partial_block.is_some() {
                        return Err(ReconstructorError::MissingBlockContinuation);
                    }

                    let number =
                        next_block_number.ok_or(ReconstructorError::BlockNumberOverflow)?;
                    next_block_number = number.checked_add(BlockNumber::ONE);

                    reconstructed_contents.blocks.push(ReconstructedBlock {
                        number,
                        header: SharedAlignedBuffer::from_bytes(header),
                        body: SharedAlignedBuffer::from_bytes(body),
                    });
                }
                SegmentItemKind::BlockStart => {
                    let Some((sizes, block_bytes)) = Unaligned::<BlockSizes>::from_bytes(bytes)
                    else {
                        return Err(ReconstructorError::TruncatedItem { kind: kind_byte });
                    };
                    // The rest of the segment belongs to the block start
                    bytes = &[];
                    let BlockSizes {
                        header_size,
                        body_size,
                    } = sizes.as_inner();

                    let block_size = u64::from(header_size) + u64::from(body_size);
                    if block_size > u64::from(self.max_block_size) {
                        return Err(ReconstructorError::BlockTooLarge {
                            block_size,
                            max_block_size: self.max_block_size,
                        });
                    }

                    // Block start contains some, but not all bytes of the block
                    let contains_all_bytes = usize::try_from(block_size)
                        .is_ok_and(|block_size| block_bytes.len() >= block_size);
                    if block_bytes.is_empty() || contains_all_bytes {
                        return Err(ReconstructorError::InvalidBlockStart {
                            bytes: block_bytes.len(),
                            block_size,
                        });
                    }

                    if self.partial_block.is_some() {
                        return Err(ReconstructorError::MissingBlockContinuation);
                    }

                    // The block is numbered by the parent segment header of the segment it
                    // continues in, but the number must exist
                    next_block_number.ok_or(ReconstructorError::BlockNumberOverflow)?;

                    let mut partial_block = PartialBlock::new(header_size, body_size).ok_or(
                        ReconstructorError::BlockAllocation {
                            header_size,
                            body_size,
                        },
                    )?;
                    let appended = partial_block.append(block_bytes);
                    assert!(
                        appended,
                        "Block start is smaller than the block, checked above; qed"
                    );
                    self.partial_block = Some(partial_block);
                }
                SegmentItemKind::BlockContinuation => {
                    let decoded: Option<_> = try {
                        let (size, mut remaining_bytes) = Unaligned::<u32>::from_bytes(bytes)?;
                        let continuation_bytes =
                            remaining_bytes.split_off(..usize::try_from(size.as_inner()).ok()?)?;
                        (continuation_bytes, remaining_bytes)
                    };
                    let Some((continuation_bytes, remaining_bytes)) = decoded else {
                        return Err(ReconstructorError::TruncatedItem { kind: kind_byte });
                    };
                    bytes = remaining_bytes;

                    let Some(partial_block) = &mut self.partial_block else {
                        // This is continuation from previous segment, we don't have the beginning
                        // of the block to continue
                        continue;
                    };

                    if !partial_block.append(continuation_bytes) {
                        return Err(ReconstructorError::BlockContinuationTooLarge {
                            bytes: continuation_bytes.len(),
                        });
                    }

                    if partial_block.is_complete()
                        && let Some(partial_block) = self.partial_block.take()
                    {
                        let number = continued_block_number.expect(
                            "A block that started in a previous segment only continues after a \
                            parent segment header with a partially archived block, checked above; \
                            qed",
                        );
                        reconstructed_contents
                            .blocks
                            .push(partial_block.into_reconstructed_block(number));
                    }
                }
                SegmentItemKind::ParentSegmentHeader => {
                    return Err(ReconstructorError::UnexpectedParentSegmentHeader);
                }
            }
        }

        Ok((self, reconstructed_contents))
    }
}
