//! Collection of modules used for dealing with archival history.
//!
//! # Segments
//!
//! A segment of recorded history is a sequence of items. Each item starts with a byte with its
//! kind, followed by little-endian integers and bytes:
//! * padding (`0`): zero bytes until the end of the segment
//! * block (`1`): `u32` header size, `u32` body size, then header and body
//! * block start (`2`): `u32` header size, `u32` body size, then the beginning of the header
//!   followed by the body until the end of the segment
//! * block continuation (`3`): `u32` number of bytes, then that many bytes of the header followed
//!   by the body
//! * parent segment header (`4`): [`SegmentHeader`] as it is stored in memory
//!
//! Every segment except the first one starts with the header of its parent segment. If the parent
//! segment ends in the middle of a block, it is followed by the continuation of that block, which
//! either completes it or extends until the end of the segment.
//!
//! [`SegmentHeader`]: ab_core_primitives::segments::SegmentHeader

#![feature(try_blocks)]
#![no_std]

pub mod archiver;
pub mod objects;
pub mod piece_reconstructor;
pub mod reconstructor;

extern crate alloc;

use ab_io_type::trivial_type::TrivialType;

/// Size of a block or block start item without block bytes: kind and block sizes
const BLOCK_ITEM_OVERHEAD: usize = size_of::<SegmentItemKind>() + size_of::<BlockSizes>();
/// Size of the smallest segment item with block bytes, which is a block start with one byte.
///
/// A segment is complete when less than this is left in it. A parent segment header item is never
/// the last one, so a block that is split always has some of its bytes before the split point.
const MIN_DATA_ITEM_SIZE: usize = BLOCK_ITEM_OVERHEAD + 1;

/// Kind of segment item, the first byte of every item
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(u8)]
enum SegmentItemKind {
    /// Padding, zero bytes until the end of the segment
    #[expect(
        dead_code,
        reason = "Never constructed, the archiver pads segments with zero bytes"
    )]
    Padding = 0,
    /// Whole block
    Block = 1,
    /// Beginning of a block that continues in the following segments
    BlockStart = 2,
    /// Continuation of a block that started in one of the previous segments
    BlockContinuation = 3,
    /// Segment header of the parent segment
    ParentSegmentHeader = 4,
}

/// Sizes of a block that follow the kind of block and block start items
#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(C)]
struct BlockSizes {
    header_size: u32,
    body_size: u32,
}
