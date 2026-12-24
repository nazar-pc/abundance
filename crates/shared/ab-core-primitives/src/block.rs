//! Block-related primitives

pub mod body;
pub mod header;
#[cfg(feature = "alloc")]
pub mod owned;

use crate::block::body::{
    BeaconChainBody, BlockBody, GenericBlockBody, IntermediateShardBody, LeafShardBlocksInfo,
    LeafShardBody,
};
use crate::block::header::{
    BeaconChainHeader, BlockHeader, GenericBlockHeader, IntermediateShardHeader, LeafShardHeader,
};
#[cfg(feature = "alloc")]
use crate::block::owned::{
    GenericOwnedBlock, OwnedBeaconChainBlock, OwnedBlock, OwnedIntermediateShardBlock,
    OwnedLeafShardBlock,
};
use crate::hashes::Blake3Hash;
use crate::shard::{RealShardKind, ShardIndex};
use crate::solutions::SolutionRange;
#[cfg(feature = "serde")]
use ::serde::{Deserialize, Serialize};
use ab_io_type::alignment::Alignment;
use ab_io_type::trivial_type::TrivialType;
use core::fmt;
use core::iter::Step;
use derive_more::{
    Add, AddAssign, AsMut, AsRef, Deref, DerefMut, Display, From, Into, Sub, SubAssign,
};
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, MaxEncodedLen};
use transparent_wrapper::TransparentWrapper;

/// Block number
#[derive(
    Debug,
    Display,
    Default,
    Copy,
    Clone,
    Ord,
    PartialOrd,
    Eq,
    PartialEq,
    Hash,
    Add,
    AddAssign,
    Sub,
    SubAssign,
    TrivialType,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[repr(C)]
pub struct BlockNumber(u64);

impl Step for BlockNumber {
    #[inline(always)]
    fn steps_between(start: &Self, end: &Self) -> (usize, Option<usize>) {
        u64::steps_between(&start.0, &end.0)
    }

    #[inline(always)]
    fn forward_checked(start: Self, count: usize) -> Option<Self> {
        u64::forward_checked(start.0, count).map(Self)
    }

    #[inline(always)]
    fn forward_overflowing(start: Self, count: usize) -> (Self, bool) {
        let (n, overflowing) = u64::forward_overflowing(start.0, count);
        (Self(n), overflowing)
    }

    #[inline(always)]
    fn backward_checked(start: Self, count: usize) -> Option<Self> {
        u64::backward_checked(start.0, count).map(Self)
    }

    #[inline(always)]
    fn backward_overflowing(start: Self, count: usize) -> (Self, bool) {
        let (n, overflowing) = u64::backward_overflowing(start.0, count);
        (Self(n), overflowing)
    }
}

const impl From<u64> for BlockNumber {
    #[inline(always)]
    fn from(value: u64) -> Self {
        Self(value)
    }
}

const impl From<BlockNumber> for u64 {
    #[inline(always)]
    fn from(value: BlockNumber) -> Self {
        value.0
    }
}

impl BlockNumber {
    /// Size in bytes
    pub const SIZE: usize = size_of::<u64>();
    /// Genesis block number
    pub const ZERO: BlockNumber = BlockNumber(0);
    /// First block number
    pub const ONE: BlockNumber = BlockNumber(1);
    /// Max block number
    pub const MAX: BlockNumber = BlockNumber(u64::MAX);

    /// Create block number from bytes
    #[inline(always)]
    pub const fn from_bytes(bytes: [u8; Self::SIZE]) -> Self {
        Self(u64::from_le_bytes(bytes))
    }

    /// Convert block number to bytes
    #[inline(always)]
    pub const fn to_bytes(self) -> [u8; Self::SIZE] {
        self.0.to_le_bytes()
    }

    /// Checked addition, returns `None` on overflow
    #[inline(always)]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        if let Some(n) = self.0.checked_add(rhs.0) {
            Some(Self(n))
        } else {
            None
        }
    }

    /// Saturating addition
    #[inline(always)]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Checked subtraction, returns `None` on underflow
    #[inline(always)]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        if let Some(n) = self.0.checked_sub(rhs.0) {
            Some(Self(n))
        } else {
            None
        }
    }

    /// Saturating subtraction
    #[inline(always)]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

/// Block timestamp as Unix time in milliseconds
#[derive(
    Debug,
    Display,
    Default,
    Copy,
    Clone,
    Ord,
    PartialOrd,
    Eq,
    PartialEq,
    Hash,
    From,
    Into,
    Add,
    AddAssign,
    Sub,
    SubAssign,
    TrivialType,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[repr(C)]
pub struct BlockTimestamp(u64);

impl BlockTimestamp {
    /// Size in bytes
    pub const SIZE: usize = size_of::<u64>();

    /// Create a new instance
    #[inline(always)]
    pub const fn from_millis(ms: u64) -> Self {
        Self(ms)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_millis(self) -> u64 {
        self.0
    }

    /// Checked addition, returns `None` on overflow
    #[inline(always)]
    pub const fn checked_add(self, rhs: Self) -> Option<Self> {
        if let Some(n) = self.0.checked_add(rhs.0) {
            Some(Self(n))
        } else {
            None
        }
    }

    /// Saturating addition
    #[inline(always)]
    pub const fn saturating_add(self, rhs: Self) -> Self {
        Self(self.0.saturating_add(rhs.0))
    }

    /// Checked subtraction, returns `None` on underflow
    #[inline(always)]
    pub const fn checked_sub(self, rhs: Self) -> Option<Self> {
        if let Some(n) = self.0.checked_sub(rhs.0) {
            Some(Self(n))
        } else {
            None
        }
    }

    /// Saturating subtraction
    #[inline(always)]
    pub const fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }
}

/// Block root.
///
/// This is typically called block hash in other blockchains, but here it represents Merkle Tree
/// root of the header rather than a single hash of its contents.
#[derive(
    Debug,
    Display,
    Default,
    Copy,
    Clone,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    From,
    Into,
    AsRef,
    AsMut,
    Deref,
    DerefMut,
    TrivialType,
    TransparentWrapper,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[repr(C)]
pub struct BlockRoot(Blake3Hash);

impl AsRef<[u8]> for BlockRoot {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}

impl AsMut<[u8]> for BlockRoot {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_mut()
    }
}

impl BlockRoot {
    /// Size in bytes
    pub const SIZE: usize = Blake3Hash::SIZE;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(hash: Blake3Hash) -> Self {
        Self(hash)
    }
}

/// Generic block.
///
/// Can't be implemented outside of this module, so that code generic over blocks can rely on the
/// header corresponding to the body, like with concrete blocks.
pub impl(self) trait GenericBlock<'a>
where
    Self: Clone + fmt::Debug + Send + Sync,
{
    /// Shard kind
    const SHARD_KIND: RealShardKind;
    /// Size of the smallest encodable block, [`GenericBlockHeader::MIN_SIZE`] plus
    /// [`GenericBlockBody::MIN_SIZE`].
    ///
    /// It is a property of the encoding, independent of consensus limits.
    // TODO: Make it `final` once supported:
    //  https://internals.rust-lang.org/t/final-associated-constants/24655
    const MIN_SIZE: u32 = Self::Header::MIN_SIZE + Self::Body::MIN_SIZE;
    /// Size of the largest encodable block, [`GenericBlockHeader::MAX_SIZE`] plus
    /// [`GenericBlockBody::MAX_SIZE`].
    ///
    /// It is a property of the encoding, independent of consensus limits, which are much lower. It
    /// fits into `u32`, since bodies leave room for the largest header.
    // TODO: Make it `final` once supported:
    //  https://internals.rust-lang.org/t/final-associated-constants/24655
    const MAX_SIZE: u32 = Self::Header::MAX_SIZE + Self::Body::MAX_SIZE;

    /// Block header type
    type Header: GenericBlockHeader<'a>;
    /// Block body type
    type Body: GenericBlockBody<'a>;
    /// Owned block
    #[cfg(feature = "alloc")]
    type Owned: GenericOwnedBlock<Block<'a> = Self>
    where
        Self: 'a;

    /// Get block header
    fn header(&self) -> &Self::Header;

    /// Get block body
    fn body(&self) -> &Self::Body;

    /// Turn into an owned version.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    fn to_owned(self) -> Self::Owned;
}

/// Block that corresponds to the beacon chain.
///
/// Fields can't be modified after creation, so that the header always corresponds to the body,
/// which constructors ensure.
#[derive(Debug, Clone)]
pub struct BeaconChainBlock<'a> {
    /// Block header
    pub mut(self) header: BeaconChainHeader<'a>,
    /// Block body
    pub mut(self) body: BeaconChainBody<'a>,
}

impl<'a> BeaconChainBlock<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 16-bytes aligned.
    ///
    /// Checks internal consistency of header, body, and block, but no consensus verification is
    /// done.
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        if !Alignment::MAX.is_slice_aligned(bytes) {
            return None;
        }

        let (header, remainder) = BeaconChainHeader::try_from_bytes(bytes)?;
        let remainder = align_to_and_ensure_zero_padding(remainder, Alignment::MAX)?;
        let (body, remainder) = BeaconChainBody::try_from_bytes(remainder)?;

        let block = Self { header, body };

        // Check internal consistency
        if !block.is_internally_consistent() {
            return None;
        }

        Some((block, remainder))
    }

    /// Check that the header corresponds to the body.
    ///
    /// Internal consistency of the header and body is checked by their parsers.
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        // Header roots of intermediate shard blocks are expensive to compute, so they are only
        // computed once for both the header field and the body root
        let intermediate_shard_blocks_root = self.body.intermediate_shard_blocks().headers_root();

        // Intermediate shard blocks are always children of the beacon chain: header parsing ensures
        // that their shard indices are those of intermediate shards
        self.body
            .root_with_intermediate_shard_blocks_root(&intermediate_shard_blocks_root)
            == self.header.result.body_root
            && *self.header.intermediate_shard_blocks_root() == intermediate_shard_blocks_root
    }

    /// Create an owned version of this block.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedBeaconChainBlock {
        OwnedBeaconChainBlock::from_block(self)
    }
}

impl<'a> GenericBlock<'a> for BeaconChainBlock<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::BeaconChain;

    type Header = BeaconChainHeader<'a>;
    type Body = BeaconChainBody<'a>;
    #[cfg(feature = "alloc")]
    type Owned = OwnedBeaconChainBlock;

    #[inline(always)]
    fn header(&self) -> &Self::Header {
        &self.header
    }

    #[inline(always)]
    fn body(&self) -> &Self::Body {
        &self.body
    }

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }
}

/// Block that corresponds to an intermediate shard.
///
/// Fields can't be modified after creation, so that the header always corresponds to the body,
/// which constructors ensure.
#[derive(Debug, Clone)]
pub struct IntermediateShardBlock<'a> {
    /// Block header
    pub mut(self) header: IntermediateShardHeader<'a>,
    /// Block body
    pub mut(self) body: IntermediateShardBody<'a>,
}

impl<'a> IntermediateShardBlock<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 16-bytes aligned.
    ///
    /// Checks internal consistency of header, body, and block, but no consensus verification is
    /// done.
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        if !Alignment::MAX.is_slice_aligned(bytes) {
            return None;
        }

        let (header, remainder) = IntermediateShardHeader::try_from_bytes(bytes)?;
        let remainder = align_to_and_ensure_zero_padding(remainder, Alignment::MAX)?;
        let (body, remainder) = IntermediateShardBody::try_from_bytes(remainder)?;

        let block = Self { header, body };

        // Check internal consistency
        if !block.is_internally_consistent() {
            return None;
        }

        Some((block, remainder))
    }

    /// Check that the header corresponds to the body.
    ///
    /// Internal consistency of the header and body is checked by their parsers.
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        // Header roots of leaf shard blocks are expensive to compute, so they are only computed
        // once for both the header field and the body root
        let leaf_shard_blocks_root = self.body.leaf_shard_blocks().headers_root();

        self.body
            .root_with_leaf_shard_blocks_root(&leaf_shard_blocks_root)
            == self.header.result.body_root
            && *self.header.leaf_shard_blocks_root() == leaf_shard_blocks_root
            && Self::find_leaf_shard_block_of_another_shard(
                self.body.leaf_shard_blocks(),
                self.header.prefix.shard_index,
            )
            .is_none()
    }

    /// Find a leaf shard block that is not a child of the shard with `shard_index`.
    ///
    /// Returns the shard index of the first such leaf shard block. The intermediate shard block
    /// builder uses it too, so it accepts the same leaf shard blocks as the parser.
    #[inline]
    fn find_leaf_shard_block_of_another_shard(
        leaf_shard_blocks: &LeafShardBlocksInfo<'_>,
        shard_index: ShardIndex,
    ) -> Option<ShardIndex> {
        leaf_shard_blocks
            .iter()
            .map(|leaf_shard_block| leaf_shard_block.header.prefix.shard_index)
            .find(|leaf_shard_index| !leaf_shard_index.is_child_of(shard_index))
    }

    /// Create an owned version of this block.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedIntermediateShardBlock {
        OwnedIntermediateShardBlock::from_block(self)
    }
}

impl<'a> GenericBlock<'a> for IntermediateShardBlock<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::IntermediateShard;

    type Header = IntermediateShardHeader<'a>;
    type Body = IntermediateShardBody<'a>;
    #[cfg(feature = "alloc")]
    type Owned = OwnedIntermediateShardBlock;

    #[inline(always)]
    fn header(&self) -> &Self::Header {
        &self.header
    }

    #[inline(always)]
    fn body(&self) -> &Self::Body {
        &self.body
    }

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }
}

/// Block that corresponds to a leaf shard.
///
/// Fields can't be modified after creation, so that the header always corresponds to the body,
/// which constructors ensure.
#[derive(Debug, Clone)]
pub struct LeafShardBlock<'a> {
    /// Block header
    pub mut(self) header: LeafShardHeader<'a>,
    /// Block body
    pub mut(self) body: LeafShardBody<'a>,
}

impl<'a> LeafShardBlock<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 16-bytes aligned.
    ///
    /// Checks internal consistency of header, body, and block, but no consensus verification is
    /// done.
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        if !Alignment::MAX.is_slice_aligned(bytes) {
            return None;
        }

        let (header, remainder) = LeafShardHeader::try_from_bytes(bytes)?;
        let remainder = align_to_and_ensure_zero_padding(remainder, Alignment::MAX)?;
        let (body, remainder) = LeafShardBody::try_from_bytes(remainder)?;

        let block = Self { header, body };

        // Check internal consistency
        if !block.is_internally_consistent() {
            return None;
        }

        Some((block, remainder))
    }

    /// Check that the header corresponds to the body.
    ///
    /// Internal consistency of the header and body is checked by their parsers.
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        self.body.root() == self.header.result.body_root
    }

    /// Create an owned version of this block.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedLeafShardBlock {
        OwnedLeafShardBlock::from_block(self)
    }
}

impl<'a> GenericBlock<'a> for LeafShardBlock<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::LeafShard;

    type Header = LeafShardHeader<'a>;
    type Body = LeafShardBody<'a>;
    #[cfg(feature = "alloc")]
    type Owned = OwnedLeafShardBlock;

    #[inline(always)]
    fn header(&self) -> &Self::Header {
        &self.header
    }

    #[inline(always)]
    fn body(&self) -> &Self::Body {
        &self.body
    }

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }
}

/// Block that contains [`BlockHeader`] and [`BlockBody`]
#[derive(Debug, Clone, From)]
pub enum Block<'a> {
    /// Block corresponds to the beacon chain
    BeaconChain(BeaconChainBlock<'a>),
    /// Block corresponds to an intermediate shard
    IntermediateShard(IntermediateShardBlock<'a>),
    /// Block corresponds to a leaf shard
    LeafShard(LeafShardBlock<'a>),
}

impl<'a> Block<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 16-byte aligned. The shard kind of the block is that of the shard index in
    /// the prefix of its header, see [`BlockHeader::shard_kind_from_bytes()`].
    ///
    /// Checks internal consistency of header, body, and block, but no consensus verification is
    /// done.
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        match BlockHeader::shard_kind_from_bytes(bytes)? {
            RealShardKind::BeaconChain => {
                let (block_header, remainder) = BeaconChainBlock::try_from_bytes(bytes)?;
                Some((Self::BeaconChain(block_header), remainder))
            }
            RealShardKind::IntermediateShard => {
                let (block_header, remainder) = IntermediateShardBlock::try_from_bytes(bytes)?;
                Some((Self::IntermediateShard(block_header), remainder))
            }
            RealShardKind::LeafShard => {
                let (block_header, remainder) = LeafShardBlock::try_from_bytes(bytes)?;
                Some((Self::LeafShard(block_header), remainder))
            }
        }
    }

    /// Block header
    #[inline(always)]
    pub fn header(&self) -> BlockHeader<'a> {
        match self {
            Self::BeaconChain(block) => BlockHeader::BeaconChain(block.header.clone()),
            Self::IntermediateShard(block) => BlockHeader::IntermediateShard(block.header.clone()),
            Self::LeafShard(block) => BlockHeader::LeafShard(block.header.clone()),
        }
    }

    /// Block body
    #[inline(always)]
    pub fn body(&self) -> BlockBody<'a> {
        match self {
            Self::BeaconChain(block) => BlockBody::BeaconChain(block.body),
            Self::IntermediateShard(block) => BlockBody::IntermediateShard(block.body),
            Self::LeafShard(block) => BlockBody::LeafShard(block.body),
        }
    }

    /// Create an owned version of this block.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedBlock {
        match self {
            Self::BeaconChain(block) => block.to_owned().into(),
            Self::IntermediateShard(block) => block.to_owned().into(),
            Self::LeafShard(block) => block.to_owned().into(),
        }
    }
}

/// BlockWeight type for fork choice rule.
///
/// Weight is proportional to the plotted space that the solution range corresponds to: the smaller
/// the solution range is, the heavier is the block. This way the total weight of a chain measures
/// the space that was used to build it, rather than the number of its blocks.
#[derive(
    Debug,
    Display,
    Default,
    Copy,
    Clone,
    Ord,
    PartialOrd,
    Eq,
    PartialEq,
    Hash,
    Add,
    AddAssign,
    Sub,
    SubAssign,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[repr(C)]
pub struct BlockWeight(u128);

const impl From<u128> for BlockWeight {
    #[inline(always)]
    fn from(value: u128) -> Self {
        Self(value)
    }
}

const impl From<BlockWeight> for u128 {
    #[inline(always)]
    fn from(value: BlockWeight) -> Self {
        value.0
    }
}

impl BlockWeight {
    /// Size in bytes
    pub const SIZE: usize = size_of::<u128>();
    /// Zero block weight
    pub const ZERO: BlockWeight = BlockWeight(0);
    /// Max block weight
    pub const MAX: BlockWeight = BlockWeight(u128::MAX);

    /// Derive block weight from provided solution range
    pub const fn from_solution_range(solution_range: SolutionRange) -> Self {
        // Solution range of zero has the same weight as the smallest non-zero one
        let weight = u64::from(SolutionRange::MAX)
            .checked_div(u64::from(solution_range))
            .unwrap_or(u64::MAX);

        Self::from(u128::from(weight))
    }
}

// Quick test to ensure weight is proportional to the plotted space
const {
    let weight = u128::from(BlockWeight::from_solution_range(
        SolutionRange::from_pieces(1_000_000, (1, 10)),
    ));
    let weight_10x = u128::from(BlockWeight::from_solution_range(
        SolutionRange::from_pieces(10_000_000, (1, 10)),
    ));
    assert!(weight_10x / weight == 10);
}

/// Aligns bytes to `alignment` and ensures that all padding bytes (if any) are zero.
///
/// Returns `None` if there are fewer bytes than padding or padding is not zero.
fn align_to_and_ensure_zero_padding(bytes: &[u8], alignment: Alignment) -> Option<&[u8]> {
    let padding_len = bytes.as_ptr().align_offset(usize::from(alignment.get()));
    let (padding, remainder) = bytes.split_at_checked(padding_len)?;

    // Padding must be zero
    if padding.iter().any(|&byte| byte != 0) {
        return None;
    }

    Some(remainder)
}
