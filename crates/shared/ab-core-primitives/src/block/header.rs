//! Block header primitives

#[cfg(feature = "alloc")]
pub mod owned;
#[cfg(test)]
mod tests;

#[cfg(feature = "alloc")]
use crate::block::header::owned::{
    GenericOwnedBlockHeader, OwnedBeaconChainHeader, OwnedBlockHeader,
    OwnedIntermediateShardHeader, OwnedLeafShardHeader,
};
use crate::block::{BlockNumber, BlockRoot, BlockTimestamp};
use crate::ed25519::{Ed25519PublicKey, Ed25519Signature};
use crate::farm_commitments::FarmCommitmentsHashingKeys;
use crate::hashes::Blake3Hash;
use crate::pot::{PotOutput, PotParametersChange, SlotNumber};
use crate::segments::SuperSegmentRoot;
use crate::shard::{NumShards, NumShardsUnchecked, RealShardKind, ShardIndex, ShardKind};
use crate::solutions::{Solution, SolutionRange};
use crate::trees::{
    BeaconChainHeaderMerkleTree, IntermediateShardHeaderMerkleTree, LeafShardHeaderMerkleTree,
    SealKeyCommitmentsMerkleTree,
};
use crate::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSignature,
};
#[cfg(feature = "alloc")]
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_blake3::{BLOCK_LEN, single_block_hash, single_chunk_hash};
use ab_io_type::trivial_type::TrivialType;
use ab_io_type::unaligned::Unaligned;
use blake3::CHUNK_LEN;
use core::fmt;
use core::num::NonZeroU32;
use core::ops::Deref;
use derive_more::{Deref, DerefMut, From, Into};
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, MaxEncodedLen};
#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer};
#[cfg(feature = "serde")]
use transparent_wrapper::TransparentWrapper;
use yoke::Yokeable;

/// Generic block header
pub trait GenericBlockHeader<'a>
where
    Self: Clone
        + fmt::Debug
        + Deref<Target = SharedBlockHeader<'a>>
        + Into<BlockHeader<'a>>
        + Send
        + Sync,
{
    /// Shard kind
    const SHARD_KIND: RealShardKind;
    /// Size of the smallest encodable header, with every optional field absent and the smallest
    /// seal.
    ///
    /// It is a property of the encoding, independent of consensus limits.
    const MIN_SIZE: u32;
    /// Size of the largest encodable header, with every optional field present and the largest
    /// seal.
    ///
    /// It is a property of the encoding, independent of consensus limits.
    const MAX_SIZE: u32;

    /// Owned block header
    #[cfg(feature = "alloc")]
    type Owned: GenericOwnedBlockHeader<Header<'a> = Self>
    where
        Self: 'a;

    /// Turn into an owned version
    #[cfg(feature = "alloc")]
    fn to_owned(self) -> Self::Owned;

    /// Compute block root out of this header.
    ///
    /// Block root is a Merkle Tree Root. The leaves are derived from individual fields in
    /// [`SharedBlockHeader`] and other fields of this enum in the declaration order.
    ///
    /// Note that this method does a bunch of hashing and if root is often needed, should be cached.
    fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync;

    /// Hash of the block before seal is applied to it
    fn pre_seal_hash(&self) -> Blake3Hash;
}

/// Block header prefix.
///
/// The prefix contains generic information known about the block before block creation starts.
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct BlockHeaderPrefix {
    /// Block number
    pub number: BlockNumber,
    /// Shard index
    pub shard_index: ShardIndex,
    /// Padding for data structure alignment, contents must be all zeroes
    pub padding_0: [u8; 4],
    /// Block timestamp
    pub timestamp: BlockTimestamp,
    /// Root of the parent block
    pub parent_root: BlockRoot,
    /// MMR root of all block roots, including `parent_root`
    // TODO: New type?
    pub mmr_root: Blake3Hash,
}

impl BlockHeaderPrefix {
    /// Hash of the block header prefix, part of the eventual block root
    pub fn hash(&self) -> Blake3Hash {
        const {
            assert!(size_of::<Self>() <= CHUNK_LEN);
        }
        Blake3Hash::new(
            single_chunk_hash(self.as_bytes())
                .expect("Less than a single chunk worth of bytes; qed"),
        )
    }
}

/// Consensus information in the block header
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct BlockHeaderConsensusInfo {
    /// Slot number
    pub slot: SlotNumber,
    /// Proof of time for this slot
    pub proof_of_time: PotOutput,
    /// Future proof of time
    pub future_proof_of_time: PotOutput,
    /// Solution
    pub solution: Solution,
}

impl BlockHeaderConsensusInfo {
    /// Hash of the consensus info, part of the eventual block root
    pub fn hash(&self) -> Blake3Hash {
        Blake3Hash::from(blake3::hash(self.as_bytes()))
    }
}

/// Beacon chain info
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct BlockHeaderBeaconChainInfo {
    /// Beacon chain block number
    pub number: BlockNumber,
    /// Beacon chain block root
    pub root: BlockRoot,
}

impl BlockHeaderBeaconChainInfo {
    /// Hash of the beacon chain info, part of the eventual block root
    pub fn hash(&self) -> Blake3Hash {
        const {
            assert!(size_of::<Self>() <= BLOCK_LEN);
        }
        Blake3Hash::new(
            single_block_hash(self.as_bytes())
                .expect("Less than a single block worth of bytes; qed"),
        )
    }
}

/// Consensus parameters (on the beacon chain)
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
pub struct BlockHeaderFixedConsensusParameters {
    /// Solution range for this block/interval
    pub solution_range: SolutionRange,
    /// The number of iterations for proof of time per slot.
    ///
    /// Corresponds to the slot that is right after the parent block's slot.
    /// It can change before the slot of this block (see [`PotParametersChange`]).
    pub slot_iterations: NonZeroU32,
    /// Number of shards in the network
    pub num_shards: NumShards,
}

impl BlockHeaderFixedConsensusParameters {
    /// Create an instance from provided bytes.
    ///
    /// `bytes` do not need to be aligned.
    ///
    /// The layout is as follows:
    /// * solution range: SolutionRange as unaligned bytes
    /// * PoT slot iterations: NonZeroU32 as unaligned little-endian bytes
    /// * number of shards: NumShards as unaligned little-endian bytes
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &[u8]) -> Option<(Self, &[u8])> {
        let solution_range;
        (solution_range, bytes) = bytes.split_first_chunk::<{ size_of::<SolutionRange>() }>()?;
        let solution_range = SolutionRange::from_bytes(*solution_range);

        let slot_iterations;
        (slot_iterations, bytes) = bytes.split_first_chunk::<{ size_of::<u32>() }>()?;
        let slot_iterations = NonZeroU32::new(u32::from_le_bytes(*slot_iterations))?;
        let num_shards;
        (num_shards, bytes) = Unaligned::<NumShardsUnchecked>::from_bytes(bytes)?;
        let num_shards = NumShards::try_from(num_shards.as_inner()).ok()?;

        Some((
            Self {
                solution_range,
                slot_iterations,
                num_shards,
            },
            bytes,
        ))
    }
}

/// A mirror of [`PotParametersChange`] for block header purposes.
///
/// Use [`From`] or [`Into`] for converting into [`PotParametersChange`] before use.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[repr(C, packed)]
pub struct BlockHeaderPotParametersChange {
    // TODO: Reduce this to `u16` or even `u8` since it is always an offset relatively to current
    //  block's slot number
    /// At which slot change of parameters takes effect
    slot: SlotNumber,
    /// New number of slot iterations
    slot_iterations: NonZeroU32,
    /// Entropy that should be injected at this time
    entropy: Blake3Hash,
}

impl From<BlockHeaderPotParametersChange> for PotParametersChange {
    #[inline(always)]
    fn from(value: BlockHeaderPotParametersChange) -> Self {
        let BlockHeaderPotParametersChange {
            slot,
            slot_iterations,
            entropy,
        } = value;

        PotParametersChange {
            slot,
            slot_iterations,
            entropy,
        }
    }
}

impl From<PotParametersChange> for BlockHeaderPotParametersChange {
    #[inline(always)]
    fn from(value: PotParametersChange) -> Self {
        let PotParametersChange {
            slot,
            slot_iterations,
            entropy,
        } = value;

        BlockHeaderPotParametersChange {
            slot,
            slot_iterations,
            entropy,
        }
    }
}

impl BlockHeaderPotParametersChange {
    /// Get instance reference from provided bytes.
    ///
    /// `bytes` do not need to be aligned.
    ///
    /// The layout is as follows:
    /// * slot number: SlotNumber as unaligned bytes
    /// * slot iterations: NonZeroU32 as unaligned little-endian bytes
    /// * entropy: Blake3Hash
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &[u8]) -> Option<(&Self, &[u8])> {
        let pot_parameters_change_ptr = bytes.as_ptr().cast::<Self>();

        (_, bytes) = bytes.split_first_chunk::<{ size_of::<SlotNumber>() }>()?;

        let slot_iterations;
        (slot_iterations, bytes) = bytes.split_first_chunk::<{ size_of::<u32>() }>()?;
        if *slot_iterations == [0, 0, 0, 0] {
            return None;
        }
        (_, bytes) = bytes.split_first_chunk::<{ size_of::<Blake3Hash>() }>()?;

        // SAFETY: Not null, packed, bit pattern for `NonZeroU32` checked above
        let pot_parameters_change = unsafe { pot_parameters_change_ptr.as_ref_unchecked() };

        Some((pot_parameters_change, bytes))
    }
}

/// Owned version of [`BlockHeaderConsensusParameters`]
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct OwnedBlockHeaderConsensusParameters {
    /// Consensus parameters that are always present
    pub fixed_parameters: BlockHeaderFixedConsensusParameters,
    /// Super segment root
    pub super_segment_root: Option<SuperSegmentRoot>,
    /// Solution range for the next block/interval (if any)
    pub next_solution_range: Option<SolutionRange>,
    /// Change of parameters to apply to the proof of time chain (if any)
    pub pot_parameters_change: Option<BlockHeaderPotParametersChange>,
}

impl From<&BlockHeaderConsensusParameters<'_>> for OwnedBlockHeaderConsensusParameters {
    #[inline]
    fn from(value: &BlockHeaderConsensusParameters<'_>) -> Self {
        let BlockHeaderConsensusParameters {
            fixed_parameters,
            super_segment_root,
            next_solution_range,
            pot_parameters_change,
            bytes: _,
        } = value;

        Self {
            fixed_parameters: *fixed_parameters,
            super_segment_root: super_segment_root.copied(),
            next_solution_range: *next_solution_range,
            pot_parameters_change: pot_parameters_change.copied(),
        }
    }
}

/// Consensus parameters (on the beacon chain)
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
#[expect(
    clippy::partial_pub_fields,
    reason = "Intentionally exposing decoded fields and hiding the bytes they were decoded from"
)]
pub struct BlockHeaderConsensusParameters<'a> {
    /// Consensus parameters that are always present
    pub mut(self) fixed_parameters: BlockHeaderFixedConsensusParameters,
    /// Super segment root
    pub mut(self) super_segment_root: Option<&'a SuperSegmentRoot>,
    /// Solution range for the next block/interval (if any)
    pub mut(self) next_solution_range: Option<SolutionRange>,
    /// Change of parameters to apply to the proof of time chain (if any)
    pub mut(self) pot_parameters_change: Option<&'a BlockHeaderPotParametersChange>,
    /// Encoded consensus parameters the fields above were parsed from
    bytes: &'a [u8],
}

impl<'a> BlockHeaderConsensusParameters<'a> {
    /// Size of encoded consensus parameters without any optional fields
    pub const MIN_SIZE: u32 =
        // Solution range of fixed parameters
        <SolutionRange as TrivialType>::SIZE
        // PoT slot iterations of fixed parameters
        + u32::SIZE
        // Number of shards of fixed parameters
        + <NumShardsUnchecked as TrivialType>::SIZE
        // Bitflags
        + u8::SIZE;
    /// Max size of the allocation necessary for this data structure
    pub const MAX_SIZE: u32 = Self::MIN_SIZE
        // Super segment root
        + <SuperSegmentRoot as TrivialType>::SIZE
        // Next solution range
        + <SolutionRange as TrivialType>::SIZE
        // PoT parameters change
        + size_of::<BlockHeaderPotParametersChange>() as u32;
    /// Bitmask for presence of `super_segment_root` field
    pub const SUPER_SEGMENT_ROOT_MASK: u8 = 0b0000_0001;
    /// Bitmask for presence of `next_solution_range` field
    pub const NEXT_SOLUTION_RANGE_MASK: u8 = 0b0000_0010;
    /// Bitmask for presence of `pot_parameters_change` field
    pub const POT_PARAMETERS_CHANGE_MASK: u8 = 0b0000_0100;
    /// All supported bitmask variants
    pub const MASK_ALL: u8 = Self::SUPER_SEGMENT_ROOT_MASK
        | Self::NEXT_SOLUTION_RANGE_MASK
        | Self::POT_PARAMETERS_CHANGE_MASK;

    /// Create an instance from provided bytes.
    ///
    /// `bytes` do not need to be aligned.
    ///
    /// The layout is as follows:
    /// * fixed parameters: BlockHeaderFixedConsensusParameters
    /// * bitflags: u8
    /// * (optional, depends on bitflags) super segment root: SuperSegmentRoot
    /// * (optional, depends on bitflags) next solution range: SolutionRange as unaligned bytes
    /// * (optional, depends on bitflags) PoT parameters change: BlockHeaderPotParametersChange
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let (fixed_parameters, mut remainder) =
            BlockHeaderFixedConsensusParameters::try_from_bytes(bytes)?;

        let bitflags = *remainder.split_off_first()?;

        if (bitflags & Self::MASK_ALL) != bitflags {
            // Unexpected bitflags were set
            return None;
        }

        let super_segment_root = if bitflags & Self::SUPER_SEGMENT_ROOT_MASK != 0 {
            let super_segment_root;
            (super_segment_root, remainder) = SuperSegmentRoot::from_bytes(remainder)?;

            Some(super_segment_root)
        } else {
            None
        };

        let next_solution_range = if bitflags & Self::NEXT_SOLUTION_RANGE_MASK != 0 {
            let next_solution_range;
            (next_solution_range, remainder) =
                remainder.split_first_chunk::<{ size_of::<SolutionRange>() }>()?;
            // Not guaranteed to be aligned
            let next_solution_range = SolutionRange::from_bytes(*next_solution_range);

            Some(next_solution_range)
        } else {
            None
        };

        let pot_parameters_change = if bitflags & Self::POT_PARAMETERS_CHANGE_MASK != 0 {
            let pot_parameters_change;
            (pot_parameters_change, remainder) =
                BlockHeaderPotParametersChange::try_from_bytes(remainder)?;

            Some(pot_parameters_change)
        } else {
            None
        };

        Some((
            Self {
                fixed_parameters,
                super_segment_root,
                next_solution_range,
                pot_parameters_change,
                bytes: &bytes[..bytes.len() - remainder.len()],
            },
            remainder,
        ))
    }

    /// Hash of the block consensus parameters, part of the eventual block root
    pub fn hash(&self) -> Blake3Hash {
        const {
            assert!(Self::MAX_SIZE as usize <= CHUNK_LEN);
        }
        Blake3Hash::new(
            single_chunk_hash(self.bytes).expect(
                "Parser stores at most `MAX_SIZE` bytes, which fit into a single chunk; qed",
            ),
        )
    }
}

/// Block header result.
///
/// The result contains information that can only be computed after the block was created.
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct BlockHeaderResult {
    /// Root of the block body
    // TODO: New type
    pub body_root: Blake3Hash,
    /// Root of the state tree
    // TODO: New type?
    pub state_root: Blake3Hash,
}

impl BlockHeaderResult {
    /// Hash of the block header result, part of the eventual block root
    pub fn hash(&self) -> Blake3Hash {
        const {
            assert!(size_of::<Self>() <= BLOCK_LEN);
        }
        Blake3Hash::new(
            single_block_hash(self.as_bytes())
                .expect("Less than a single block worth of bytes; qed"),
        )
    }
}

/// Block header seal type
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(u8)]
#[non_exhaustive]
pub enum BlockHeaderSealType {
    /// Ed25519 signature
    #[cfg_attr(feature = "scale-codec", codec(index = 0))]
    Ed25519 = 0,
}

impl BlockHeaderSealType {
    /// Create an instance from bytes if valid
    #[inline(always)]
    pub const fn try_from_byte(byte: u8) -> Option<Self> {
        if byte == Self::Ed25519 as u8 {
            Some(Self::Ed25519)
        } else {
            None
        }
    }
}

/// Ed25519 seal
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct BlockHeaderEd25519Seal {
    /// Ed25519 public key
    pub public_key: Ed25519PublicKey,
    /// Ed25519 signature
    pub signature: Ed25519Signature,
}

/// Path of the public key of a seal key in the seal key commitments tree, see
/// [`SealKeyCommitmentsMerkleTree`]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Deref, DerefMut, From, Into, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[repr(C)]
pub struct SealKeyCommitmentProof(
    [[u8; WotsPlusCSealPublicKey::SIZE]; SealKeyCommitmentProof::NUM_HASHES],
);

impl fmt::Debug for SealKeyCommitmentProof {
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
struct SealKeyCommitmentProofBinary(
    [[u8; WotsPlusCSealPublicKey::SIZE]; SealKeyCommitmentProof::NUM_HASHES],
);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize, TransparentWrapper)]
#[serde(transparent)]
#[repr(transparent)]
struct SealKeyCommitmentProofHexHash(#[serde(with = "hex")] [u8; WotsPlusCSealPublicKey::SIZE]);

#[cfg(feature = "serde")]
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct SealKeyCommitmentProofHex(
    [SealKeyCommitmentProofHexHash; SealKeyCommitmentProof::NUM_HASHES],
);

#[cfg(feature = "serde")]
impl Serialize for SealKeyCommitmentProof {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            SealKeyCommitmentProofHex(<[SealKeyCommitmentProofHexHash; Self::NUM_HASHES]>::wrap(
                self.0,
            ))
            .serialize(serializer)
        } else {
            SealKeyCommitmentProofBinary(self.0).serialize(serializer)
        }
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for SealKeyCommitmentProof {
    #[inline]
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(Self(if deserializer.is_human_readable() {
            SealKeyCommitmentProofHex::deserialize(deserializer)?
                .0
                .peel()
        } else {
            SealKeyCommitmentProofBinary::deserialize(deserializer)?.0
        }))
    }
}

impl Default for SealKeyCommitmentProof {
    #[inline]
    fn default() -> Self {
        Self([[0; WotsPlusCSealPublicKey::SIZE]; _])
    }
}

impl AsRef<[u8]> for SealKeyCommitmentProof {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.0.as_flattened()
    }
}

impl AsMut<[u8]> for SealKeyCommitmentProof {
    #[inline]
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_flattened_mut()
    }
}

impl SealKeyCommitmentProof {
    /// Size of seal key commitment proof in bytes
    pub const SIZE: usize = WotsPlusCSealPublicKey::SIZE * Self::NUM_HASHES;
    const NUM_HASHES: usize = {
        let Ok(num_hashes) = usize::try_from(WotsPlusCSealKeyIndex::NUM_KEYS.ilog2()) else {
            unreachable!();
        };
        num_hashes
    };
}

/// WOTS+C seal.
///
/// A one-time signature of the pre-seal hash with a seal key of the farm, with the path that
/// connects the public key of the seal key to the seal key commitments root of the farm.
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq, TrivialType)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[repr(C)]
pub struct BlockHeaderWotsPlusCSeal {
    /// Index of the seal key, which is the leaf index of its public key in the seal key
    /// commitments tree
    pub key_index: WotsPlusCSealKeyIndex,
    /// Path of the public key of the seal key in the seal key commitments tree
    pub path: SealKeyCommitmentProof,
    /// Signature of the pre-seal hash
    pub signature: WotsPlusCSealSignature,
}

impl BlockHeaderWotsPlusCSeal {
    /// Root of the seal key commitments tree that this seal of `pre_seal_hash` opens.
    ///
    /// The public key of the seal key is recovered from the signature and hashed along the path.
    /// Returns `None` if the message digest of the signature is invalid, any other invalid seal
    /// results in a root that the farm didn't commit to.
    #[inline]
    pub fn seal_key_commitments_root(
        &self,
        hashing_keys: &FarmCommitmentsHashingKeys,
        pre_seal_hash: &Blake3Hash,
    ) -> Option<[u8; WotsPlusCSealPublicKey::SIZE]> {
        let public_key = self.signature.public_key(
            &hashing_keys.wots_public_seed,
            self.key_index,
            pre_seal_hash,
        )?;
        let seal_key_commitments_root = SealKeyCommitmentsMerkleTree::root_from_proof(
            &hashing_keys.seal_key_commitments_tree_key,
            &self.path,
            usize::from(self.key_index),
            *public_key.as_bytes(),
        )
        .expect("Key index is below the number of keys, which is the number of leaves; qed");

        Some(seal_key_commitments_root)
    }
}

/// Owned version of [`BlockHeaderSeal`]
#[derive(Debug, Copy, Clone)]
#[cfg_attr(feature = "scale-codec", derive(Encode, Decode, MaxEncodedLen))]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "camelCase"))]
#[non_exhaustive]
pub enum OwnedBlockHeaderSeal {
    /// Ed25519 seal
    Ed25519(BlockHeaderEd25519Seal),
}

impl OwnedBlockHeaderSeal {
    /// Get a reference out of owned version
    #[inline(always)]
    pub fn as_ref(&self) -> BlockHeaderSeal<'_> {
        match self {
            Self::Ed25519(seal) => BlockHeaderSeal::Ed25519(seal),
        }
    }
}

/// Block header seal
#[derive(Debug, Copy, Clone)]
#[non_exhaustive]
pub enum BlockHeaderSeal<'a> {
    /// Ed25519 seal
    Ed25519(&'a BlockHeaderEd25519Seal),
}

impl<'a> BlockHeaderSeal<'a> {
    /// Size of the smallest encoded seal
    pub const MIN_SIZE: u32 = 1 + BlockHeaderEd25519Seal::SIZE;
    /// Max size of the allocation necessary for this data structure
    pub const MAX_SIZE: u32 = 1 + BlockHeaderEd25519Seal::SIZE;
    /// Create an instance from provided bytes.
    ///
    /// `bytes` do not need to be aligned.
    ///
    /// The layout is as follows:
    /// * seal type: u8
    /// * seal (depends on a seal type): BlockHeaderEd25519Seal
    ///
    /// Returns an instance and remaining bytes on success.
    #[inline]
    pub fn try_from_bytes(mut bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let seal_type = BlockHeaderSealType::try_from_byte(*bytes.split_off_first()?)?;

        match seal_type {
            BlockHeaderSealType::Ed25519 => {
                let (seal, bytes) = BlockHeaderEd25519Seal::from_bytes(bytes)?;
                Some((Self::Ed25519(seal), bytes))
            }
        }
    }

    /// Verify seal against [`BlockHeader::pre_seal_hash()`]
    #[cfg(feature = "ed25519")]
    #[inline]
    pub fn is_seal_valid(&self, pre_seal_hash: &Blake3Hash) -> bool {
        match self {
            BlockHeaderSeal::Ed25519(seal) => seal
                .public_key
                .verify(&seal.signature, pre_seal_hash.as_bytes())
                .is_ok(),
        }
    }

    /// Derive public key hash from this seal
    #[inline]
    pub fn public_key_hash(&self) -> Blake3Hash {
        match self {
            BlockHeaderSeal::Ed25519(seal) => seal.public_key.hash(),
        }
    }

    /// Hash of the block header seal, part of the eventual block root
    #[inline]
    pub fn hash(&self) -> Blake3Hash {
        match self {
            BlockHeaderSeal::Ed25519(seal) => {
                let mut hasher = blake3::Hasher::new();
                hasher.update(&[BlockHeaderSealType::Ed25519 as u8]);
                hasher.update(seal.as_bytes());

                Blake3Hash::from(hasher.finalize())
            }
        }
    }
}

/// Error for block header parts that are not consistent with each other or with the shard kind of
/// the header.
///
/// Headers with such parts are rejected by parsing, and can't be created from parts, whether as
/// owned headers or written into a buffer.
#[derive(Debug, Copy, Clone, Eq, PartialEq, thiserror::Error)]
pub enum BlockHeaderConsistencyError {
    /// Prefix padding is not all zeroes
    #[error("Prefix padding is not all zeroes")]
    NonZeroPrefixPadding,
    /// Shard index is out of range or doesn't correspond to the shard kind of the header
    #[error("Shard index {shard_index} is not a valid {shard_kind:?} shard index")]
    InvalidShardIndex {
        /// Shard index
        shard_index: ShardIndex,
        /// Shard kind of the header
        shard_kind: RealShardKind,
    },
}

/// Part of the block header, shared for different kinds of shards
#[derive(Debug, Copy, Clone)]
pub struct SharedBlockHeader<'a> {
    /// Block header prefix
    pub prefix: &'a BlockHeaderPrefix,
    /// Block header result
    pub result: &'a BlockHeaderResult,
    /// Consensus information
    pub consensus_info: &'a BlockHeaderConsensusInfo,
    /// Block header seal
    pub seal: BlockHeaderSeal<'a>,
}

/// Block header that corresponds to the beacon chain
#[derive(Debug, Clone, Yokeable)]
// Prevent creation of potentially broken invariants externally
#[non_exhaustive]
pub struct BeaconChainHeader<'a> {
    /// Shared block header
    shared: SharedBlockHeader<'a>,
    /// Root of intermediate shard block roots
    intermediate_shard_blocks_root: &'a Blake3Hash,
    /// Consensus parameters (on the beacon chain)
    consensus_parameters: BlockHeaderConsensusParameters<'a>,
    /// All bytes of the header except the seal
    pre_seal_bytes: &'a [u8],
    /// All bytes of the header, which owned versions are created from
    #[cfg(feature = "alloc")]
    bytes: &'a [u8],
    #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
    cached_block_root: once_cell::race::OnceBox<BlockRoot>,
    #[cfg(not(any(target_os = "none", target_os = "unknown")))]
    cached_block_root: std::sync::OnceLock<BlockRoot>,
}

impl<'a> Deref for BeaconChainHeader<'a> {
    type Target = SharedBlockHeader<'a>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

impl<'a> GenericBlockHeader<'a> for BeaconChainHeader<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::BeaconChain;
    const MIN_SIZE: u32 = BlockHeaderPrefix::SIZE
        + BlockHeaderResult::SIZE
        + BlockHeaderConsensusInfo::SIZE
        + <Blake3Hash as TrivialType>::SIZE
        + BlockHeaderConsensusParameters::MIN_SIZE
        + BlockHeaderSeal::MIN_SIZE;
    const MAX_SIZE: u32 = BlockHeaderPrefix::SIZE
        + BlockHeaderResult::SIZE
        + BlockHeaderConsensusInfo::SIZE
        + <Blake3Hash as TrivialType>::SIZE
        + BlockHeaderConsensusParameters::MAX_SIZE
        + BlockHeaderSeal::MAX_SIZE;

    #[cfg(feature = "alloc")]
    type Owned = OwnedBeaconChainHeader;

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }

    #[inline(always)]
    fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        self.root()
    }

    #[inline(always)]
    fn pre_seal_hash(&self) -> Blake3Hash {
        self.pre_seal_hash()
    }
}

impl<'a> BeaconChainHeader<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 8-bytes aligned.
    ///
    /// The layout is as follows:
    /// * block header prefix: BlockHeaderPrefix
    /// * block header result: BlockHeaderResult
    /// * consensus info: BlockHeaderConsensusInfo
    /// * root of intermediate shard block roots: Blake3Hash
    /// * consensus parameters: BlockHeaderConsensusParameters
    /// * block header seal: BlockHeaderSeal
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let (prefix, consensus_info, result, remainder) =
            BlockHeader::try_from_bytes_shared(bytes, RealShardKind::BeaconChain)?;

        let (intermediate_shard_blocks_root, remainder) = Blake3Hash::from_bytes(remainder)?;

        let (consensus_parameters, remainder) =
            BlockHeaderConsensusParameters::try_from_bytes(remainder)?;

        let pre_seal_bytes = &bytes[..bytes.len() - remainder.len()];

        let (seal, remainder) = BlockHeaderSeal::try_from_bytes(remainder)?;

        let shared = SharedBlockHeader {
            prefix,
            result,
            consensus_info,
            seal,
        };

        let header = Self {
            shared,
            intermediate_shard_blocks_root,
            consensus_parameters,
            pre_seal_bytes,
            #[cfg(feature = "alloc")]
            bytes: &bytes[..bytes.len() - remainder.len()],
            #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
            cached_block_root: once_cell::race::OnceBox::new(),
            #[cfg(not(any(target_os = "none", target_os = "unknown")))]
            cached_block_root: std::sync::OnceLock::new(),
        };

        Some((header, remainder))
    }

    /// Create an owned version of this header
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedBeaconChainHeader {
        let buffer = SharedAlignedBuffer::from_bytes(self.bytes);
        OwnedBeaconChainHeader::from_buffer(buffer).expect(
            "The same bytes were already parsed with all checks, which only depend on the address \
            being 8-byte aligned, and owned buffers are 16-byte aligned and hold headers, which \
            are far smaller than `u32::MAX` bytes; qed",
        )
    }

    /// Shared block header
    #[inline(always)]
    pub fn shared(&self) -> &SharedBlockHeader<'a> {
        &self.shared
    }

    /// Root of intermediate shard block roots.
    ///
    /// It duplicates `headers_root()` of intermediate shard blocks in the body on purpose, to keep
    /// proofs through the header short.
    #[inline(always)]
    pub fn intermediate_shard_blocks_root(&self) -> &'a Blake3Hash {
        self.intermediate_shard_blocks_root
    }

    /// Consensus parameters (on the beacon chain)
    #[inline(always)]
    pub fn consensus_parameters(&self) -> &BlockHeaderConsensusParameters<'a> {
        &self.consensus_parameters
    }

    /// Hash of the block before seal is applied to it
    #[inline]
    pub fn pre_seal_hash(&self) -> Blake3Hash {
        Blake3Hash::from(blake3::hash(self.pre_seal_bytes))
    }

    /// Verify seal against [`BeaconChainHeader::pre_seal_hash()`] and check that its public key
    /// hash is the identity hash of the solution
    #[cfg(feature = "ed25519")]
    #[inline]
    pub fn is_sealed_correctly(&self) -> bool {
        self.consensus_info.solution.identity_hash == self.seal.public_key_hash()
            && self.seal.is_seal_valid(&self.pre_seal_hash())
    }

    /// Compute block root out of this header.
    ///
    /// Block root is a Merkle Tree Root. The leaves are derived from individual fields in
    /// [`SharedBlockHeader`] and other fields of this enum in the declaration order.
    ///
    /// Note that this method computes root by doing a bunch of hashing. The result is then cached
    /// if `alloc` feature is enabled or when compiled for OS target that is not `none`.
    #[inline]
    pub fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        let Self {
            shared,
            intermediate_shard_blocks_root,
            consensus_parameters,
            pre_seal_bytes: _,
            #[cfg(feature = "alloc")]
                bytes: _,
            #[cfg(any(feature = "alloc", not(any(target_os = "none", target_os = "unknown"))))]
            cached_block_root,
        } = self;

        let compute_root = || {
            let SharedBlockHeader {
                prefix,
                result,
                consensus_info,
                seal,
            } = shared;

            let block_root = BeaconChainHeaderMerkleTree::compute_root_only_array(
                (),
                &[
                    prefix.hash(),
                    result.hash(),
                    consensus_info.hash(),
                    seal.hash(),
                    **intermediate_shard_blocks_root,
                    consensus_parameters.hash(),
                ],
            );

            BlockRoot::new(Blake3Hash::new(block_root))
        };

        #[cfg(not(any(target_os = "none", target_os = "unknown")))]
        {
            cached_block_root.get_or_init(compute_root)
        }
        #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
        {
            cached_block_root.get_or_init(|| alloc::boxed::Box::new(compute_root()))
        }
        #[cfg(all(not(feature = "alloc"), any(target_os = "none", target_os = "unknown")))]
        {
            struct Wrapper(BlockRoot);

            impl Deref for Wrapper {
                type Target = BlockRoot;

                #[inline(always)]
                fn deref(&self) -> &Self::Target {
                    &self.0
                }
            }

            Wrapper(compute_root())
        }
    }
}

/// Block header that corresponds to an intermediate shard
#[derive(Debug, Clone, Yokeable)]
// Prevent creation of potentially broken invariants externally
#[non_exhaustive]
pub struct IntermediateShardHeader<'a> {
    /// Shared block header
    shared: SharedBlockHeader<'a>,
    /// Beacon chain info
    beacon_chain_info: &'a BlockHeaderBeaconChainInfo,
    /// Root of leaf shard block roots
    leaf_shard_blocks_root: &'a Blake3Hash,
    /// All bytes of the header except the seal
    pre_seal_bytes: &'a [u8],
    /// All bytes of the header, which owned versions are created from
    #[cfg(feature = "alloc")]
    bytes: &'a [u8],
    #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
    cached_block_root: once_cell::race::OnceBox<BlockRoot>,
    #[cfg(not(any(target_os = "none", target_os = "unknown")))]
    cached_block_root: std::sync::OnceLock<BlockRoot>,
}

impl<'a> Deref for IntermediateShardHeader<'a> {
    type Target = SharedBlockHeader<'a>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

impl<'a> GenericBlockHeader<'a> for IntermediateShardHeader<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::IntermediateShard;
    const MIN_SIZE: u32 = BlockHeaderPrefix::SIZE
        + BlockHeaderResult::SIZE
        + BlockHeaderConsensusInfo::SIZE
        + BlockHeaderBeaconChainInfo::SIZE
        + <Blake3Hash as TrivialType>::SIZE
        + BlockHeaderSeal::MIN_SIZE;
    const MAX_SIZE: u32 = BlockHeaderPrefix::SIZE
        + BlockHeaderResult::SIZE
        + BlockHeaderConsensusInfo::SIZE
        + BlockHeaderBeaconChainInfo::SIZE
        + <Blake3Hash as TrivialType>::SIZE
        + BlockHeaderSeal::MAX_SIZE;

    #[cfg(feature = "alloc")]
    type Owned = OwnedIntermediateShardHeader;

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }

    #[inline(always)]
    fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        self.root()
    }

    #[inline(always)]
    fn pre_seal_hash(&self) -> Blake3Hash {
        self.pre_seal_hash()
    }
}

impl<'a> IntermediateShardHeader<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 8-bytes aligned.
    ///
    /// The layout is as follows:
    /// * block header prefix: BlockHeaderPrefix
    /// * block header result: BlockHeaderResult
    /// * consensus info: BlockHeaderConsensusInfo
    /// * beacon chain: BlockHeaderBeaconChainInfo
    /// * root of leaf shard block roots: Blake3Hash
    /// * block header seal: BlockHeaderSeal
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let (prefix, consensus_info, result, remainder) =
            BlockHeader::try_from_bytes_shared(bytes, RealShardKind::IntermediateShard)?;

        let (beacon_chain_info, remainder) = BlockHeaderBeaconChainInfo::from_bytes(remainder)?;

        let (leaf_shard_blocks_root, remainder) = Blake3Hash::from_bytes(remainder)?;

        let pre_seal_bytes = &bytes[..bytes.len() - remainder.len()];

        let (seal, remainder) = BlockHeaderSeal::try_from_bytes(remainder)?;

        let shared = SharedBlockHeader {
            prefix,
            result,
            consensus_info,
            seal,
        };

        let header = Self {
            shared,
            beacon_chain_info,
            leaf_shard_blocks_root,
            pre_seal_bytes,
            #[cfg(feature = "alloc")]
            bytes: &bytes[..bytes.len() - remainder.len()],
            #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
            cached_block_root: once_cell::race::OnceBox::new(),
            #[cfg(not(any(target_os = "none", target_os = "unknown")))]
            cached_block_root: std::sync::OnceLock::new(),
        };

        Some((header, remainder))
    }

    /// All bytes of the header, which are copied as they are into other data structures
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Create an owned version of this header
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedIntermediateShardHeader {
        let buffer = SharedAlignedBuffer::from_bytes(self.bytes);
        OwnedIntermediateShardHeader::from_buffer(buffer).expect(
            "The same bytes were already parsed with all checks, which only depend on the address \
            being 8-byte aligned, and owned buffers are 16-byte aligned and hold headers, which \
            are far smaller than `u32::MAX` bytes; qed",
        )
    }

    /// Shared block header
    #[inline(always)]
    pub fn shared(&self) -> &SharedBlockHeader<'a> {
        &self.shared
    }

    /// Beacon chain info
    #[inline(always)]
    pub fn beacon_chain_info(&self) -> &'a BlockHeaderBeaconChainInfo {
        self.beacon_chain_info
    }

    /// Root of leaf shard block roots.
    ///
    /// It duplicates `headers_root()` of leaf shard blocks in the body on purpose, to keep proofs
    /// through the header short and so that the beacon chain can verify segments of intermediate
    /// shard blocks without storing a sibling for each of them.
    #[inline(always)]
    pub fn leaf_shard_blocks_root(&self) -> &'a Blake3Hash {
        self.leaf_shard_blocks_root
    }

    /// Hash of the block before seal is applied to it
    #[inline]
    pub fn pre_seal_hash(&self) -> Blake3Hash {
        Blake3Hash::from(blake3::hash(self.pre_seal_bytes))
    }

    /// Verify seal against [`IntermediateShardHeader::pre_seal_hash()`] and check that its public
    /// key hash is the identity hash of the solution
    #[cfg(feature = "ed25519")]
    #[inline]
    pub fn is_sealed_correctly(&self) -> bool {
        self.consensus_info.solution.identity_hash == self.seal.public_key_hash()
            && self.seal.is_seal_valid(&self.pre_seal_hash())
    }

    /// Compute block root out of this header.
    ///
    /// Block root is a Merkle Tree Root. The leaves are derived from individual fields in
    /// [`SharedBlockHeader`] and other fields of this enum in the declaration order.
    ///
    /// Note that this method computes root by doing a bunch of hashing. The result is then cached
    /// if `alloc` feature is enabled or when compiled for OS target that is not `none`.
    #[inline]
    pub fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        let Self {
            shared,
            beacon_chain_info,
            leaf_shard_blocks_root,
            pre_seal_bytes: _,
            #[cfg(feature = "alloc")]
                bytes: _,
            #[cfg(any(feature = "alloc", not(any(target_os = "none", target_os = "unknown"))))]
            cached_block_root,
        } = self;

        let compute_root = || {
            let SharedBlockHeader {
                prefix,
                result,
                consensus_info,
                seal,
            } = shared;

            let block_root = IntermediateShardHeaderMerkleTree::compute_root_only_array(
                (),
                &[
                    prefix.hash(),
                    result.hash(),
                    consensus_info.hash(),
                    seal.hash(),
                    beacon_chain_info.hash(),
                    **leaf_shard_blocks_root,
                ],
            );

            BlockRoot::new(Blake3Hash::new(block_root))
        };

        #[cfg(not(any(target_os = "none", target_os = "unknown")))]
        {
            cached_block_root.get_or_init(compute_root)
        }
        #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
        {
            cached_block_root.get_or_init(|| alloc::boxed::Box::new(compute_root()))
        }
        #[cfg(all(not(feature = "alloc"), any(target_os = "none", target_os = "unknown")))]
        {
            struct Wrapper(BlockRoot);

            impl Deref for Wrapper {
                type Target = BlockRoot;

                #[inline(always)]
                fn deref(&self) -> &Self::Target {
                    &self.0
                }
            }

            Wrapper(compute_root())
        }
    }
}

/// Block header that corresponds to a leaf shard
#[derive(Debug, Clone, Yokeable)]
// Prevent creation of potentially broken invariants externally
#[non_exhaustive]
pub struct LeafShardHeader<'a> {
    /// Shared block header
    shared: SharedBlockHeader<'a>,
    /// Beacon chain info
    beacon_chain_info: &'a BlockHeaderBeaconChainInfo,
    /// All bytes of the header except the seal
    pre_seal_bytes: &'a [u8],
    /// All bytes of the header, which owned versions are created from
    #[cfg(feature = "alloc")]
    bytes: &'a [u8],
    #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
    cached_block_root: once_cell::race::OnceBox<BlockRoot>,
    #[cfg(not(any(target_os = "none", target_os = "unknown")))]
    cached_block_root: std::sync::OnceLock<BlockRoot>,
}

impl<'a> Deref for LeafShardHeader<'a> {
    type Target = SharedBlockHeader<'a>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

impl<'a> GenericBlockHeader<'a> for LeafShardHeader<'a> {
    const SHARD_KIND: RealShardKind = RealShardKind::LeafShard;
    const MIN_SIZE: u32 = BlockHeaderPrefix::SIZE
        + BlockHeaderResult::SIZE
        + BlockHeaderConsensusInfo::SIZE
        + BlockHeaderBeaconChainInfo::SIZE
        + BlockHeaderSeal::MIN_SIZE;
    const MAX_SIZE: u32 = BlockHeaderPrefix::SIZE
        + BlockHeaderResult::SIZE
        + BlockHeaderConsensusInfo::SIZE
        + BlockHeaderBeaconChainInfo::SIZE
        + BlockHeaderSeal::MAX_SIZE;

    #[cfg(feature = "alloc")]
    type Owned = OwnedLeafShardHeader;

    #[cfg(feature = "alloc")]
    #[inline(always)]
    fn to_owned(self) -> Self::Owned {
        self.to_owned()
    }

    #[inline(always)]
    fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        self.root()
    }

    #[inline(always)]
    fn pre_seal_hash(&self) -> Blake3Hash {
        self.pre_seal_hash()
    }
}

impl<'a> LeafShardHeader<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 8-bytes aligned.
    ///
    /// The layout is as follows:
    /// * block header prefix: BlockHeaderPrefix
    /// * block header result: BlockHeaderResult
    /// * consensus info: BlockHeaderConsensusInfo
    /// * beacon chain: BlockHeaderBeaconChainInfo
    /// * block header seal: BlockHeaderSeal
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let (prefix, consensus_info, result, remainder) =
            BlockHeader::try_from_bytes_shared(bytes, RealShardKind::LeafShard)?;

        let (beacon_chain_info, remainder) = BlockHeaderBeaconChainInfo::from_bytes(remainder)?;

        let pre_seal_bytes = &bytes[..bytes.len() - remainder.len()];

        let (seal, remainder) = BlockHeaderSeal::try_from_bytes(remainder)?;

        let shared = SharedBlockHeader {
            prefix,
            result,
            consensus_info,
            seal,
        };

        let header = Self {
            shared,
            beacon_chain_info,
            pre_seal_bytes,
            #[cfg(feature = "alloc")]
            bytes: &bytes[..bytes.len() - remainder.len()],
            #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
            cached_block_root: once_cell::race::OnceBox::new(),
            #[cfg(not(any(target_os = "none", target_os = "unknown")))]
            cached_block_root: std::sync::OnceLock::new(),
        };

        Some((header, remainder))
    }

    /// All bytes of the header, which are copied as they are into other data structures
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Create an owned version of this header
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedLeafShardHeader {
        let buffer = SharedAlignedBuffer::from_bytes(self.bytes);
        OwnedLeafShardHeader::from_buffer(buffer).expect(
            "The same bytes were already parsed with all checks, which only depend on the address \
            being 8-byte aligned, and owned buffers are 16-byte aligned and hold headers, which \
            are far smaller than `u32::MAX` bytes; qed",
        )
    }

    /// Shared block header
    #[inline(always)]
    pub fn shared(&self) -> &SharedBlockHeader<'a> {
        &self.shared
    }

    /// Beacon chain info
    #[inline(always)]
    pub fn beacon_chain_info(&self) -> &'a BlockHeaderBeaconChainInfo {
        self.beacon_chain_info
    }

    /// Hash of the block before seal is applied to it
    #[inline]
    pub fn pre_seal_hash(&self) -> Blake3Hash {
        Blake3Hash::from(blake3::hash(self.pre_seal_bytes))
    }

    /// Verify seal against [`LeafShardHeader::pre_seal_hash()`] and check that its public key hash
    /// is the identity hash of the solution
    #[cfg(feature = "ed25519")]
    #[inline]
    pub fn is_sealed_correctly(&self) -> bool {
        self.consensus_info.solution.identity_hash == self.seal.public_key_hash()
            && self.seal.is_seal_valid(&self.pre_seal_hash())
    }

    /// Compute block root out of this header.
    ///
    /// Block root is a Merkle Tree Root. The leaves are derived from individual fields in
    /// [`SharedBlockHeader`] and other fields of this enum in the declaration order.
    ///
    /// Note that this method computes root by doing a bunch of hashing. The result is then cached
    /// if `alloc` feature is enabled or when compiled for OS target that is not `none`.
    #[inline]
    pub fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        let Self {
            shared,
            beacon_chain_info,
            pre_seal_bytes: _,
            #[cfg(feature = "alloc")]
                bytes: _,
            #[cfg(any(feature = "alloc", not(any(target_os = "none", target_os = "unknown"))))]
            cached_block_root,
        } = self;

        let compute_root = || {
            let SharedBlockHeader {
                prefix,
                result,
                consensus_info,
                seal,
            } = shared;

            let block_root = LeafShardHeaderMerkleTree::compute_root_only_array(
                (),
                &[
                    prefix.hash(),
                    result.hash(),
                    consensus_info.hash(),
                    seal.hash(),
                    beacon_chain_info.hash(),
                ],
            );

            BlockRoot::new(Blake3Hash::new(block_root))
        };

        #[cfg(not(any(target_os = "none", target_os = "unknown")))]
        {
            cached_block_root.get_or_init(compute_root)
        }
        #[cfg(all(feature = "alloc", any(target_os = "none", target_os = "unknown")))]
        {
            cached_block_root.get_or_init(|| alloc::boxed::Box::new(compute_root()))
        }
        #[cfg(all(not(feature = "alloc"), any(target_os = "none", target_os = "unknown")))]
        {
            struct Wrapper(BlockRoot);

            impl Deref for Wrapper {
                type Target = BlockRoot;

                #[inline(always)]
                fn deref(&self) -> &Self::Target {
                    &self.0
                }
            }

            Wrapper(compute_root())
        }
    }
}

/// Block header that together with [`BlockBody`] form a [`Block`]
///
/// [`BlockBody`]: crate::block::body::BlockBody
/// [`Block`]: crate::block::Block
#[derive(Debug, Clone, From)]
pub enum BlockHeader<'a> {
    /// Block header corresponds to the beacon chain
    BeaconChain(BeaconChainHeader<'a>),
    /// Block header corresponds to an intermediate shard
    IntermediateShard(IntermediateShardHeader<'a>),
    /// Block header corresponds to a leaf shard
    LeafShard(LeafShardHeader<'a>),
}

impl<'a> Deref for BlockHeader<'a> {
    type Target = SharedBlockHeader<'a>;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::BeaconChain(header) => header,
            Self::IntermediateShard(header) => header,
            Self::LeafShard(header) => header,
        }
    }
}

impl<'a> BlockHeader<'a> {
    /// Try to create a new instance from provided bytes.
    ///
    /// `bytes` should be 8-bytes aligned. The shard kind of the header is that of the shard index
    /// in its prefix, see [`Self::shard_kind_from_bytes()`].
    ///
    /// Returns an instance and remaining bytes on success, `None` if too few bytes were given,
    /// bytes are not properly aligned or input is otherwise invalid.
    #[inline]
    pub fn try_from_bytes(bytes: &'a [u8]) -> Option<(Self, &'a [u8])> {
        match Self::shard_kind_from_bytes(bytes)? {
            RealShardKind::BeaconChain => {
                let (header, remainder) = BeaconChainHeader::try_from_bytes(bytes)?;
                Some((Self::BeaconChain(header), remainder))
            }
            RealShardKind::IntermediateShard => {
                let (header, remainder) = IntermediateShardHeader::try_from_bytes(bytes)?;
                Some((Self::IntermediateShard(header), remainder))
            }
            RealShardKind::LeafShard => {
                let (header, remainder) = LeafShardHeader::try_from_bytes(bytes)?;
                Some((Self::LeafShard(header), remainder))
            }
        }
    }

    /// Shard kind of the header that `bytes` start with.
    ///
    /// Headers of all shard kinds start with [`BlockHeaderPrefix`], so the shard kind is that of
    /// its shard index. Returns `None` if there are too few bytes for the prefix, they are not
    /// 8-bytes aligned or the shard index doesn't correspond to a real shard.
    #[inline]
    pub fn shard_kind_from_bytes(bytes: &[u8]) -> Option<RealShardKind> {
        let (prefix, _remainder) = BlockHeaderPrefix::from_bytes(bytes)?;
        prefix.shard_index.shard_kind()?.to_real()
    }

    #[inline]
    fn try_from_bytes_shared(
        mut bytes: &'a [u8],
        shard_kind: RealShardKind,
    ) -> Option<(
        &'a BlockHeaderPrefix,
        &'a BlockHeaderConsensusInfo,
        &'a BlockHeaderResult,
        &'a [u8],
    )> {
        let prefix;
        (prefix, bytes) = BlockHeaderPrefix::from_bytes(bytes)?;

        let result;
        (result, bytes) = BlockHeaderResult::from_bytes(bytes)?;

        let consensus_info;
        (consensus_info, bytes) = BlockHeaderConsensusInfo::from_bytes(bytes)?;

        Self::check_shared_parts(prefix, shard_kind).ok()?;

        Some((prefix, consensus_info, result, bytes))
    }

    /// Check the parts shared by headers of all shard kinds.
    ///
    /// Both the parser and headers created from parts use it, so they accept the same parts.
    #[inline]
    fn check_shared_parts(
        prefix: &BlockHeaderPrefix,
        shard_kind: RealShardKind,
    ) -> Result<(), BlockHeaderConsistencyError> {
        if prefix.padding_0 != [0; _] {
            return Err(BlockHeaderConsistencyError::NonZeroPrefixPadding);
        }

        // Shard indices that are out of range have no shard kind
        if prefix.shard_index.shard_kind() != Some(ShardKind::from(shard_kind)) {
            return Err(BlockHeaderConsistencyError::InvalidShardIndex {
                shard_index: prefix.shard_index,
                shard_kind,
            });
        }

        Ok(())
    }

    /// Create an owned version of this header
    #[cfg(feature = "alloc")]
    #[inline(always)]
    pub fn to_owned(self) -> OwnedBlockHeader {
        match self {
            Self::BeaconChain(header) => header.to_owned().into(),
            Self::IntermediateShard(header) => header.to_owned().into(),
            Self::LeafShard(header) => header.to_owned().into(),
        }
    }

    /// Hash of the block before seal is applied to it
    #[inline]
    pub fn pre_seal_hash(&self) -> Blake3Hash {
        match self {
            Self::BeaconChain(header) => header.pre_seal_hash(),
            Self::IntermediateShard(header) => header.pre_seal_hash(),
            Self::LeafShard(header) => header.pre_seal_hash(),
        }
    }

    /// Verify seal against [`BlockHeader::pre_seal_hash()`] and check that its public key hash
    /// is the identity hash of the solution
    #[cfg(feature = "ed25519")]
    #[inline]
    pub fn is_sealed_correctly(&self) -> bool {
        match self {
            Self::BeaconChain(header) => header.is_sealed_correctly(),
            Self::IntermediateShard(header) => header.is_sealed_correctly(),
            Self::LeafShard(header) => header.is_sealed_correctly(),
        }
    }

    /// Compute block root out of this header.
    ///
    /// Block root is a Merkle Tree Root. The leaves are derived from individual fields in
    /// [`SharedBlockHeader`] and other fields of this enum in the declaration order.
    ///
    /// Note that this method computes root by doing a bunch of hashing. The result is then cached
    /// if `alloc` feature is enabled.
    #[inline]
    pub fn root(&self) -> impl Deref<Target = BlockRoot> + Send + Sync {
        enum Wrapper<B, I, L> {
            BeaconChain(B),
            IntermediateShard(I),
            LeafShard(L),
        }

        impl<B, I, L> Deref for Wrapper<B, I, L>
        where
            B: Deref<Target = BlockRoot>,
            I: Deref<Target = BlockRoot>,
            L: Deref<Target = BlockRoot>,
        {
            type Target = BlockRoot;

            #[inline(always)]
            fn deref(&self) -> &Self::Target {
                match self {
                    Wrapper::BeaconChain(block_root) => block_root,
                    Wrapper::IntermediateShard(block_root) => block_root,
                    Wrapper::LeafShard(block_root) => block_root,
                }
            }
        }

        match self {
            Self::BeaconChain(header) => Wrapper::BeaconChain(header.root()),
            Self::IntermediateShard(header) => Wrapper::IntermediateShard(header.root()),
            Self::LeafShard(header) => Wrapper::LeafShard(header.root()),
        }
    }
}
