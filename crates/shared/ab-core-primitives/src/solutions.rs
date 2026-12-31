//! Solutions-related data structures and functions.

#[cfg(all(test, feature = "alloc"))]
mod tests;

use crate::block::header::{BlockHeaderSeal, BlockHeaderSealType};
use crate::block::{BlockNumber, BlockRoot};
use crate::farm_commitments::{SealKeyHashingKeys, ShardMembershipCommitmentChain};
use crate::hashes::Blake3Hash;
use crate::pieces::{PieceOffset, Record, RecordChunk, RecordProof, RecordRoot, SegmentProof};
use crate::pos::{PosProof, PosSeed};
use crate::pot::{PotOutput, SlotNumber};
use crate::replot_schedule::{ReplotPositionKey, SectorValidityError};
use crate::sectors::{SBucket, SectorId, SectorIndex, SectorSlotChallenge};
use crate::segments::{
    HistorySize, LocalSegmentIndex, SegmentIndex, SegmentRoot, SuperSegmentRoot,
};
use crate::shard::{NumShards, RealShardKind, ShardIndex, ShardKind};
use crate::trees::ShardMembershipCommitmentsMerkleTree;
use crate::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_blake3::{KEY_LEN, single_block_keyed_hash};
use ab_io_type::trivial_type::TrivialType;
use ab_merkle_tree::blake3::BalancedMerkleTree;
use blake3::{Hash, OUT_LEN};
use cast_as::CastFrom;
use core::fmt;
use core::simd::Simd;
use derive_more::{AsMut, AsRef, Deref, DerefMut, Display, From, Into};
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, Input, MaxEncodedLen};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "serde")]
use serde::{Deserializer, Serializer};
#[cfg(feature = "serde")]
use serde_big_array::BigArray;
use transparent_wrapper::TransparentWrapper;

/// Solution distance
#[derive(
    Debug, Display, Default, Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Hash, From, Into,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[repr(C)]
pub struct SolutionDistance(u64);

impl SolutionDistance {
    /// Maximum value
    pub const MAX: Self = Self(u64::MAX / 2);

    // TODO: Remove once `From` is stable
    /// Create a new instance
    #[inline(always)]
    pub const fn from_u64(n: u64) -> Self {
        Self(n)
    }

    /// Calculate solution distance for given parameters.
    ///
    /// Typically used as a primitive to check whether solution distance is within solution range
    /// (see [`Self::is_within()`]).
    pub fn calculate(
        global_challenge: &Blake3Hash,
        chunk: &[u8; 32],
        sector_slot_challenge: &SectorSlotChallenge,
    ) -> Self {
        let audit_chunk = single_block_keyed_hash(sector_slot_challenge, chunk)
            .expect("Less than a single block worth of bytes; qed");
        let audit_chunk = u64::from_le_bytes(audit_chunk.as_chunks().0[0]);
        let global_challenge = u64::from_le_bytes(global_challenge.as_chunks().0[0]);

        // The smaller one of the distances in both directions
        Self(
            global_challenge
                .wrapping_sub(audit_chunk)
                .min(audit_chunk.wrapping_sub(global_challenge)),
        )
    }

    /// Check if solution distance is within the provided solution range
    pub const fn is_within(self, solution_range: SolutionRange) -> bool {
        self.0 <= u64::from(solution_range) / 2
    }
}

/// Solution range, at least [`Self::MIN`].
///
/// Parsing, SCALE decoding and deserialization reject smaller values.
#[derive(Debug, Display, Copy, Clone, Ord, PartialOrd, Eq, PartialEq, Hash, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize))]
#[repr(C)]
#[trivial_type(validate = Self::is_valid)]
pub struct SolutionRange(u64);

#[cfg(feature = "scale-codec")]
impl Decode for SolutionRange {
    fn decode<I>(input: &mut I) -> Result<Self, parity_scale_codec::Error>
    where
        I: Input,
    {
        let solution_range = Decode::decode(input)
            .map_err(|error| error.chain("Could not decode `SolutionRange`"))?;

        Self::new(solution_range).ok_or_else(|| "Invalid `SolutionRange`".into())
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for SolutionRange {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::new(u64::deserialize(deserializer)?)
            .ok_or_else(|| serde::de::Error::custom("Invalid `SolutionRange`"))
    }
}

const impl From<SolutionRange> for u64 {
    #[inline(always)]
    fn from(value: SolutionRange) -> Self {
        value.0
    }
}

impl SolutionRange {
    /// Size in bytes
    pub const SIZE: usize = size_of::<u64>();
    /// Minimum value
    pub const MIN: Self = Self(1);
    /// Maximum value
    pub const MAX: Self = Self(u64::MAX);

    /// Create a new instance, returns `None` if `solution_range` is below [`Self::MIN`]
    #[inline(always)]
    pub const fn new(solution_range: u64) -> Option<Self> {
        let solution_range = Self(solution_range);
        if solution_range.is_valid() {
            Some(solution_range)
        } else {
            None
        }
    }

    #[cfg_attr(
        target_pointer_width = "64",
        expect(
            clippy::trivially_copy_pass_by_ref,
            reason = "`validate` functions take a reference"
        )
    )]
    #[inline(always)]
    const fn is_valid(&self) -> bool {
        self.0 >= Self::MIN.0
    }

    /// Computes the following:
    /// ```text
    /// MAX * slot_probability / chunks * s_buckets / pieces
    /// ```
    ///
    /// The result is at least [`Self::MIN`]
    #[inline]
    pub const fn from_pieces(pieces: u64, slot_probability: (u64, u64)) -> Self {
        let solution_range = u64::MAX
            // Account for slot probability
            / slot_probability.1 * slot_probability.0
            // Now take the probability of hitting occupied s-bucket in a piece into account
            / u64::cast_from(Record::NUM_CHUNKS)
            * u64::cast_from(Record::NUM_S_BUCKETS);

        // Take the number of pieces into account
        Self::new(solution_range / pieces).unwrap_or(Self::MIN)
    }

    /// Computes the following:
    /// ```text
    /// MAX * slot_probability / chunks * s_buckets / solution_range
    /// ```
    #[inline]
    pub const fn to_pieces(self, slot_probability: (u64, u64)) -> u64 {
        let pieces = u64::MAX
            // Account for slot probability
            / slot_probability.1 * slot_probability.0
            // Now take the probability of hitting occupied s-bucket in sector into account
            / u64::cast_from(Record::NUM_CHUNKS)
            * u64::cast_from(Record::NUM_S_BUCKETS);

        // Take solution range into account
        pieces / self.0
    }

    /// Expands the global solution range to a solution range that corresponds to a leaf shard.
    ///
    /// Global solution range is updated based on the beacon chain information, while a farmer also
    /// creates intermediate shard and leaf shard solutions with a wider solution range.
    #[inline]
    pub const fn to_leaf_shard(self, num_shards: NumShards) -> Self {
        Self(
            self.0
                .saturating_mul(u64::from(num_shards.leaf_shards().get())),
        )
    }

    /// Expands the global solution range to a solution range that corresponds to an intermediate
    /// shard
    #[inline]
    pub const fn to_intermediate_shard(self, num_shards: NumShards) -> Self {
        Self(
            self.0
                .saturating_mul(u64::from(num_shards.intermediate_shards().get())),
        )
    }

    /// Derives a future solution range from a retarget interval that took `slots_in_interval` slots
    /// with this solution range, the result is at least [`Self::MIN`]
    #[inline]
    pub fn derive_next(
        self,
        slots_in_interval: SlotNumber,
        slot_probability: (u64, u64),
        retarget_interval: BlockNumber,
    ) -> Self {
        // The idea here is to keep block production at the same pace while space pledged on the
        // network changes. For this, we adjust the solution range of the interval according to
        // actual and expected number of blocks per retarget interval.
        //
        // Below is code analogous to the following, but without using floats:
        // ```rust
        // let actual_slots_per_block = slots_in_interval as f64 / retarget_interval as f64;
        // let expected_slots_per_block =
        //     slot_probability.1 as f64 / slot_probability.0 as f64;
        // let adjustment_factor =
        //     (actual_slots_per_block / expected_slots_per_block).clamp(0.25, 4.0);
        //
        // next_solution_range =
        //     (interval_solution_range as f64 * adjustment_factor).round() as u64;
        // ```
        let interval_solution_range = self.0;
        let next_solution_range = u64::try_from(
            u128::from(interval_solution_range)
                .saturating_mul(u128::from(slots_in_interval))
                .saturating_mul(u128::from(slot_probability.0))
                / u128::from(u64::from(retarget_interval))
                / u128::from(slot_probability.1),
        );

        let next_solution_range = next_solution_range.unwrap_or(u64::MAX).clamp(
            interval_solution_range / 4,
            interval_solution_range.saturating_mul(4),
        );

        Self::new(next_solution_range).unwrap_or(Self::MIN)
    }
}

// Quick test to ensure the functions above are the inverse of each other
const {
    assert!(SolutionRange::from_pieces(1, (1, 6)).to_pieces((1, 6)) == 1);
    assert!(SolutionRange::from_pieces(3, (1, 6)).to_pieces((1, 6)) == 3);
    assert!(SolutionRange::from_pieces(5, (1, 6)).to_pieces((1, 6)) == 5);
    // So much space that the result would be zero otherwise
    assert!(u64::from(SolutionRange::from_pieces(u64::MAX, (1, 6))) == 1);
}

/// Proof for chunk contained within a record.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Deref, DerefMut, From, Into, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct ChunkProof([[u8; OUT_LEN]; ChunkProof::NUM_HASHES]);

impl fmt::Debug for ChunkProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[")?;
        for hash in self.0 {
            for byte in hash {
                write!(f, "{byte:02x}")?;
            }
            write!(f, ", ")?;
        }
        write!(f, "]")?;
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ChunkProofBinary(#[serde(with = "BigArray")] [[u8; OUT_LEN]; ChunkProof::NUM_HASHES]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize, TransparentWrapper)]
#[serde(transparent)]
#[repr(transparent)]
struct ChunkProofHexHash(#[serde(with = "hex")] [u8; OUT_LEN]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ChunkProofHex([ChunkProofHexHash; ChunkProof::NUM_HASHES]);

#[cfg(feature = "serde")]
impl Serialize for ChunkProof {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            ChunkProofHex(<[ChunkProofHexHash; Self::NUM_HASHES]>::wrap(self.0))
                .serialize(serializer)
        } else {
            ChunkProofBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ChunkProof {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            ChunkProofHex::deserialize(deserializer)?.0.peel()
        } else {
            ChunkProofBinary::deserialize(deserializer)?.0
        }))
    }
}

impl Default for ChunkProof {
    #[inline]
    fn default() -> Self {
        Self([[0; OUT_LEN]; _])
    }
}

impl AsRef<[u8]> for ChunkProof {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0.as_flattened()
    }
}

impl AsMut<[u8]> for ChunkProof {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_flattened_mut()
    }
}

impl ChunkProof {
    /// Size of chunk proof in bytes.
    pub const SIZE: usize = OUT_LEN * Self::NUM_HASHES;
    const NUM_HASHES: usize = usize::cast_from(Record::NUM_S_BUCKETS.ilog2());
}

/// Solution verification errors
#[derive(Debug, Eq, PartialEq, thiserror::Error)]
pub enum SolutionVerifyError {
    /// Seal doesn't recover a seal key commitments root, see
    /// [`BlockHeaderSeal::seal_key_commitments_root()`]
    #[error("Seal doesn't recover a seal key commitments root")]
    InvalidSeal,
    /// Invalid piece offset
    #[error("Piece verification failed")]
    InvalidPieceOffset {
        /// Index of the piece that failed verification
        piece_offset: u16,
        /// How many pieces one sector is supposed to contain (max)
        max_pieces_in_sector: u16,
    },
    /// History size is in the future
    #[error("History size {solution} is in the future, current is {current}")]
    FutureHistorySize {
        /// Current history size
        current: HistorySize,
        /// History size solution was created for
        solution: HistorySize,
    },
    /// Sector is not valid under the replot schedule
    #[error("Sector is not valid under the replot schedule: {error}")]
    InvalidSector {
        /// Sector validity error
        error: SectorValidityError,
    },
    /// Segment of the piece the sector requires is not in the super segment
    #[error(
        "Segment {segment_index} is not in the super segment with max segment index \
        {max_segment_index} and {num_segments} segments"
    )]
    PieceSegmentNotInSuperSegment {
        /// Segment index of the piece the sector requires at the piece offset
        segment_index: SegmentIndex,
        /// Max index of the segment in the super segment
        max_segment_index: SegmentIndex,
        /// Number of segments in the super segment
        num_segments: u32,
    },
    /// Record does not belong to the segment
    #[error("Record does not belong to the segment")]
    RecordNotInSegment,
    /// Segment doesn't belong to the super segment
    #[error("Segment doesn't belong to the super segment")]
    SegmentNotInSuperSegment,
    /// Solution is outside the solution range
    #[error("Solution distance {solution_distance} is outside of solution range {solution_range}")]
    OutsideSolutionRange {
        /// Solution range
        solution_range: SolutionRange,
        /// Solution distance
        solution_distance: SolutionDistance,
    },
    /// Invalid proof of space
    #[error("Invalid proof of space")]
    InvalidProofOfSpace,
    /// Invalid input shard
    #[error("Invalid input shard {shard_index} ({shard_kind:?})")]
    InvalidInputShard {
        /// Input shard index
        shard_index: ShardIndex,
        /// Input shard kind
        shard_kind: Option<ShardKind>,
    },
    /// Invalid solution shard
    #[error(
        "Invalid solution shard {solution_shard_index} (parent {solution_parent_shard_index:?}), \
        expected shard {expected_shard_index} ({expected_shard_kind:?})"
    )]
    InvalidSolutionShard {
        /// Solution shard index
        solution_shard_index: ShardIndex,
        /// Solution shard index
        solution_parent_shard_index: Option<ShardIndex>,
        /// Expected shard index
        expected_shard_index: ShardIndex,
        /// Expected shard kind
        expected_shard_kind: RealShardKind,
    },
    /// Invalid chunk proof
    #[error("Invalid chunk proof")]
    InvalidChunkProof,
}

/// Parameters for stateless solution verification.
///
/// These only include the information contained in the block itself and values derived from
/// earlier blocks that don't require its parent to be imported, meaning verification of different
/// blocks can be done concurrently.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
pub struct SolutionVerifyStatelessParams {
    /// Shard for which the solution is built
    pub shard_index: ShardIndex,
    /// Proof of time for which solution is built
    pub proof_of_time: PotOutput,
    /// Solution range
    pub solution_range: SolutionRange,
    /// Shard membership entropy
    pub shard_membership_entropy: ShardMembershipEntropy,
    /// The number of shards in the network
    pub num_shards: NumShards,
}

/// Parameters for checking piece validity used in a solution
#[derive(Debug, Clone)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
pub struct SolutionVerifyPieceParams {
    /// How many pieces one sector is supposed to contain (max)
    pub max_pieces_in_sector: u16,
    /// Root of the super segment that contains the segment of the piece the sector requires at the
    /// piece offset, see [`SectorId::derive_piece_index()`]
    pub super_segment_root: SuperSegmentRoot,
    /// Number of segments in the super segment
    pub num_segments: u32,
    /// Max index of the segment in the super segment
    pub max_segment_index: SegmentIndex,
    /// Number of latest archived segments that are considered "recent history"
    pub recent_segments: HistorySize,
    /// Fraction of pieces from the "recent history" (`recent_segments`) in each sector
    pub recent_history_fraction: (HistorySize, HistorySize),
    /// Current size of the history
    pub current_history_size: HistorySize,
}

/// Parameters for full solution verification
#[derive(Debug, Clone)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
pub struct SolutionVerifyFullParams {
    /// Parameters for stateless solution verification
    pub stateless: SolutionVerifyStatelessParams,
    /// Parameters for checking piece validity used in a solution
    pub piece: SolutionVerifyPieceParams,
}

/// Proof-of-Space verifier to be used in [`Solution::verify_full()`]
pub trait SolutionPosVerifier {
    /// Check whether proof created earlier is valid
    fn is_proof_valid(seed: &PosSeed, s_bucket: SBucket, proof: &PosProof) -> bool;
}

/// Entropy used for shard membership assignment
#[derive(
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
#[repr(C)]
pub struct ShardMembershipEntropy([u8; ShardMembershipEntropy::SIZE]);

impl fmt::Display for ShardMembershipEntropy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipEntropyBinary([u8; ShardMembershipEntropy::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipEntropyHex(#[serde(with = "hex")] [u8; ShardMembershipEntropy::SIZE]);

#[cfg(feature = "serde")]
impl Serialize for ShardMembershipEntropy {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            ShardMembershipEntropyHex(self.0).serialize(serializer)
        } else {
            ShardMembershipEntropyBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ShardMembershipEntropy {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            ShardMembershipEntropyHex::deserialize(deserializer)?.0
        } else {
            ShardMembershipEntropyBinary::deserialize(deserializer)?.0
        }))
    }
}

impl fmt::Debug for ShardMembershipEntropy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl AsRef<[u8]> for ShardMembershipEntropy {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl AsMut<[u8]> for ShardMembershipEntropy {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl ShardMembershipEntropy {
    /// Size in bytes
    pub const SIZE: usize = PotOutput::SIZE;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// Farm commitments root, a commitment of a farm.
///
/// Every sector of the farm is bound to it through [`SectorId`], whatever history size it is
/// plotted at, and it keys the derivation of the shard the farm is assigned to in every shard
/// rotation. It commits to the shard membership commitments and seal key commitments of the farm,
/// see [`Self::derive()`].
#[derive(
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
#[repr(C)]
pub struct FarmCommitmentsRoot([u8; FarmCommitmentsRoot::SIZE]);

impl fmt::Display for FarmCommitmentsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct FarmCommitmentsRootBinary([u8; FarmCommitmentsRoot::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct FarmCommitmentsRootHex(#[serde(with = "hex")] [u8; FarmCommitmentsRoot::SIZE]);

#[cfg(feature = "serde")]
impl Serialize for FarmCommitmentsRoot {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            FarmCommitmentsRootHex(self.0).serialize(serializer)
        } else {
            FarmCommitmentsRootBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for FarmCommitmentsRoot {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            FarmCommitmentsRootHex::deserialize(deserializer)?.0
        } else {
            FarmCommitmentsRootBinary::deserialize(deserializer)?.0
        }))
    }
}

impl fmt::Debug for FarmCommitmentsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl AsRef<[u8]> for FarmCommitmentsRoot {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl AsMut<[u8]> for FarmCommitmentsRoot {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl From<Hash> for FarmCommitmentsRoot {
    #[inline(always)]
    fn from(value: Hash) -> Self {
        Self(*value.as_bytes())
    }
}

impl FarmCommitmentsRoot {
    /// Size in bytes
    pub const SIZE: usize = 32;
    /// Key of the hash that derives farm commitments roots
    pub(crate) const KEY: [u8; KEY_LEN] = ab_blake3::const_hash(b"farm-commitments-root");

    /// Derive the farm commitments root from the roots of the shard membership commitments tree
    /// and the seal key commitments tree of seal keys of `seal_type`.
    ///
    /// The farm commitments root commits to the shard membership commitments and seal key
    /// commitments of the farm. The seal type is committed to as well, so a farm commitments root
    /// can't be opened with seals of two different types.
    #[inline]
    pub fn derive(
        shard_membership_commitments_root: &ShardMembershipCommitmentsRoot,
        seal_key_commitments_root: &[u8; WotsPlusCSealPublicKey::SIZE],
        seal_type: BlockHeaderSealType,
    ) -> Self {
        let mut input = [0; ShardMembershipCommitmentsRoot::SIZE
            + WotsPlusCSealPublicKey::SIZE
            + size_of::<BlockHeaderSealType>()];
        let (shard_membership_commitments_root_bytes, input_rest) =
            input.split_at_mut(ShardMembershipCommitmentsRoot::SIZE);
        let (seal_key_commitments_root_bytes, seal_type_bytes) =
            input_rest.split_at_mut(WotsPlusCSealPublicKey::SIZE);
        shard_membership_commitments_root_bytes
            .copy_from_slice(shard_membership_commitments_root.as_bytes());
        seal_key_commitments_root_bytes.copy_from_slice(seal_key_commitments_root);
        seal_type_bytes.copy_from_slice(seal_type.as_bytes());

        Self(
            single_block_keyed_hash(&Self::KEY, &input)
                .expect("Less than a single block worth of bytes; qed"),
        )
    }

    /// Create a new instance
    #[inline(always)]
    pub const fn new(hash: [u8; Self::SIZE]) -> Self {
        Self(hash)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// Shard membership commitment of a farm for one shard rotation, a value of one of its shard
/// membership commitment chains
#[derive(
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
#[repr(C)]
pub struct ShardMembershipCommitment([u8; ShardMembershipCommitment::SIZE]);

impl fmt::Display for ShardMembershipCommitment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentBinary([u8; ShardMembershipCommitment::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentHex(#[serde(with = "hex")] [u8; ShardMembershipCommitment::SIZE]);

#[cfg(feature = "serde")]
impl Serialize for ShardMembershipCommitment {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            ShardMembershipCommitmentHex(self.0).serialize(serializer)
        } else {
            ShardMembershipCommitmentBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ShardMembershipCommitment {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            ShardMembershipCommitmentHex::deserialize(deserializer)?.0
        } else {
            ShardMembershipCommitmentBinary::deserialize(deserializer)?.0
        }))
    }
}

impl fmt::Debug for ShardMembershipCommitment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl AsRef<[u8]> for ShardMembershipCommitment {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl AsMut<[u8]> for ShardMembershipCommitment {
    #[inline(always)]
    fn as_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

impl ShardMembershipCommitment {
    /// Size in bytes, which is also the size of chain ends and nodes of the shard membership
    /// commitments tree
    pub const SIZE: usize = 16;
    /// Number of shard membership commitment chains, which is the number of leaves of the shard
    /// membership commitments tree
    pub const NUM_CHAINS: usize = 2usize.pow(8);
    /// Number of shard membership commitments in a shard membership commitment chain, not counting
    /// its chain end
    pub const CHAIN_LENGTH: u16 = 2u16.pow(10);

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// Root of the shard membership commitments tree of a farm.
///
/// Identifies the farm, and the keys of its seal key commitments are derived from it, see
/// [`SealKeyHashingKeys`].
#[derive(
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
    Deref,
    TrivialType,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct ShardMembershipCommitmentsRoot([u8; ShardMembershipCommitmentsRoot::SIZE]);

impl fmt::Display for ShardMembershipCommitmentsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentsRootBinary([u8; ShardMembershipCommitmentsRoot::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentsRootHex(
    #[serde(with = "hex")] [u8; ShardMembershipCommitmentsRoot::SIZE],
);

#[cfg(feature = "serde")]
impl Serialize for ShardMembershipCommitmentsRoot {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            ShardMembershipCommitmentsRootHex(self.0).serialize(serializer)
        } else {
            ShardMembershipCommitmentsRootBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ShardMembershipCommitmentsRoot {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            ShardMembershipCommitmentsRootHex::deserialize(deserializer)?.0
        } else {
            ShardMembershipCommitmentsRootBinary::deserialize(deserializer)?.0
        }))
    }
}

impl fmt::Debug for ShardMembershipCommitmentsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl ShardMembershipCommitmentsRoot {
    /// Size in bytes
    pub const SIZE: usize = ShardMembershipCommitment::SIZE;

    /// Create a new instance
    #[inline(always)]
    pub const fn new(root: [u8; Self::SIZE]) -> Self {
        Self(root)
    }

    /// Get internal representation
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }
}

/// Proof of a shard membership commitment chain end in the shard membership commitments tree
#[derive(Copy, Clone, Eq, PartialEq, Hash, Deref, DerefMut, From, Into, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct ShardMembershipCommitmentProof(
    [[u8; ShardMembershipCommitment::SIZE]; ShardMembershipCommitmentProof::NUM_HASHES],
);

impl fmt::Debug for ShardMembershipCommitmentProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[")?;
        for hash in self.0 {
            for byte in hash {
                write!(f, "{byte:02x}")?;
            }
            write!(f, ", ")?;
        }
        write!(f, "]")?;
        Ok(())
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentProofBinary(
    [[u8; ShardMembershipCommitment::SIZE]; ShardMembershipCommitmentProof::NUM_HASHES],
);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize, TransparentWrapper)]
#[serde(transparent)]
#[repr(transparent)]
struct ShardMembershipCommitmentProofHexHash(
    #[serde(with = "hex")] [u8; ShardMembershipCommitment::SIZE],
);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct ShardMembershipCommitmentProofHex(
    [ShardMembershipCommitmentProofHexHash; ShardMembershipCommitmentProof::NUM_HASHES],
);

#[cfg(feature = "serde")]
impl Serialize for ShardMembershipCommitmentProof {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            ShardMembershipCommitmentProofHex(
                <[ShardMembershipCommitmentProofHexHash; Self::NUM_HASHES]>::wrap(self.0)
            )
            .serialize(serializer)
        } else {
            ShardMembershipCommitmentProofBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for ShardMembershipCommitmentProof {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            ShardMembershipCommitmentProofHex::deserialize(deserializer)?
                .0
                .peel()
        } else {
            ShardMembershipCommitmentProofBinary::deserialize(deserializer)?.0
        }))
    }
}

impl Default for ShardMembershipCommitmentProof {
    #[inline]
    fn default() -> Self {
        Self([[0; ShardMembershipCommitment::SIZE]; _])
    }
}

impl AsRef<[u8]> for ShardMembershipCommitmentProof {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0.as_flattened()
    }
}

impl AsMut<[u8]> for ShardMembershipCommitmentProof {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_flattened_mut()
    }
}

impl ShardMembershipCommitmentProof {
    /// Size of shard membership commitment proof in bytes
    pub const SIZE: usize = ShardMembershipCommitment::SIZE * Self::NUM_HASHES;
    const NUM_HASHES: usize = usize::cast_from(ShardMembershipCommitment::NUM_CHAINS.ilog2());
}

/// Index of a shard rotation.
///
/// Farms are assigned to shards for one rotation at a time, and there is a single rotation for the
/// whole system. The index is derived from the beacon chain block whose proof of time provides
/// shard membership entropy, so whatever mechanism provides the entropy to a verifier also
/// provides the index, for blocks of all chains. Rotation 0 is longer than others and uses the
/// entropy of the genesis block.
///
/// The index also determines which shard membership commitment of a farm is revealed during the
/// rotation, see [`Self::shard_membership_commitment_chain_index()`] and
/// [`Self::shard_membership_commitment_index()`].
#[derive(
    Debug, Display, Default, Copy, Clone, Hash, Ord, PartialOrd, Eq, PartialEq, TrivialType,
)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[repr(C)]
pub struct ShardRotationIndex(u64);

const impl From<u64> for ShardRotationIndex {
    #[inline(always)]
    fn from(value: u64) -> Self {
        Self(value)
    }
}

const impl From<ShardRotationIndex> for u64 {
    #[inline(always)]
    fn from(value: ShardRotationIndex) -> Self {
        value.0
    }
}

impl ShardRotationIndex {
    /// The first rotation
    pub const ZERO: Self = Self(0);

    /// Rotation of the beacon chain block `block_number`.
    ///
    /// Rotations start every `shard_rotation_interval` blocks, delayed by `shard_rotation_delay`
    /// blocks after the block that provides their entropy, so blocks before
    /// `shard_rotation_interval + shard_rotation_delay` are all in rotation 0.
    #[inline(always)]
    pub const fn from_block_number(
        block_number: BlockNumber,
        shard_rotation_interval: BlockNumber,
        shard_rotation_delay: BlockNumber,
    ) -> Self {
        Self(
            u64::from(block_number.saturating_sub(shard_rotation_delay))
                / u64::from(shard_rotation_interval),
        )
    }

    /// Number of the beacon chain block whose proof of time provides shard membership entropy for
    /// this rotation.
    ///
    /// Saturates for indices that no block number maps to, there is no such block then.
    #[inline(always)]
    pub const fn entropy_source_block_number(
        self,
        shard_rotation_interval: BlockNumber,
    ) -> BlockNumber {
        BlockNumber::from(self.0.saturating_mul(u64::from(shard_rotation_interval)))
    }

    /// Index of the shard membership commitment chain whose shard membership commitment is revealed
    /// in this rotation.
    ///
    /// Every chain is used for [`ShardMembershipCommitment::CHAIN_LENGTH`] consecutive rotations,
    /// after [`ShardMembershipCommitment::NUM_CHAINS`] chains it wraps around to the first chain.
    #[inline(always)]
    pub const fn shard_membership_commitment_chain_index(self) -> u8 {
        let num_chains = u64::cast_from(ShardMembershipCommitment::NUM_CHAINS);
        let Ok(chain_index) =
            u8::try_from(self.0 / u64::from(ShardMembershipCommitment::CHAIN_LENGTH) % num_chains)
        else {
            panic!("Remainder is below the number of chains, which fits into `u8`; qed");
        };
        chain_index
    }

    /// Index in its chain of the shard membership commitment revealed in this rotation, see
    /// [`Self::shard_membership_commitment_chain_index()`].
    ///
    /// Later rotations reveal earlier values of the chain: the first rotation of a chain reveals
    /// its last value `ShardMembershipCommitment::CHAIN_LENGTH - 1`, which is hashed once to get
    /// the chain end, and the last rotation of a chain reveals value 0.
    #[inline(always)]
    pub const fn shard_membership_commitment_index(self) -> u16 {
        let Ok(rotation_in_chain) =
            u16::try_from(self.0 % u64::from(ShardMembershipCommitment::CHAIN_LENGTH))
        else {
            panic!("Remainder is below the chain length, which is `u16`; qed");
        };
        let Some(index) =
            (ShardMembershipCommitment::CHAIN_LENGTH - 1).checked_sub(rotation_in_chain)
        else {
            panic!("Remainder is below the chain length; qed");
        };
        index
    }
}

/// Farmer solution for slot challenge.
#[derive(Clone, Copy, Debug, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct Solution {
    /// Shard membership commitment of the farm for the shard rotation of the solution
    pub shard_membership_commitment: ShardMembershipCommitment,
    /// Proof of the chain end of the shard membership commitment in the shard membership
    /// commitments tree
    pub shard_membership_commitment_proof: ShardMembershipCommitmentProof,
    /// Local segment index of the piece
    pub piece_local_segment_index: LocalSegmentIndex,
    /// Segment root
    pub segment_root: SegmentRoot,
    /// Segment proof
    pub segment_proof: SegmentProof,
    /// Record root that can be used to verify that the piece was included in blockchain history
    pub record_root: RecordRoot,
    /// Proof that the record (root) belongs to a segment
    pub record_proof: RecordProof,
    /// Chunk at the below piece offset
    pub chunk: RecordChunk,
    /// Proof for the above chunk
    pub chunk_proof: ChunkProof,
    /// Proof of space for piece offset
    pub proof_of_space: PosProof,
    /// Size of the blockchain history at the time of sector creation
    pub history_size: HistorySize,
    /// Index of the sector where the solution was found
    pub sector_index: SectorIndex,
    /// Pieces offset within sector
    pub piece_offset: PieceOffset,
    /// Shard index on which the piece was archived
    pub piece_shard_index: ShardIndex,
}

impl Solution {
    /// Fake solution for the genesis block
    pub fn genesis_solution() -> Self {
        Self {
            shard_membership_commitment: ShardMembershipCommitment::default(),
            shard_membership_commitment_proof: ShardMembershipCommitmentProof::default(),
            piece_local_segment_index: LocalSegmentIndex::ZERO,
            segment_root: SegmentRoot::default(),
            segment_proof: SegmentProof::default(),
            record_root: RecordRoot::default(),
            record_proof: RecordProof::default(),
            chunk: RecordChunk::default(),
            chunk_proof: ChunkProof::default(),
            proof_of_space: PosProof::default(),
            history_size: HistorySize::from(SegmentIndex::ZERO),
            sector_index: SectorIndex::ZERO,
            piece_offset: PieceOffset::default(),
            piece_shard_index: ShardIndex::BEACON_CHAIN,
        }
    }

    /// Root of the shard membership commitments tree the solution commits to in
    /// `shard_rotation_index`.
    ///
    /// Recomputed from the shard membership commitment and its proof. It identifies the farm that
    /// created the solution.
    #[inline]
    pub fn shard_membership_commitments_root(
        &self,
        shard_rotation_index: ShardRotationIndex,
    ) -> ShardMembershipCommitmentsRoot {
        let chain_end = ShardMembershipCommitmentChain::from_revealed(
            self.shard_membership_commitment,
            shard_rotation_index,
        )
        .chain_end();

        let root = ShardMembershipCommitmentsMerkleTree::root_from_proof(
            (),
            &self.shard_membership_commitment_proof,
            usize::from(shard_rotation_index.shard_membership_commitment_chain_index()),
            chain_end,
        )
        .expect("Chain index is below the number of chains, which is the number of leaves; qed");

        ShardMembershipCommitmentsRoot::new(root)
    }

    /// Farm commitments root the solution commits to on the chain with `genesis_root` in
    /// `shard_rotation_index` with the block sealed with `seal` of `pre_seal_hash`.
    ///
    /// Recomputed from the shard membership commitments root, see
    /// [`Self::shard_membership_commitments_root()`], and from the seal key commitments root that
    /// the seal recovers with keys derived from it. The solution is only valid if this root is what
    /// its sector was plotted with, which the other checks of the solution verify. Returns `None`
    /// if the seal doesn't recover a seal key commitments root, see
    /// [`BlockHeaderSeal::seal_key_commitments_root()`].
    #[inline]
    pub fn farm_commitments_root(
        &self,
        genesis_root: &BlockRoot,
        shard_rotation_index: ShardRotationIndex,
        seal: BlockHeaderSeal<'_>,
        pre_seal_hash: &Blake3Hash,
    ) -> Option<FarmCommitmentsRoot> {
        let shard_membership_commitments_root =
            self.shard_membership_commitments_root(shard_rotation_index);
        let seal_key_commitments_root = seal.seal_key_commitments_root(
            &SealKeyHashingKeys::derive(genesis_root, &shard_membership_commitments_root),
            pre_seal_hash,
        )?;

        Some(FarmCommitmentsRoot::derive(
            &shard_membership_commitments_root,
            &seal_key_commitments_root,
            seal.seal_type(),
        ))
    }

    #[inline]
    fn sector_id(&self, farm_commitments_root: &FarmCommitmentsRoot) -> SectorId {
        SectorId::new(farm_commitments_root, self.sector_index, self.history_size)
    }

    /// Check solution validity.
    ///
    /// Same as [`Self::verify_stateless()`] followed by [`Self::verify_piece()`], but recomputes
    /// the farm commitments root only once.
    pub fn verify_full<PosVerifier>(
        &self,
        slot: SlotNumber,
        genesis_root: &BlockRoot,
        shard_rotation_index: ShardRotationIndex,
        seal: BlockHeaderSeal<'_>,
        pre_seal_hash: &Blake3Hash,
        params: &SolutionVerifyFullParams,
    ) -> Result<(), SolutionVerifyError>
    where
        PosVerifier: SolutionPosVerifier,
    {
        let farm_commitments_root = self
            .farm_commitments_root(genesis_root, shard_rotation_index, seal, pre_seal_hash)
            .ok_or(SolutionVerifyError::InvalidSeal)?;
        let sector_id = self.sector_id(&farm_commitments_root);

        self.verify_stateless_inner::<PosVerifier>(
            &sector_id,
            &farm_commitments_root,
            slot,
            &params.stateless,
        )?;

        self.verify_piece_inner(&sector_id, &farm_commitments_root, &params.piece)
    }

    /// Stateless solution verification.
    ///
    /// Checks most things, except checking that the piece belongs to the global history, for that
    /// use [`Self::verify_piece()`] or call [`Self::verify_full()`] to verify both at once.
    ///
    /// `genesis_root` is that of the chain, `shard_rotation_index` is that of the block, `seal` is
    /// the seal of the block and `pre_seal_hash` is its pre-seal hash, the farm commitments root of
    /// the solution is recomputed from them, see [`Self::farm_commitments_root()`].
    pub fn verify_stateless<PosVerifier>(
        &self,
        slot: SlotNumber,
        genesis_root: &BlockRoot,
        shard_rotation_index: ShardRotationIndex,
        seal: BlockHeaderSeal<'_>,
        pre_seal_hash: &Blake3Hash,
        params: &SolutionVerifyStatelessParams,
    ) -> Result<(), SolutionVerifyError>
    where
        PosVerifier: SolutionPosVerifier,
    {
        let farm_commitments_root = self
            .farm_commitments_root(genesis_root, shard_rotation_index, seal, pre_seal_hash)
            .ok_or(SolutionVerifyError::InvalidSeal)?;
        let sector_id = self.sector_id(&farm_commitments_root);

        self.verify_stateless_inner::<PosVerifier>(&sector_id, &farm_commitments_root, slot, params)
    }

    /// Check that the solution can be used for a block of the shard in `params`: its farm is
    /// assigned to the shard, and the solution is within the solution range of the shard.
    ///
    /// This is the part of [`Self::verify_stateless()`] that differs between shards. It doesn't
    /// need the seal of the block, but the caller has to know the farm commitments root, and proofs
    /// in the solution are not checked.
    pub fn check_shard_and_solution_range(
        &self,
        farm_commitments_root: &FarmCommitmentsRoot,
        slot: SlotNumber,
        params: &SolutionVerifyStatelessParams,
    ) -> Result<(), SolutionVerifyError> {
        let global_challenge = params.proof_of_time.derive_global_challenge(slot);
        let sector_slot_challenge = self
            .sector_id(farm_commitments_root)
            .derive_sector_slot_challenge(&global_challenge);

        self.check_shard_and_solution_range_inner(
            farm_commitments_root,
            &global_challenge,
            &sector_slot_challenge,
            params,
        )
    }

    fn check_shard_and_solution_range_inner(
        &self,
        farm_commitments_root: &FarmCommitmentsRoot,
        global_challenge: &Blake3Hash,
        sector_slot_challenge: &SectorSlotChallenge,
        params: &SolutionVerifyStatelessParams,
    ) -> Result<(), SolutionVerifyError> {
        let SolutionVerifyStatelessParams {
            shard_index,
            proof_of_time: _,
            solution_range,
            shard_membership_entropy,
            num_shards,
        } = params;

        let shard_kind = shard_index
            .shard_kind()
            .and_then(ShardKind::to_real)
            .ok_or(SolutionVerifyError::InvalidInputShard {
                shard_index: *shard_index,
                shard_kind: shard_index.shard_kind(),
            })?;

        let solution_shard_index = num_shards.derive_shard_index(
            farm_commitments_root,
            &self.shard_membership_commitment,
            shard_membership_entropy,
        );

        // Adjust solution range according to shard kind
        let solution_range = match shard_kind {
            RealShardKind::BeaconChain => *solution_range,
            RealShardKind::IntermediateShard => {
                if solution_shard_index.parent_shard() != Some(*shard_index) {
                    return Err(SolutionVerifyError::InvalidSolutionShard {
                        solution_shard_index,
                        solution_parent_shard_index: solution_shard_index.parent_shard(),
                        expected_shard_index: *shard_index,
                        expected_shard_kind: RealShardKind::IntermediateShard,
                    });
                }

                solution_range.to_intermediate_shard(*num_shards)
            }
            RealShardKind::LeafShard => {
                if solution_shard_index != *shard_index {
                    return Err(SolutionVerifyError::InvalidSolutionShard {
                        solution_shard_index,
                        solution_parent_shard_index: solution_shard_index.parent_shard(),
                        expected_shard_index: *shard_index,
                        expected_shard_kind: RealShardKind::LeafShard,
                    });
                }

                solution_range.to_leaf_shard(*num_shards)
            }
        };

        let masked_chunk =
            (Simd::from(*self.chunk) ^ Simd::from(*self.proof_of_space.hash())).to_array();

        let solution_distance =
            SolutionDistance::calculate(global_challenge, &masked_chunk, sector_slot_challenge);

        if !solution_distance.is_within(solution_range) {
            return Err(SolutionVerifyError::OutsideSolutionRange {
                solution_range,
                solution_distance,
            });
        }

        Ok(())
    }

    fn verify_stateless_inner<PosVerifier>(
        &self,
        sector_id: &SectorId,
        farm_commitments_root: &FarmCommitmentsRoot,
        slot: SlotNumber,
        params: &SolutionVerifyStatelessParams,
    ) -> Result<(), SolutionVerifyError>
    where
        PosVerifier: SolutionPosVerifier,
    {
        let global_challenge = params.proof_of_time.derive_global_challenge(slot);
        let sector_slot_challenge = sector_id.derive_sector_slot_challenge(&global_challenge);
        let s_bucket_audit_index = sector_slot_challenge.s_bucket_audit_index();

        self.check_shard_and_solution_range_inner(
            farm_commitments_root,
            &global_challenge,
            &sector_slot_challenge,
            params,
        )?;

        // Check that proof of space is valid
        if !PosVerifier::is_proof_valid(
            &sector_id.derive_evaluation_seed(self.piece_offset),
            s_bucket_audit_index,
            &self.proof_of_space,
        ) {
            return Err(SolutionVerifyError::InvalidProofOfSpace);
        }

        // Check that chunk belongs to the record
        if !BalancedMerkleTree::<{ Record::NUM_S_BUCKETS }>::verify(
            (),
            &self.record_root,
            &self.chunk_proof,
            usize::from(s_bucket_audit_index),
            *self.chunk,
        ) {
            return Err(SolutionVerifyError::InvalidChunkProof);
        }

        Ok(())
    }

    /// Verify the piece details of the solution and validity of its sector under the replot
    /// schedule.
    ///
    /// `genesis_root` is that of the chain, `shard_rotation_index` is that of the block, `seal` is
    /// the seal of the block and `pre_seal_hash` is its pre-seal hash, the farm commitments root of
    /// the solution is recomputed from them, see [`Self::farm_commitments_root()`]. Replot points
    /// of the sector are derived from the same root as its sector ID.
    pub fn verify_piece(
        &self,
        genesis_root: &BlockRoot,
        shard_rotation_index: ShardRotationIndex,
        seal: BlockHeaderSeal<'_>,
        pre_seal_hash: &Blake3Hash,
        piece_check_params: &SolutionVerifyPieceParams,
    ) -> Result<(), SolutionVerifyError> {
        let farm_commitments_root = self
            .farm_commitments_root(genesis_root, shard_rotation_index, seal, pre_seal_hash)
            .ok_or(SolutionVerifyError::InvalidSeal)?;
        let sector_id = self.sector_id(&farm_commitments_root);

        self.verify_piece_inner(&sector_id, &farm_commitments_root, piece_check_params)
    }

    fn verify_piece_inner(
        &self,
        sector_id: &SectorId,
        farm_commitments_root: &FarmCommitmentsRoot,
        piece_check_params: &SolutionVerifyPieceParams,
    ) -> Result<(), SolutionVerifyError> {
        let SolutionVerifyPieceParams {
            max_pieces_in_sector,
            super_segment_root,
            num_segments,
            max_segment_index,
            recent_segments,
            recent_history_fraction,
            current_history_size,
        } = piece_check_params;

        if &self.history_size > current_history_size {
            return Err(SolutionVerifyError::FutureHistorySize {
                current: *current_history_size,
                solution: self.history_size,
            });
        }

        if u16::from(self.piece_offset) >= *max_pieces_in_sector {
            return Err(SolutionVerifyError::InvalidPieceOffset {
                piece_offset: u16::from(self.piece_offset),
                max_pieces_in_sector: *max_pieces_in_sector,
            });
        }

        ReplotPositionKey::derive(farm_commitments_root)
            .check_sector(self.sector_index, self.history_size, *current_history_size)
            .map_err(|error| SolutionVerifyError::InvalidSector { error })?;

        let piece_index = sector_id.derive_piece_index(
            self.piece_offset,
            self.history_size,
            *max_pieces_in_sector,
            *recent_segments,
            *recent_history_fraction,
        );
        let segment_index = piece_index.segment_index();

        let Some(segment_position) =
            segment_index.position_in_super_segment(*max_segment_index, *num_segments)
        else {
            return Err(SolutionVerifyError::PieceSegmentNotInSuperSegment {
                segment_index,
                max_segment_index: *max_segment_index,
                num_segments: *num_segments,
            });
        };

        // Check that record belongs to the segment
        if !self.record_root.is_valid(
            &self.segment_root,
            &self.record_proof,
            piece_index.position(),
        ) {
            return Err(SolutionVerifyError::RecordNotInSegment);
        }

        // Check that segment belongs to the super segment (global history)
        if !self.segment_root.is_valid(
            self.piece_shard_index,
            self.piece_local_segment_index,
            segment_position,
            &self.segment_proof,
            *num_segments,
            super_segment_root,
        ) {
            return Err(SolutionVerifyError::SegmentNotInSuperSegment);
        }

        Ok(())
    }
}
