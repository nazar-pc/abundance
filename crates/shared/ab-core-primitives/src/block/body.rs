//! Block body primitives

#[cfg(feature = "alloc")]
pub mod owned;

#[cfg(feature = "alloc")]
use crate::block::body::owned::{
    GenericOwnedBlockBody, OwnedBeaconChainBody, OwnedBlockBody, OwnedIntermediateShardBody,
    OwnedLeafShardBody,
};
use crate::block::header::{
    BeaconChainHeader, GenericBlockHeader, IntermediateShardHeader, LeafShardHeader,
};
use crate::block::{BlockNumber, align_to_and_ensure_zero_padding};
use crate::hashes::Blake3Hash;
use crate::pot::PotCheckpoints;
use crate::segments::{LocalSegmentIndex, SegmentRoot};
use crate::shard::{RealShardKind, ShardIndex};
use crate::transaction::Transaction;
use crate::trees::{
    BeaconChainBodyMerkleTree, ChildIntermediateShardBlocksMerkleTree,
    ChildLeafShardBlocksMerkleTree, IntermediateShardBodyMerkleTree,
    IntermediateShardsSegmentsMerkleTree, LeafShardBodyMerkleTree, LeafShardsSegmentsMerkleTree,
    OwnSegmentsMerkleTree, SegmentRootsMerkleTree, ShardOwnSegmentsMerkleTree,
    TransactionsMerkleTree,
};
#[cfg(feature = "alloc")]
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_blake3::{BLOCK_LEN, single_block_hash};
use ab_io_type::alignment::Alignment;
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use cast_as::CastFrom;
use core::iter::{Step, TrustedLen};
use core::num::NonZeroU8;
use core::{cmp, fmt, iter};
use derive_more::From;
use yoke::Yokeable;

/// Generic block body
pub trait GenericBlockBody<'a>
where
    Self: Copy + fmt::Debug + Into<BlockBody<'a>> + Send + Sync,
{
    /// Shard kind
    const SHARD_KIND: RealShardKind;
    /// Size of the smallest encodable body, with every collection in it empty.
    ///
    /// It is a property of the encoding, independent of consensus limits.
    const MIN_SIZE: u32;
    /// Size of the largest encodable body, with every count at its maximum and every variable part
    /// at its largest, but at most `u32::MAX` bytes minus the largest header of the same kind, so
    /// that a block fits into `u32::MAX` bytes.
    ///
    /// It is a property of the encoding, independent of consensus limits.
    const MAX_SIZE: u32;

    /// Owned block body
    #[cfg(feature = "alloc")]
    type Owned: GenericOwnedBlockBody<Body<'a> = Self>
    where
        Self: 'a;

    /// Turn into an owned version.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    fn to_owned(self) -> Self::Owned;

    /// Compute block body root
    fn root(&self) -> Blake3Hash;
}

/// Whether a body of `size` bytes is not larger than [`GenericBlockBody::MAX_SIZE`] of `Body`
#[inline(always)]
fn fits_into_max_size<'a, Body>(size: usize) -> bool
where
    Body: GenericBlockBody<'a>,
{
    size <= usize::cast_from(Body::MAX_SIZE)
}

/// Calculates a Merkle Tree root for a provided list of segment roots
#[inline]
pub fn compute_segments_root<'a, const MAX_SEGMENTS: u64, Iter>(segment_roots: Iter) -> Blake3Hash
where
    Iter: IntoIterator<Item = &'a SegmentRoot, IntoIter: TrustedLen>,
{
    let root = SegmentRootsMerkleTree::compute_root_only::<MAX_SEGMENTS, _, _>(
        (),
        segment_roots.into_iter().copied(),
    );

    Blake3Hash::new(root.unwrap_or_default())
}

/// Own segments produced by a shard.
///
/// They have between 1 and `u8::MAX` segment roots, which is how many a body can store. The local
/// segment index after the last segment root fits into `u64`, because that is where the next
/// segment of the shard starts. Local segment indices never get close to `u64::MAX` in practice.
#[derive(Debug, Copy, Clone)]
pub struct OwnSegments<'a> {
    /// Local segment index of the first own segment root
    pub mut(self) first_local_segment_index: LocalSegmentIndex,
    /// Segment roots produced by a shard
    pub mut(self) segment_roots: &'a [SegmentRoot],
}

impl<'a> OwnSegments<'a> {
    /// Create own segments from the local segment index of the first segment root and the roots.
    ///
    /// Returns `None` if there are no segment roots, more than `u8::MAX` of them, or the local
    /// segment index after the last one doesn't fit into `u64`.
    #[inline]
    pub fn new(
        first_local_segment_index: LocalSegmentIndex,
        segment_roots: &'a [SegmentRoot],
    ) -> Option<Self> {
        if segment_roots.is_empty()
            || segment_roots.len() > usize::from(u8::MAX)
            || LocalSegmentIndex::forward_checked(first_local_segment_index, segment_roots.len())
                .is_none()
        {
            return None;
        }

        Some(Self::new_unchecked(
            first_local_segment_index,
            segment_roots,
        ))
    }

    /// Create own segments without checking them.
    ///
    /// The iterator over segments of leaf shards of an intermediate shard block info uses it for
    /// own segments that its parser has already checked: the layout only allows between 1 and
    /// `u8::MAX` segment roots, and the parser checks that the local segment index after the last
    /// one fits into `u64`.
    #[inline(always)]
    const fn new_unchecked(
        first_local_segment_index: LocalSegmentIndex,
        segment_roots: &'a [SegmentRoot],
    ) -> Self {
        Self {
            first_local_segment_index,
            segment_roots,
        }
    }

    /// Number of segment roots
    #[inline(always)]
    pub fn num_segment_roots(&self) -> NonZeroU8 {
        u8::try_from(self.segment_roots.len())
            .ok()
            .and_then(NonZeroU8::new)
            .expect("Constructors ensure between 1 and `u8::MAX` segment roots; qed")
    }

    /// Iterator over segment roots with their local segment indices
    #[inline]
    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = (LocalSegmentIndex, &'a SegmentRoot)> + TrustedLen + use<'a>
    {
        let first_local_segment_index = self.first_local_segment_index;

        self.segment_roots
            .iter()
            .enumerate()
            .map(move |(offset, segment_root)| {
                let local_segment_index =
                    LocalSegmentIndex::forward_checked(first_local_segment_index, offset).expect(
                        "`Self::new()` and parsers check that the index after the last root fits \
                        into `u64`; qed",
                    );

                (local_segment_index, segment_root)
            })
    }

    /// Compute the root of own segments
    #[inline]
    pub fn root(&self) -> Blake3Hash {
        let root = OwnSegmentsMerkleTree::compute_root_only(
            (),
            &[
                single_block_hash(self.first_local_segment_index.as_bytes())
                    .expect("Less than a single block worth of bytes; qed"),
                *compute_segments_root::<{ u64::from(u8::MAX) }, _>(self.segment_roots),
            ],
        );

        Blake3Hash::new(root)
    }

    /// Compute the root of own segments while mixing in shard index.
    ///
    /// This method is useful for deriving roots on intermediate shard that can be verified by the
    /// beacon chain later (which will have just shard index available rather than the whole leaf
    /// shard block header).
    #[inline]
    pub fn root_with_shard_index(&self, shard_index: ShardIndex) -> Blake3Hash {
        let root = ShardOwnSegmentsMerkleTree::compute_root_only(
            (),
            &[
                {
                    const {
                        assert!(
                            usize::cast_from(ShardIndex::SIZE + LocalSegmentIndex::SIZE)
                                <= BLOCK_LEN
                        );
                    }
                    let mut pair =
                        [0u8; usize::cast_from(ShardIndex::SIZE + LocalSegmentIndex::SIZE)];
                    pair[..usize::cast_from(ShardIndex::SIZE)]
                        .copy_from_slice(shard_index.as_bytes());
                    pair[usize::cast_from(ShardIndex::SIZE)..]
                        .copy_from_slice(self.first_local_segment_index.as_bytes());

                    single_block_hash(&pair).expect("Less than a single block worth of bytes; qed")
                },
                *compute_segments_root::<{ u64::from(u8::MAX) }, _>(self.segment_roots),
            ],
        );

        Blake3Hash::new(root)
    }
}

/// Compute the root of segments of leaf shard blocks.
///
/// Takes positions of leaf shard blocks with segments among `num_leaf_shard_blocks` blocks, their
/// shard indices and segments. Returns `None` if positions aren't strictly increasing or not
/// smaller than `num_leaf_shard_blocks`.
fn compute_leaf_shards_segments_root<'a, Iter>(
    num_leaf_shard_blocks: u16,
    leaf_shard_blocks_segments: Iter,
) -> Option<Blake3Hash>
where
    Iter: IntoIterator<Item = (u16, ShardIndex, OwnSegments<'a>)>,
{
    let mut leaves =
        leaf_shard_blocks_segments
            .into_iter()
            .map(|(position, shard_index, own_segments)| {
                (
                    u64::from(position),
                    *own_segments.root_with_shard_index(shard_index),
                )
            });

    if num_leaf_shard_blocks == 0 {
        return leaves.next().is_none().then_some(Blake3Hash::default());
    }

    LeafShardsSegmentsMerkleTree::compute_root_only_sparse::<{ u64::from(u16::MAX) }, _, _>(
        (),
        u64::from(num_leaf_shard_blocks),
        leaves,
    )
    .map(Blake3Hash::new)
}

/// Compute the body root of an intermediate shard block
fn intermediate_shard_body_root(
    own_segments: Option<&OwnSegments<'_>>,
    leaf_shards_segments_root: &Blake3Hash,
    leaf_shard_blocks_root: &Blake3Hash,
) -> Blake3Hash {
    Blake3Hash::new(IntermediateShardBodyMerkleTree::compute_root_only_array(
        (),
        &[
            *own_segments.map_or_default(OwnSegments::root),
            **leaf_shards_segments_root,
            **leaf_shard_blocks_root,
        ],
    ))
}

/// Counts of an intermediate shard block, which a beacon chain body stores in a table separate from
/// the rest of the information about the block
#[derive(Debug, Copy, Clone)]
struct IntermediateShardBlockCounts {
    num_own_segment_roots: u8,
    num_leaf_shard_blocks: u16,
    num_leaf_shard_blocks_with_segments: u16,
}

impl IntermediateShardBlockCounts {
    /// Size of counts in bytes
    const SIZE: usize = size_of::<u8>() + 2 * size_of::<u16>();

    /// Create an instance from provided bytes.
    ///
    /// The layout is as follows:
    /// * number of own segment roots: u8
    /// * number of leaf shard blocks: u16 as unaligned little-endian bytes
    /// * number of leaf shard blocks with segments: u16 as unaligned little-endian bytes
    #[inline(always)]
    fn from_bytes(bytes: [u8; Self::SIZE]) -> Self {
        let [
            num_own_segment_roots,
            num_leaf_shard_blocks_0,
            num_leaf_shard_blocks_1,
            num_leaf_shard_blocks_with_segments_0,
            num_leaf_shard_blocks_with_segments_1,
        ] = bytes;

        Self {
            num_own_segment_roots,
            num_leaf_shard_blocks: u16::from_le_bytes([
                num_leaf_shard_blocks_0,
                num_leaf_shard_blocks_1,
            ]),
            num_leaf_shard_blocks_with_segments: u16::from_le_bytes([
                num_leaf_shard_blocks_with_segments_0,
                num_leaf_shard_blocks_with_segments_1,
            ]),
        }
    }

    /// Convert counts into bytes, the inverse of [`Self::from_bytes()`]
    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_bytes(self) -> [u8; Self::SIZE] {
        let Self {
            num_own_segment_roots,
            num_leaf_shard_blocks,
            num_leaf_shard_blocks_with_segments,
        } = self;
        let [num_leaf_shard_blocks_0, num_leaf_shard_blocks_1] =
            num_leaf_shard_blocks.to_le_bytes();
        let [
            num_leaf_shard_blocks_with_segments_0,
            num_leaf_shard_blocks_with_segments_1,
        ] = num_leaf_shard_blocks_with_segments.to_le_bytes();

        [
            num_own_segment_roots,
            num_leaf_shard_blocks_0,
            num_leaf_shard_blocks_1,
            num_leaf_shard_blocks_with_segments_0,
            num_leaf_shard_blocks_with_segments_1,
        ]
    }
}

/// Information about intermediate shard block
#[derive(Debug, Clone)]
#[expect(
    clippy::partial_pub_fields,
    reason = "Intentionally exposing immediately decoded fields above and hiding the rest of the implementation"
)]
pub struct IntermediateShardBlockInfo<'a> {
    /// A block header that corresponds to an intermediate shard
    pub mut(self) header: IntermediateShardHeader<'a>,
    /// Segments in the corresponding block
    pub mut(self) own_segments: Option<OwnSegments<'a>>,
    num_leaf_shard_blocks: u16,
    num_leaf_shard_blocks_with_segments: u16,
    leaf_shards_segments_bytes: &'a [u8],
}

impl<'a> IntermediateShardBlockInfo<'a> {
    /// Create an instance from the record of a block in [`IntermediateShardBlocksInfo`] with its
    /// `counts`, see [`IntermediateShardBlocksInfo::try_from_bytes()`] for the layout.
    ///
    /// `bytes` must start at an 8-bytes boundary like in the collection, because padding at the end
    /// of the record depends on their address. Only the structure is checked here, the rest is
    /// checked by [`Self::is_internally_consistent()`].
    ///
    /// Returns an instance and remaining bytes after the padding on success.
    #[inline]
    fn try_from_record(
        counts: IntermediateShardBlockCounts,
        mut bytes: &'a [u8],
    ) -> Option<(Self, &'a [u8])> {
        let IntermediateShardBlockCounts {
            num_own_segment_roots,
            num_leaf_shard_blocks,
            num_leaf_shard_blocks_with_segments,
        } = counts;

        let header;
        (header, bytes) = IntermediateShardHeader::try_from_bytes(bytes)?;

        let own_segments = if num_own_segment_roots > 0 {
            let first_local_segment_index;
            (first_local_segment_index, bytes) = Unaligned::<LocalSegmentIndex>::from_bytes(bytes)?;

            let own_segment_roots;
            (own_segment_roots, bytes) =
                SegmentRoot::slice_from_bytes(bytes, usize::from(num_own_segment_roots))?;

            Some(OwnSegments::new(
                first_local_segment_index.as_inner(),
                own_segment_roots,
            )?)
        } else {
            None
        };

        let leaf_shards_segments_start = bytes;

        let leaf_shard_segment_roots_counts = bytes
            .split_off(..usize::from(num_leaf_shard_blocks_with_segments) * size_of::<u8>())?;

        // Positions of leaf shard blocks with segments must be strictly increasing and smaller
        // than the number of leaf shard blocks, the root of their segments relies on it
        let mut next_position = 0;
        for &num_own_segment_roots in leaf_shard_segment_roots_counts {
            let num_own_segment_roots = NonZeroU8::new(num_own_segment_roots)?;
            let position;
            (position, bytes) = bytes.split_first_chunk::<{ size_of::<u16>() }>()?;
            let position = u16::from_le_bytes(*position);
            if position < next_position || position >= num_leaf_shard_blocks {
                return None;
            }
            next_position = position + 1;
            (_, bytes) = Unaligned::<ShardIndex>::from_bytes(bytes)?;
            let first_local_segment_index;
            (first_local_segment_index, bytes) = Unaligned::<LocalSegmentIndex>::from_bytes(bytes)?;
            // The local segment index after the last segment root must fit into `u64`
            let _next_local_segment_index = LocalSegmentIndex::forward_checked(
                first_local_segment_index.as_inner(),
                usize::from(num_own_segment_roots.get()),
            )?;
            (_, bytes) =
                SegmentRoot::slice_from_bytes(bytes, usize::from(num_own_segment_roots.get()))?;
        }

        let leaf_shards_segments_bytes =
            &leaf_shards_segments_start[..leaf_shards_segments_start.len() - bytes.len()];

        let remainder = align_to_and_ensure_zero_padding(bytes, Alignment::of::<u64>())?;

        let info = Self {
            header,
            own_segments,
            num_leaf_shard_blocks,
            num_leaf_shard_blocks_with_segments,
            leaf_shards_segments_bytes,
        };

        Some((info, remainder))
    }

    /// Create an instance from the bytes of an info, which an owned info stores.
    ///
    /// `bytes` do not need to be aligned, but padding in the layout depends on their address and
    /// must be present in full. The info is checked the same way as each block in
    /// [`IntermediateShardBlocksInfo::try_from_bytes()`].
    ///
    /// The layout is as follows:
    /// * number of own segment roots: u8
    /// * number of leaf shard blocks: u16 as unaligned little-endian bytes
    /// * number of leaf shard blocks with segments: u16 as unaligned little-endian bytes
    /// * padding to 8-bytes boundary with zeroes
    /// * block header, own segments, segments of leaf shards and padding, exactly as for each block
    ///   in `IntermediateShardBlocksInfo`
    ///
    /// Returns an instance and remaining bytes on success.
    #[cfg(feature = "alloc")]
    #[inline]
    fn try_from_standalone_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let counts;
        (counts, bytes) = bytes.split_first_chunk::<{ IntermediateShardBlockCounts::SIZE }>()?;

        let bytes = align_to_and_ensure_zero_padding(bytes, Alignment::of::<u64>())?;

        let (info, remainder) =
            Self::try_from_record(IntermediateShardBlockCounts::from_bytes(*counts), bytes)?;

        if !info.is_internally_consistent() {
            return None;
        }

        Some((info, remainder))
    }

    /// Check intermediate shard block info's internal consistency: leaf shards with segments must
    /// be children of the shard of the block, ordered by shard index, and segments of the same
    /// leaf shard by local segment index. The body root must match the header.
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        let shard_index = self.header.prefix.shard_index;
        let mut last_leaf_shard_info = None::<(ShardIndex, LocalSegmentIndex)>;

        // Ensure increasing order of shard indices and local segment indices
        if !self
            .leaf_shards_segments()
            .all(|(_position, leaf_shard_index, own_segments)| {
                if !leaf_shard_index.is_child_of(shard_index) {
                    return false;
                }

                if let Some((last_leaf_shard_index, last_leaf_shard_first_local_segment_index)) =
                    last_leaf_shard_info
                {
                    match last_leaf_shard_index.cmp(&leaf_shard_index) {
                        cmp::Ordering::Less => {
                            // Expected
                        }
                        cmp::Ordering::Equal => {
                            if last_leaf_shard_first_local_segment_index
                                >= own_segments.first_local_segment_index
                            {
                                return false;
                            }
                        }
                        cmp::Ordering::Greater => {
                            return false;
                        }
                    }
                }
                last_leaf_shard_info
                    .replace((leaf_shard_index, own_segments.first_local_segment_index));

                true
            })
        {
            return false;
        }

        // Also checks blocks without segments, positions and the number of leaf shard blocks, the
        // root of segments of leaf shards commits to them
        let body_root = intermediate_shard_body_root(
            self.own_segments.as_ref(),
            &self.leaf_shards_segments_root(),
            self.header.leaf_shard_blocks_root(),
        );
        body_root == self.header.result.body_root
    }

    /// Number of leaf shard blocks in the corresponding intermediate shard block
    #[inline(always)]
    pub const fn num_leaf_shard_blocks(&self) -> u16 {
        self.num_leaf_shard_blocks
    }

    /// Number of leaf shard blocks with segments in the corresponding intermediate shard block
    #[inline(always)]
    pub const fn num_leaf_shard_blocks_with_segments(&self) -> u16 {
        self.num_leaf_shard_blocks_with_segments
    }

    /// Segments of leaf shards in the corresponding intermediate shard block, with positions of
    /// their blocks among leaf shard blocks of the intermediate shard block
    #[inline]
    pub fn leaf_shards_segments(
        &self,
    ) -> impl ExactSizeIterator<Item = (u16, ShardIndex, OwnSegments<'a>)> + TrustedLen + use<'a>
    {
        let (counts, mut remainder) = self
            .leaf_shards_segments_bytes
            .split_at_checked(
                usize::from(self.num_leaf_shard_blocks_with_segments) * size_of::<u8>(),
            )
            .expect("Already checked in constructor; qed");
        counts.iter().map(move |&num_own_segment_roots| {
            let num_own_segment_roots = usize::from(num_own_segment_roots);

            let position;
            (position, remainder) = remainder
                .split_first_chunk::<{ size_of::<u16>() }>()
                .expect("Already checked in constructor; qed");
            let position = u16::from_le_bytes(*position);

            let shard_index;
            (shard_index, remainder) = Unaligned::<ShardIndex>::from_bytes(remainder)
                .expect("Already checked in constructor; qed");
            let shard_index = shard_index.as_inner();

            let first_local_segment_index;
            (first_local_segment_index, remainder) =
                Unaligned::<LocalSegmentIndex>::from_bytes(remainder)
                    .expect("Already checked in constructor; qed");
            let first_local_segment_index = first_local_segment_index.as_inner();

            let own_segment_roots;
            (own_segment_roots, remainder) =
                SegmentRoot::slice_from_bytes(remainder, num_own_segment_roots)
                    .expect("Already checked in constructor; qed");

            (
                position,
                shard_index,
                OwnSegments::new_unchecked(first_local_segment_index, own_segment_roots),
            )
        })
    }

    /// Compute the root of segments of leaf shards in the corresponding intermediate shard block
    #[inline]
    fn leaf_shards_segments_root(&self) -> Blake3Hash {
        compute_leaf_shards_segments_root(self.num_leaf_shard_blocks, self.leaf_shards_segments())
            .expect("Positions are checked in constructor; qed")
    }
}

/// Information about a collection of intermediate shard blocks
#[derive(Debug, Copy, Clone)]
pub struct IntermediateShardBlocksInfo<'a> {
    num_blocks: usize,
    bytes: &'a [u8],
}

impl<'a> IntermediateShardBlocksInfo<'a> {
    /// Create an instance from provided bytes.
    ///
    /// `bytes` do not need to be aligned, but padding in the layout depends on their address and
    /// must be present in full.
    ///
    /// Blocks must be ordered by shard index, and blocks of the same shard by block number and by
    /// local segment index of own segments. Leaf shards with segments in a block must be children
    /// of its shard, ordered by shard index, and segments of the same leaf shard by local segment
    /// index. The body root of each block must match its header.
    ///
    /// The layout is as follows:
    /// * number of blocks: u16 as unaligned little-endian bytes
    /// * for each block:
    ///   * number of own segment roots: u8
    ///   * number of leaf shard blocks: u16 as unaligned little-endian bytes
    ///   * number of leaf shard blocks with segments: u16 as unaligned little-endian bytes
    /// * padding to 8-bytes boundary with zeroes
    /// * for each block:
    ///   * block header: IntermediateShardHeader
    ///   * local segment index of the first segment root (if any): unaligned `LocalSegmentIndex`
    ///   * concatenated own segment roots
    ///   * for each leaf shard block with segments:
    ///     * number of own segment roots: NonZeroU8
    ///   * for each leaf shard block with segments:
    ///     * position among leaf shard blocks, strictly increasing: u16 as unaligned little-endian
    ///       bytes
    ///     * shard index: u32 as unaligned little-endian bytes
    ///     * local segment index of the first segment root: unaligned `LocalSegmentIndex`
    ///     * concatenated own segment roots
    ///   * padding to 8-bytes boundary with zeroes
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let num_blocks;
        (num_blocks, bytes) = bytes.split_first_chunk::<{ size_of::<u16>() }>()?;
        let num_blocks = usize::from(u16::from_le_bytes(*num_blocks));

        let bytes_start = bytes;

        let counts = bytes.split_off(..num_blocks * IntermediateShardBlockCounts::SIZE)?;
        let (counts, _) = counts.as_chunks::<{ IntermediateShardBlockCounts::SIZE }>();

        let mut remainder = align_to_and_ensure_zero_padding(bytes, Alignment::of::<u64>())?;

        for block_counts in counts {
            let intermediate_shard_block;
            (intermediate_shard_block, remainder) = IntermediateShardBlockInfo::try_from_record(
                IntermediateShardBlockCounts::from_bytes(*block_counts),
                remainder,
            )?;

            if !intermediate_shard_block.is_internally_consistent() {
                return None;
            }
        }

        let info = Self {
            num_blocks,
            bytes: &bytes_start[..bytes_start.len() - remainder.len()],
        };

        if !info.is_internally_consistent() {
            return None;
        }

        Some((info, remainder))
    }

    /// Check the order of intermediate shard blocks, see [`Self::try_from_bytes()`].
    ///
    /// Internal consistency of each block is checked by
    /// [`IntermediateShardBlockInfo::is_internally_consistent()`].
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        let mut last_intermediate_shard_info =
            None::<(ShardIndex, BlockNumber, Option<LocalSegmentIndex>)>;

        self.iter().all(|intermediate_shard_block| {
            let shard_index = intermediate_shard_block.header.prefix.shard_index;

            // Ensure increasing order of shard indices, block numbers and local segment indices
            if let Some((
                last_intermediate_shard_index,
                last_intermediate_shard_block_number,
                last_intermediate_shard_first_local_segment_index,
            )) = last_intermediate_shard_info
            {
                match last_intermediate_shard_index.cmp(&shard_index) {
                    cmp::Ordering::Less => {
                        last_intermediate_shard_info.replace((
                            shard_index,
                            intermediate_shard_block.header.prefix.number,
                            intermediate_shard_block
                                .own_segments
                                .as_ref()
                                .map(|own_segments| own_segments.first_local_segment_index),
                        ));
                    }
                    cmp::Ordering::Equal => {
                        if last_intermediate_shard_block_number
                            >= intermediate_shard_block.header.prefix.number
                        {
                            return false;
                        }
                        if let Some(own_segments) = &intermediate_shard_block.own_segments {
                            if let Some(last_intermediate_shard_first_local_segment_index) =
                                last_intermediate_shard_first_local_segment_index
                                && last_intermediate_shard_first_local_segment_index
                                    >= own_segments.first_local_segment_index
                            {
                                return false;
                            }

                            last_intermediate_shard_info.replace((
                                shard_index,
                                intermediate_shard_block.header.prefix.number,
                                Some(own_segments.first_local_segment_index),
                            ));
                        } else {
                            last_intermediate_shard_info.replace((
                                shard_index,
                                intermediate_shard_block.header.prefix.number,
                                last_intermediate_shard_first_local_segment_index,
                            ));
                        }
                    }
                    cmp::Ordering::Greater => {
                        return false;
                    }
                }
            } else {
                last_intermediate_shard_info.replace((
                    shard_index,
                    intermediate_shard_block.header.prefix.number,
                    intermediate_shard_block
                        .own_segments
                        .as_ref()
                        .map(|own_segments| own_segments.first_local_segment_index),
                ));
            }

            true
        })
    }

    /// Iterator over intermediate shard blocks in a collection
    #[inline]
    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = IntermediateShardBlockInfo<'a>> + TrustedLen + use<'a> {
        let (counts, remainder) = self
            .bytes
            .split_at_checked(self.num_blocks * IntermediateShardBlockCounts::SIZE)
            .expect("Already checked in constructor; qed");
        let (counts, _) = counts.as_chunks::<{ IntermediateShardBlockCounts::SIZE }>();
        let mut remainder = align_to_and_ensure_zero_padding(remainder, Alignment::of::<u64>())
            .expect("Already checked in constructor; qed");

        counts.iter().map(move |block_counts| {
            let intermediate_shard_block;
            (intermediate_shard_block, remainder) = IntermediateShardBlockInfo::try_from_record(
                IntermediateShardBlockCounts::from_bytes(*block_counts),
                remainder,
            )
            .expect("Already checked in constructor; qed");

            intermediate_shard_block
        })
    }

    /// Number of intermediate shard blocks
    #[inline(always)]
    pub const fn len(&self) -> usize {
        self.num_blocks
    }

    /// Returns `true` if there are no intermediate shard blocks
    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.num_blocks == 0
    }

    /// Compute the root of segments of the intermediate shard blocks info.
    ///
    /// Returns the default value for an empty collection of shard blocks.
    #[inline]
    pub fn segments_root(&self) -> Blake3Hash {
        let root = IntermediateShardsSegmentsMerkleTree::compute_root_only::<
            { u64::from(u16::MAX) },
            _,
            _,
        >(
            (),
            self.iter().map(|shard_block_info| {
                // The hasher doesn't depend on the number of leaves, so this is the inner node over
                // the first two leaves of the body tree of the intermediate shard block, which
                // commits to the same segments
                IntermediateShardBodyMerkleTree::compute_root_only_array(
                    (),
                    &[
                        *shard_block_info
                            .own_segments
                            .as_ref()
                            .map_or_default(OwnSegments::root),
                        *shard_block_info.leaf_shards_segments_root(),
                    ],
                )
            }),
        )
        .unwrap_or_default();

        Blake3Hash::new(root)
    }

    /// Compute the root of child block roots, which the header stores.
    ///
    /// Returns the default value for an empty collection of shard blocks.
    #[inline]
    pub fn headers_root(&self) -> Blake3Hash {
        let root = ChildIntermediateShardBlocksMerkleTree::compute_root_only::<
            { u64::from(u16::MAX) },
            _,
            _,
        >(
            (),
            self.iter()
                .map(|shard_block_info| **shard_block_info.header.root()),
        )
        .unwrap_or_default();

        Blake3Hash::new(root)
    }
}

/// Block body that corresponds to the beacon chain
#[derive(Debug, Copy, Clone, Yokeable)]
// Prevent creation of potentially broken invariants externally
#[non_exhaustive]
pub struct BeaconChainBody<'a> {
    /// Segments produced by this shard
    own_segments: Option<OwnSegments<'a>>,
    /// Intermediate shard blocks
    intermediate_shard_blocks: IntermediateShardBlocksInfo<'a>,
    /// Proof of time checkpoints from after future proof of time of the parent block to the
    /// current block's future proof of time (inclusive)
    pot_checkpoints: &'a [PotCheckpoints],
    /// All bytes of the body, which owned versions are created from
    #[cfg(feature = "alloc")]
    bytes: &'a [u8],
}

impl<'a> GenericBlockBody<'a> for BeaconChainBody<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::BeaconChain;
    // Numbers of PoT checkpoints, own segment roots and intermediate shard blocks, then padding
    const MIN_SIZE: u32 = (u32::SIZE + u8::SIZE + u16::SIZE)
        .next_multiple_of(u32::from(Alignment::of::<u64>().get()));
    // Up to `u32::MAX` PoT checkpoints of 128 bytes each alone exceed `u32::MAX` bytes, so the
    // bound leaves room for the largest header
    const MAX_SIZE: u32 = u32::MAX - BeaconChainHeader::MAX_SIZE;

    #[cfg(feature = "alloc")]
    type Owned = OwnedBeaconChainBody;

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }

    #[inline(always)]
    fn root(&self) -> Blake3Hash {
        self.root()
    }
}

impl<'a> BeaconChainBody<'a> {
    /// Create an instance from provided correctly aligned bytes.
    ///
    /// `bytes` must be 16-bytes aligned, as in owned bodies, because padding in the layout depends
    /// on the address of the bytes. Bodies longer than [`GenericBlockBody::MAX_SIZE`] bytes are
    /// rejected.
    ///
    /// The layout is as follows:
    /// * number of PoT checkpoints: u32 as aligned little-endian bytes
    /// * number of own segment roots: u8
    /// * local segment index of the first segment root (if any): unaligned `LocalSegmentIndex`
    /// * concatenated own segment roots
    /// * intermediate shard blocks: IntermediateShardBlocksInfo
    /// * concatenated PoT checkpoints
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        if !Alignment::MAX.is_slice_aligned(bytes) {
            return None;
        }

        let bytes_start = bytes;

        let num_pot_checkpoints;
        (num_pot_checkpoints, bytes) = u32::from_bytes(bytes)?;
        let num_pot_checkpoints = usize::cast_from(*num_pot_checkpoints);

        let num_own_segment_roots = usize::from(*bytes.split_off_first()?);

        let own_segments = if num_own_segment_roots > 0 {
            let first_local_segment_index;
            (first_local_segment_index, bytes) = Unaligned::<LocalSegmentIndex>::from_bytes(bytes)?;

            let own_segment_roots;
            (own_segment_roots, bytes) =
                SegmentRoot::slice_from_bytes(bytes, num_own_segment_roots)?;

            Some(OwnSegments::new(
                first_local_segment_index.as_inner(),
                own_segment_roots,
            )?)
        } else {
            None
        };

        let (intermediate_shard_blocks, remainder) =
            IntermediateShardBlocksInfo::try_from_bytes(bytes)?;

        let (pot_checkpoints, remainder) =
            PotCheckpoints::slice_from_bytes(remainder, num_pot_checkpoints)?;

        let bytes = &bytes_start[..bytes_start.len() - remainder.len()];
        // PoT checkpoints alone can exceed the max size. Where `usize` is 32-bit, an owned body
        // can't hold more than `OwnedAlignedBuffer::MAX_CAPACITY` bytes either, which is not
        // checked here, `Self::to_owned()` panics on such bodies instead
        if !fits_into_max_size::<Self>(bytes.len()) {
            return None;
        }

        let body = Self {
            own_segments,
            intermediate_shard_blocks,
            pot_checkpoints,
            #[cfg(feature = "alloc")]
            bytes,
        };

        Some((body, remainder))
    }

    /// Create an owned version of this body.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedBeaconChainBody {
        OwnedBeaconChainBody::from_buffer(SharedAlignedBuffer::from_bytes(self.bytes)).expect(
            "The parser accepted these bytes at a 16-byte aligned address, as in the buffer; qed",
        )
    }

    /// Segment roots produced by this shard
    #[inline(always)]
    pub fn own_segments(&self) -> Option<OwnSegments<'a>> {
        self.own_segments
    }

    /// Intermediate shard blocks
    #[inline(always)]
    pub fn intermediate_shard_blocks(&self) -> &IntermediateShardBlocksInfo<'a> {
        &self.intermediate_shard_blocks
    }

    /// Proof of time checkpoints from after future proof of time of the parent block to the current
    /// block's future proof of time (inclusive)
    #[inline(always)]
    pub fn pot_checkpoints(&self) -> &'a [PotCheckpoints] {
        self.pot_checkpoints
    }

    /// Compute block body root
    #[inline]
    pub fn root(&self) -> Blake3Hash {
        self.root_with_intermediate_shard_blocks_root(
            &self.intermediate_shard_blocks.headers_root(),
        )
    }

    /// The same as [`Self::root()`], but with an already computed
    /// [`IntermediateShardBlocksInfo::headers_root()`], which is expensive to compute
    #[inline]
    pub(crate) fn root_with_intermediate_shard_blocks_root(
        &self,
        intermediate_shard_blocks_root: &Blake3Hash,
    ) -> Blake3Hash {
        let root = BeaconChainBodyMerkleTree::compute_root_only(
            (),
            &[
                *self.own_segments.as_ref().map_or_default(OwnSegments::root),
                *self.intermediate_shard_blocks.segments_root(),
                **intermediate_shard_blocks_root,
                blake3::hash(PotCheckpoints::slice_as_bytes(self.pot_checkpoints)).into(),
            ],
        );

        Blake3Hash::new(root)
    }
}

/// Compute the body root of a leaf shard block
fn leaf_shard_body_root(
    own_segments: Option<&OwnSegments<'_>>,
    transactions_root: &Blake3Hash,
) -> Blake3Hash {
    Blake3Hash::new(LeafShardBodyMerkleTree::compute_root_only(
        (),
        &[
            *own_segments.map_or_default(OwnSegments::root),
            **transactions_root,
        ],
    ))
}

/// Information about leaf shard block
#[derive(Debug, Clone)]
pub struct LeafShardBlockInfo<'a> {
    /// A block header that corresponds to a leaf shard
    pub mut(self) header: LeafShardHeader<'a>,
    /// Root of transactions in the corresponding block
    pub mut(self) transactions_root: &'a Blake3Hash,
    /// Segments in the corresponding block
    pub mut(self) own_segments: Option<OwnSegments<'a>>,
}

impl<'a> LeafShardBlockInfo<'a> {
    /// Create an instance from the record of a block in [`LeafShardBlocksInfo`] with its number of
    /// own segment roots, see [`LeafShardBlocksInfo::try_from_bytes()`] for the layout.
    ///
    /// `bytes` must start at an 8-bytes boundary like in the collection, because padding after the
    /// header depends on their address. Only the structure is checked here, the rest is checked by
    /// [`Self::is_internally_consistent()`].
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    fn try_from_record(num_own_segment_roots: u8, mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let header;
        (header, bytes) = LeafShardHeader::try_from_bytes(bytes)?;

        bytes = align_to_and_ensure_zero_padding(bytes, Alignment::of::<u64>())?;

        let transactions_root;
        (transactions_root, bytes) = Blake3Hash::from_bytes(bytes)?;

        let own_segments = if num_own_segment_roots > 0 {
            let first_local_segment_index;
            (first_local_segment_index, bytes) = LocalSegmentIndex::from_bytes(bytes)?;

            let own_segment_roots;
            (own_segment_roots, bytes) =
                SegmentRoot::slice_from_bytes(bytes, usize::from(num_own_segment_roots))?;

            Some(OwnSegments::new(
                *first_local_segment_index,
                own_segment_roots,
            )?)
        } else {
            None
        };

        let info = Self {
            header,
            transactions_root,
            own_segments,
        };

        Some((info, bytes))
    }

    /// Create an instance from the bytes of an info, which an owned info stores.
    ///
    /// `bytes` do not need to be aligned, but padding in the layout depends on their address and
    /// must be present in full. The info is checked the same way as each block in
    /// [`LeafShardBlocksInfo::try_from_bytes()`].
    ///
    /// The layout is as follows:
    /// * number of own segment roots: u8
    /// * padding to 8-bytes boundary with zeroes
    /// * block header, padding, root of transactions and own segments, exactly as for each block in
    ///   `LeafShardBlocksInfo`
    ///
    /// Returns an instance and remaining bytes on success.
    #[cfg(feature = "alloc")]
    #[inline]
    fn try_from_standalone_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let num_own_segment_roots = *bytes.split_off_first()?;

        let bytes = align_to_and_ensure_zero_padding(bytes, Alignment::of::<u64>())?;

        let (info, remainder) = Self::try_from_record(num_own_segment_roots, bytes)?;

        if !info.is_internally_consistent() {
            return None;
        }

        Some((info, remainder))
    }

    /// Check leaf shard block info's internal consistency: the body root must match the header
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        // Also checks blocks without segments, whose body root has a zero leaf for segments
        leaf_shard_body_root(self.own_segments.as_ref(), self.transactions_root)
            == self.header.result.body_root
    }
}

/// Information about a collection of leaf shard blocks
#[derive(Debug, Copy, Clone)]
pub struct LeafShardBlocksInfo<'a> {
    num_blocks: u16,
    bytes: &'a [u8],
}

impl<'a> LeafShardBlocksInfo<'a> {
    /// Create an instance from provided bytes.
    ///
    /// `bytes` do not need to be aligned, but padding in the layout depends on their address and
    /// must be present in full.
    ///
    /// Blocks must be ordered by shard index, and blocks of the same shard by block number and by
    /// local segment index of own segments. The body root of each block must match its header.
    ///
    /// The layout is as follows:
    /// * number of blocks: u16 as unaligned little-endian bytes
    /// * for each block:
    ///   * number of own segment roots: u8
    /// * padding to 8-bytes boundary with zeroes
    /// * for each block:
    ///   * block header: LeafShardHeader
    ///   * padding to 8-bytes boundary with zeroes
    ///   * root of transactions: `Blake3Hash`
    ///   * local segment index of the first segment root (if any): `LocalSegmentIndex`
    ///   * concatenated own segment roots
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let num_blocks;
        (num_blocks, bytes) = bytes.split_first_chunk::<{ size_of::<u16>() }>()?;
        let num_blocks = u16::from_le_bytes(*num_blocks);

        let bytes_start = bytes;

        let counts = bytes.split_off(..usize::from(num_blocks) * size_of::<u8>())?;

        let mut remainder = align_to_and_ensure_zero_padding(bytes, Alignment::of::<u64>())?;

        for &num_own_segment_roots in counts {
            let leaf_shard_block;
            (leaf_shard_block, remainder) =
                LeafShardBlockInfo::try_from_record(num_own_segment_roots, remainder)?;

            if !leaf_shard_block.is_internally_consistent() {
                return None;
            }
        }

        let info = Self {
            num_blocks,
            bytes: &bytes_start[..bytes_start.len() - remainder.len()],
        };

        if !info.is_internally_consistent() {
            return None;
        }

        Some((info, remainder))
    }

    /// Check the order of leaf shard blocks, see [`Self::try_from_bytes()`].
    ///
    /// Internal consistency of each block is checked by
    /// [`LeafShardBlockInfo::is_internally_consistent()`].
    #[inline]
    fn is_internally_consistent(&self) -> bool {
        let mut last_leaf_shard_info = None::<(ShardIndex, BlockNumber, Option<LocalSegmentIndex>)>;

        self.iter().all(|leaf_shard_block| {
            let shard_index = leaf_shard_block.header.prefix.shard_index;

            // Ensure increasing order of shard indices, block numbers and local segment indices
            if let Some((
                last_leaf_shard_index,
                last_leaf_shard_block_number,
                last_leaf_shard_first_local_segment_index,
            )) = last_leaf_shard_info
            {
                match last_leaf_shard_index.cmp(&shard_index) {
                    cmp::Ordering::Less => {
                        last_leaf_shard_info.replace((
                            shard_index,
                            leaf_shard_block.header.prefix.number,
                            leaf_shard_block
                                .own_segments
                                .as_ref()
                                .map(|own_segments| own_segments.first_local_segment_index),
                        ));
                    }
                    cmp::Ordering::Equal => {
                        if last_leaf_shard_block_number >= leaf_shard_block.header.prefix.number {
                            return false;
                        }
                        if let Some(own_segments) = &leaf_shard_block.own_segments {
                            if let Some(last_leaf_shard_first_local_segment_index) =
                                last_leaf_shard_first_local_segment_index
                                && last_leaf_shard_first_local_segment_index
                                    >= own_segments.first_local_segment_index
                            {
                                return false;
                            }

                            last_leaf_shard_info.replace((
                                shard_index,
                                leaf_shard_block.header.prefix.number,
                                Some(own_segments.first_local_segment_index),
                            ));
                        } else {
                            last_leaf_shard_info.replace((
                                shard_index,
                                leaf_shard_block.header.prefix.number,
                                last_leaf_shard_first_local_segment_index,
                            ));
                        }
                    }
                    cmp::Ordering::Greater => {
                        return false;
                    }
                }
            } else {
                last_leaf_shard_info.replace((
                    shard_index,
                    leaf_shard_block.header.prefix.number,
                    leaf_shard_block
                        .own_segments
                        .as_ref()
                        .map(|own_segments| own_segments.first_local_segment_index),
                ));
            }

            true
        })
    }

    /// Iterator over leaf shard blocks in a collection
    #[inline]
    pub fn iter(
        &self,
    ) -> impl ExactSizeIterator<Item = LeafShardBlockInfo<'a>> + TrustedLen + use<'a> {
        let (counts, remainder) = self
            .bytes
            .split_at_checked(usize::from(self.num_blocks) * size_of::<u8>())
            .expect("Already checked in constructor; qed");
        let mut remainder = align_to_and_ensure_zero_padding(remainder, Alignment::of::<u64>())
            .expect("Already checked in constructor; qed");

        counts.iter().map(move |&num_own_segment_roots| {
            let leaf_shard_block;
            (leaf_shard_block, remainder) =
                LeafShardBlockInfo::try_from_record(num_own_segment_roots, remainder)
                    .expect("Already checked in constructor; qed");

            leaf_shard_block
        })
    }

    /// Number of leaf shard blocks
    #[inline(always)]
    pub const fn len(&self) -> usize {
        usize::from(self.num_blocks)
    }

    /// Returns `true` if there are no leaf shard blocks
    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.num_blocks == 0
    }

    /// Segments of leaf shard blocks with segments, with positions of their blocks among leaf
    /// shard blocks and their shard indices
    #[inline]
    fn leaf_shards_segments(
        &self,
    ) -> impl Iterator<Item = (u16, ShardIndex, OwnSegments<'a>)> + use<'a> {
        // Blocks come first, so positions never step past `u16::MAX`
        self.iter()
            .zip(0..)
            .filter_map(|(shard_block_info, position)| {
                shard_block_info.own_segments.map(|own_segments| {
                    (
                        position,
                        shard_block_info.header.prefix.shard_index,
                        own_segments,
                    )
                })
            })
    }

    /// Compute the root of segments of the leaf shard blocks info.
    ///
    /// Returns the default value for an empty collection of shard blocks.
    #[inline]
    pub fn segments_root(&self) -> Blake3Hash {
        compute_leaf_shards_segments_root(self.num_blocks, self.leaf_shards_segments())
            .expect("Positions are strictly increasing and smaller than the number of blocks; qed")
    }

    /// Compute the root of child block roots, which the header stores.
    ///
    /// Returns the default value for an empty collection of shard blocks.
    #[inline]
    pub fn headers_root(&self) -> Blake3Hash {
        let root =
            ChildLeafShardBlocksMerkleTree::compute_root_only::<{ u64::from(u16::MAX) }, _, _>(
                (),
                self.iter()
                    .map(|shard_block_info| **shard_block_info.header.root()),
            )
            .unwrap_or_default();

        Blake3Hash::new(root)
    }
}

/// Block body that corresponds to an intermediate shard
#[derive(Debug, Copy, Clone, Yokeable)]
// Prevent creation of potentially broken invariants externally
#[non_exhaustive]
pub struct IntermediateShardBody<'a> {
    /// Segments produced by this shard
    own_segments: Option<OwnSegments<'a>>,
    /// Leaf shard blocks
    leaf_shard_blocks: LeafShardBlocksInfo<'a>,
    /// All bytes of the body, which owned versions are created from
    #[cfg(feature = "alloc")]
    bytes: &'a [u8],
}

/// Size of the largest record of a leaf shard block in an intermediate shard body, see
/// [`LeafShardBlocksInfo::try_from_bytes()`] for the layout.
///
/// Records start at 8-byte boundaries, since the part in front of them is padded and everything
/// after the header is a multiple of 8 bytes, so the padding after the header depends only on its
/// size.
const MAX_LEAF_SHARD_BLOCK_RECORD_SIZE: u32 =
    // The largest leaf shard header, then padding to 8-bytes boundary
    LeafShardHeader::MAX_SIZE
        .next_multiple_of(u32::from(Alignment::of::<u64>().get()))
        // Root of transactions
        + <Blake3Hash as TrivialType>::SIZE
        // Local segment index of the first own segment root
        + LocalSegmentIndex::SIZE
        // As many own segment roots as a block can have
        + u32::from(u8::MAX) * <SegmentRoot as TrivialType>::SIZE;

impl<'a> GenericBlockBody<'a> for IntermediateShardBody<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::IntermediateShard;
    // Numbers of own segment roots and leaf shard blocks, then padding
    const MIN_SIZE: u32 =
        (u8::SIZE + u16::SIZE).next_multiple_of(u32::from(Alignment::of::<u64>().get()));
    const MAX_SIZE: u32 = (
        // Number of own segment roots
        u8::SIZE
            // Local segment index of the first own segment root
            + LocalSegmentIndex::SIZE
            // As many own segment roots as a body can have
            + u32::from(u8::MAX) * <SegmentRoot as TrivialType>::SIZE
            // Number of leaf shard blocks
            + u16::SIZE
            // Numbers of own segment roots of as many leaf shard blocks as a body can have
            + u32::from(u16::MAX) * u8::SIZE
    )
    // Padding to 8-bytes boundary
    .next_multiple_of(u32::from(Alignment::of::<u64>().get()))
        // The largest records of as many leaf shard blocks as a body can have
        + u32::from(u16::MAX) * MAX_LEAF_SHARD_BLOCK_RECORD_SIZE;

    #[cfg(feature = "alloc")]
    type Owned = OwnedIntermediateShardBody;

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }

    #[inline(always)]
    fn root(&self) -> Blake3Hash {
        self.root()
    }
}

// Unlike other bodies, the max size of intermediate shard bodies is exact, the largest block must
// still fit into `u32::MAX` bytes
const _: () = assert!(
    IntermediateShardHeader::MAX_SIZE
        .checked_add(IntermediateShardBody::MAX_SIZE)
        .is_some()
);

impl<'a> IntermediateShardBody<'a> {
    /// Create an instance from provided correctly aligned bytes.
    ///
    /// `bytes` must be 16-bytes aligned, as in owned bodies, because padding in the layout depends
    /// on the address of the bytes. Bodies longer than [`GenericBlockBody::MAX_SIZE`] bytes are
    /// rejected.
    ///
    /// The layout is as follows:
    /// * number of own segment roots: u8
    /// * local segment index of the first segment root (if any): unaligned `LocalSegmentIndex`
    /// * concatenated own segment roots
    /// * leaf shard blocks: LeafShardBlocksInfo
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        if !Alignment::MAX.is_slice_aligned(bytes) {
            return None;
        }

        let bytes_start = bytes;

        let num_own_segment_roots = usize::from(*bytes.split_off_first()?);

        let own_segments = if num_own_segment_roots > 0 {
            let first_local_segment_index;
            (first_local_segment_index, bytes) = Unaligned::<LocalSegmentIndex>::from_bytes(bytes)?;

            let own_segment_roots;
            (own_segment_roots, bytes) =
                SegmentRoot::slice_from_bytes(bytes, num_own_segment_roots)?;

            Some(OwnSegments::new(
                first_local_segment_index.as_inner(),
                own_segment_roots,
            )?)
        } else {
            None
        };

        let (leaf_shard_blocks, remainder) = LeafShardBlocksInfo::try_from_bytes(bytes)?;

        let bytes = &bytes_start[..bytes_start.len() - remainder.len()];
        // The max size is exact, so this only fails if it gets out of sync with the encoding.
        // Where `usize` is 32-bit, an owned body can't hold more than
        // `OwnedAlignedBuffer::MAX_CAPACITY` bytes either, which is not checked here,
        // `Self::to_owned()` panics on such bodies instead
        if !fits_into_max_size::<Self>(bytes.len()) {
            return None;
        }

        let body = Self {
            own_segments,
            leaf_shard_blocks,
            #[cfg(feature = "alloc")]
            bytes,
        };

        Some((body, remainder))
    }

    /// Segment roots produced by this shard
    #[inline(always)]
    pub fn own_segments(&self) -> Option<OwnSegments<'a>> {
        self.own_segments
    }

    /// Leaf shard blocks
    #[inline(always)]
    pub fn leaf_shard_blocks(&self) -> &LeafShardBlocksInfo<'a> {
        &self.leaf_shard_blocks
    }

    /// Create an owned version of this body.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedIntermediateShardBody {
        OwnedIntermediateShardBody::from_buffer(SharedAlignedBuffer::from_bytes(self.bytes)).expect(
            "The parser accepted these bytes at a 16-byte aligned address, as in the buffer; qed",
        )
    }

    /// Compute block body root
    #[inline]
    pub fn root(&self) -> Blake3Hash {
        self.root_with_leaf_shard_blocks_root(&self.leaf_shard_blocks.headers_root())
    }

    /// The same as [`Self::root()`], but with an already computed
    /// [`LeafShardBlocksInfo::headers_root()`], which is expensive to compute
    #[inline]
    pub(crate) fn root_with_leaf_shard_blocks_root(
        &self,
        leaf_shard_blocks_root: &Blake3Hash,
    ) -> Blake3Hash {
        intermediate_shard_body_root(
            self.own_segments.as_ref(),
            &self.leaf_shard_blocks.segments_root(),
            leaf_shard_blocks_root,
        )
    }
}

/// Collection of transactions
#[derive(Debug, Copy, Clone)]
pub struct Transactions<'a> {
    num_transactions: usize,
    bytes: &'a [u8],
}

impl<'a> Transactions<'a> {
    /// Create an instance from provided bytes.
    ///
    /// `bytes` do not need to be aligned, but padding in the layout depends on their address and
    /// must be present in full.
    ///
    /// The layout is as follows:
    /// * number of transactions: u32 as unaligned little-endian bytes
    /// * padding to 16-bytes boundary with zeroes
    /// * for each transaction
    ///   * transaction: Transaction
    ///   * padding to 16-bytes boundary with zeroes
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let num_transactions;
        (num_transactions, bytes) = bytes.split_first_chunk::<{ size_of::<u32>() }>()?;
        let num_transactions = usize::cast_from(u32::from_le_bytes(*num_transactions));

        let mut remainder = align_to_and_ensure_zero_padding(bytes, Alignment::MAX)?;
        let bytes_start = remainder;

        for _ in 0..num_transactions {
            (_, remainder) = Transaction::try_from_bytes(remainder)?;
            remainder = align_to_and_ensure_zero_padding(remainder, Alignment::MAX)?;
        }

        Some((
            Self {
                num_transactions,
                bytes: &bytes_start[..bytes_start.len() - remainder.len()],
            },
            remainder,
        ))
    }

    /// Iterator over transactions in a collection
    #[inline]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Transaction<'a>> + TrustedLen + use<'a> {
        let mut remainder = self.bytes;

        iter::repeat_with(move || {
            let transaction;
            (transaction, remainder) = Transaction::try_from_bytes(remainder)
                .expect("Already checked in constructor; qed");
            remainder = align_to_and_ensure_zero_padding(remainder, Alignment::MAX)
                .expect("Already checked in constructor; qed");

            transaction
        })
        .take(self.num_transactions)
    }

    /// Number of transactions
    #[inline(always)]
    pub const fn len(&self) -> usize {
        self.num_transactions
    }

    /// Returns `true` if there are no transactions
    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.num_transactions == 0
    }

    /// Compute the root of transactions.
    ///
    /// Returns the default value for an empty collection of transactions.
    #[inline]
    pub fn root(&self) -> Blake3Hash {
        let root = TransactionsMerkleTree::compute_root_only::<{ u64::from(u32::MAX) }, _, _>(
            (),
            self.iter().map(|transaction| ***transaction.hash()),
        )
        .unwrap_or_default();

        Blake3Hash::new(root)
    }
}

/// Block body that corresponds to a leaf shard
#[derive(Debug, Copy, Clone, Yokeable)]
// Prevent creation of potentially broken invariants externally
#[non_exhaustive]
pub struct LeafShardBody<'a> {
    /// Segments produced by this shard
    own_segments: Option<OwnSegments<'a>>,
    /// User transactions
    transactions: Transactions<'a>,
    /// All bytes of the body, which owned versions are created from
    #[cfg(feature = "alloc")]
    bytes: &'a [u8],
}

impl<'a> GenericBlockBody<'a> for LeafShardBody<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::LeafShard;
    // Numbers of own segment roots and transactions, then padding
    const MIN_SIZE: u32 = (u8::SIZE + u32::SIZE).next_multiple_of(u32::from(Alignment::MAX.get()));
    // Up to `u32::MAX` transactions of at least 16 bytes each alone exceed `u32::MAX` bytes, so the
    // bound leaves room for the largest header
    const MAX_SIZE: u32 = u32::MAX - LeafShardHeader::MAX_SIZE;

    #[cfg(feature = "alloc")]
    type Owned = OwnedLeafShardBody;

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }

    #[inline(always)]
    fn root(&self) -> Blake3Hash {
        self.root()
    }
}

impl<'a> LeafShardBody<'a> {
    /// Create an instance from provided correctly aligned bytes.
    ///
    /// `bytes` must be 16-bytes aligned, as in owned bodies, because padding in the layout depends
    /// on the address of the bytes. Bodies longer than [`GenericBlockBody::MAX_SIZE`] bytes are
    /// rejected.
    ///
    /// The layout is as follows:
    /// * number of own segment roots: u8
    /// * local segment index of the first segment root (if any): unaligned `LocalSegmentIndex`
    /// * concatenated own segment roots
    /// * transactions: Transactions
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        if !Alignment::MAX.is_slice_aligned(bytes) {
            return None;
        }

        let bytes_start = bytes;

        let num_own_segment_roots = usize::from(*bytes.split_off_first()?);

        let own_segments = if num_own_segment_roots > 0 {
            let first_local_segment_index;
            (first_local_segment_index, bytes) = Unaligned::<LocalSegmentIndex>::from_bytes(bytes)?;

            let own_segment_roots;
            (own_segment_roots, bytes) =
                SegmentRoot::slice_from_bytes(bytes, num_own_segment_roots)?;

            Some(OwnSegments::new(
                first_local_segment_index.as_inner(),
                own_segment_roots,
            )?)
        } else {
            None
        };

        let (transactions, remainder) = Transactions::try_from_bytes(bytes)?;

        let bytes = &bytes_start[..bytes_start.len() - remainder.len()];
        // Transactions alone can exceed the max size. Where `usize` is 32-bit, an owned body can't
        // hold more than `OwnedAlignedBuffer::MAX_CAPACITY` bytes either, which is not checked
        // here, `Self::to_owned()` panics on such bodies instead
        if !fits_into_max_size::<Self>(bytes.len()) {
            return None;
        }

        let body = Self {
            own_segments,
            transactions,
            #[cfg(feature = "alloc")]
            bytes,
        };

        Some((body, remainder))
    }

    /// Segment roots produced by this shard
    #[inline(always)]
    pub fn own_segments(&self) -> Option<OwnSegments<'a>> {
        self.own_segments
    }

    /// User transactions
    #[inline(always)]
    pub fn transactions(&self) -> &Transactions<'a> {
        &self.transactions
    }

    /// Create an owned version of this body.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedLeafShardBody {
        OwnedLeafShardBody::from_buffer(SharedAlignedBuffer::from_bytes(self.bytes)).expect(
            "The parser accepted these bytes at a 16-byte aligned address, as in the buffer; qed",
        )
    }

    /// Compute block body root
    #[inline]
    pub fn root(&self) -> Blake3Hash {
        leaf_shard_body_root(self.own_segments.as_ref(), &self.transactions.root())
    }
}

/// Block body that together with [`BlockHeader`] form a [`Block`]
///
/// [`BlockHeader`]: crate::block::header::BlockHeader
/// [`Block`]: crate::block::Block
#[derive(Debug, Copy, Clone, From)]
pub enum BlockBody<'a> {
    /// Block body corresponds to the beacon chain
    BeaconChain(BeaconChainBody<'a>),
    /// Block body corresponds to an intermediate shard
    IntermediateShard(IntermediateShardBody<'a>),
    /// Block body corresponds to a leaf shard
    LeafShard(LeafShardBody<'a>),
}

impl<'a> BlockBody<'a> {
    /// Try to create a new instance from provided bytes for the provided shard index.
    ///
    /// `bytes` must be 16-bytes aligned. Bodies longer than [`GenericBlockBody::MAX_SIZE`] bytes
    /// are rejected.
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8], shard_kind: RealShardKind) -> Option<(Self, &'a [u8])> {
        match shard_kind {
            RealShardKind::BeaconChain => {
                let (body, remainder) = BeaconChainBody::try_from_bytes(bytes)?;
                Some((Self::BeaconChain(body), remainder))
            }
            RealShardKind::IntermediateShard => {
                let (body, remainder) = IntermediateShardBody::try_from_bytes(bytes)?;
                Some((Self::IntermediateShard(body), remainder))
            }
            RealShardKind::LeafShard => {
                let (body, remainder) = LeafShardBody::try_from_bytes(bytes)?;
                Some((Self::LeafShard(body), remainder))
            }
        }
    }

    /// Create an owned version of this body.
    ///
    /// # Panics
    /// Where `usize` is 32-bit, if the body is longer than [`OwnedAlignedBuffer::MAX_CAPACITY`]
    ///
    /// [`OwnedAlignedBuffer::MAX_CAPACITY`]: ab_aligned_buffer::OwnedAlignedBuffer::MAX_CAPACITY
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedBlockBody {
        match self {
            Self::BeaconChain(body) => body.to_owned().into(),
            Self::IntermediateShard(body) => body.to_owned().into(),
            Self::LeafShard(body) => body.to_owned().into(),
        }
    }

    /// Compute block body root.
    ///
    /// Block body hash is actually a Merkle Tree Root. The leaves are derived from individual
    /// fields this enum in the declaration order.
    #[inline]
    pub fn root(&self) -> Blake3Hash {
        match self {
            Self::BeaconChain(body) => body.root(),
            Self::IntermediateShard(body) => body.root(),
            Self::LeafShard(body) => body.root(),
        }
    }
}
