//! Sector-related data structures
//!
//! Sectors and corresponding metadata created by functions in [`plotting`](crate::plotting) module
//! have a specific structure, represented by data structured in this module.
//!
//! It is typically not needed to construct these data structures explicitly outside of this crate,
//! instead they will be returned as a result of certain operations (like plotting).

#[cfg(test)]
mod tests;

use ab_core_primitives::checksum::Blake3Checksummed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{PieceHeader, PieceOffset, Record};
use ab_core_primitives::sectors::{SBucket, SectorIndex};
use ab_core_primitives::segments::HistorySize;
use ab_direct_io_file::OwnedPages;
use ab_io_type::trivial_type::TrivialType;
use cast_as::CastFrom;
use parity_scale_codec::{Decode, Encode};
use rayon::prelude::*;
use std::mem::MaybeUninit;
use std::ops::{Deref, DerefMut};
use thiserror::Error;
use tracing::debug;

/// Size of the part of the plot containing record chunks (s-buckets).
///
/// Total size of the plot can be computed with [`sector_size()`].
#[inline]
pub const fn sector_record_chunks_size(pieces_in_sector: u16) -> usize {
    usize::from(pieces_in_sector) * Record::SIZE
}

/// Size of the part of the plot containing record metadata.
///
/// Total size of the plot can be computed with [`sector_size()`].
#[inline]
pub const fn sector_record_metadata_size(pieces_in_sector: u16) -> usize {
    usize::from(pieces_in_sector) * RecordMetadata::ENCODED_SIZE
}

/// Size of the zero padding between record metadata and sector checksum.
///
/// Padding makes [`sector_size()`] a multiple of [`OwnedPages::ALIGN`].
#[inline]
pub const fn sector_padding_size(pieces_in_sector: u16) -> usize {
    let unpadded_size = sector_record_chunks_size(pieces_in_sector)
        + sector_record_metadata_size(pieces_in_sector)
        + usize::cast_from(SectorContentsMap::encoded_size(pieces_in_sector))
        + Blake3Hash::SIZE;

    unpadded_size.next_multiple_of(usize::cast_from(OwnedPages::ALIGN)) - unpadded_size
}

/// Exact sector plot size (sector contents map, record chunks, record metadata, padding and
/// checksum).
///
/// NOTE: Each sector also has corresponding fixed size metadata whose size can be obtained with
/// [`SectorMetadataChecksummed::disk_size()`], size of the record chunks (s-buckets) with
/// [`sector_record_chunks_size()`], size of record roots and proofs with
/// [`sector_record_metadata_size()`] and size of padding with [`sector_padding_size()`]. This
/// function just combines those together for convenience.
#[inline]
pub const fn sector_size(pieces_in_sector: u16) -> usize {
    sector_record_chunks_size(pieces_in_sector)
        + sector_record_metadata_size(pieces_in_sector)
        + usize::cast_from(SectorContentsMap::encoded_size(pieces_in_sector))
        + sector_padding_size(pieces_in_sector)
        + Blake3Hash::SIZE
}

/// Metadata of the plotted sector
#[derive(Debug, Encode, Decode, Clone)]
pub struct SectorMetadata {
    /// Sector index
    pub sector_index: SectorIndex,
    /// S-bucket sizes in a sector
    pub s_bucket_sizes: Box<[u16; Record::NUM_S_BUCKETS]>,
    // TODO: Should this be constrained to the last segment of the super segment?
    /// History size the sector is plotted at, a replot point of its sector index or 1
    pub history_size: HistorySize,
}

impl SectorMetadata {
    /// Invalidate metadata of a sector that turned out to be corrupted, all of its s-buckets become
    /// empty, while the sector index and history size still identify what was plotted
    pub fn invalidate(&mut self) {
        self.s_bucket_sizes.fill(0);
    }

    /// Whether this metadata was [invalidated](Self::invalidate())
    pub fn is_invalidated(&self) -> bool {
        // S-bucket sizes are compared in chunks with an all-zero array, which compiles to wide
        // vector comparisons and is also fast under Miri, unlike a check of one s-bucket size at a
        // time
        const CHUNK_SIZE: usize = 256;
        const {
            assert!(Record::NUM_S_BUCKETS.is_multiple_of(CHUNK_SIZE));
        }

        let (chunks, _remainder) = self.s_bucket_sizes.as_chunks::<CHUNK_SIZE>();
        chunks.iter().all(|chunk| *chunk == [0; CHUNK_SIZE])
    }

    /// Returns offsets of each s-bucket relatively to the beginning of the sector (in chunks)
    pub fn s_bucket_offsets(&self) -> Box<[u32; Record::NUM_S_BUCKETS]> {
        let s_bucket_offsets = self
            .s_bucket_sizes
            .iter()
            .map({
                let mut base_offset = 0;

                move |s_bucket_size| {
                    let offset = base_offset;
                    base_offset += u32::from(*s_bucket_size);
                    offset
                }
            })
            .collect::<Box<_>>();

        assert_eq!(s_bucket_offsets.len(), Record::NUM_S_BUCKETS);
        // SAFETY: Number of elements checked above
        unsafe {
            Box::from_raw(Box::into_raw(s_bucket_offsets).cast::<[u32; Record::NUM_S_BUCKETS]>())
        }
    }
}

/// Same as [`SectorMetadata`], but with checksums verified during SCALE encoding/decoding
#[derive(Debug, Clone, Encode, Decode)]
pub struct SectorMetadataChecksummed(Blake3Checksummed<SectorMetadata>);

impl From<SectorMetadata> for SectorMetadataChecksummed {
    #[inline]
    fn from(value: SectorMetadata) -> Self {
        Self(Blake3Checksummed(value))
    }
}

impl Deref for SectorMetadataChecksummed {
    type Target = SectorMetadata;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0.0
    }
}

impl DerefMut for SectorMetadataChecksummed {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0.0
    }
}

impl SectorMetadataChecksummed {
    /// Size of SCALE-encoded checksummed sector metadata.
    ///
    /// Fields of [`SectorMetadata`] are followed by the checksum.
    const ENCODED_SIZE: usize = SectorIndex::SIZE
        + size_of::<[u16; Record::NUM_S_BUCKETS]>()
        + size_of::<HistorySize>()
        + Blake3Hash::SIZE;

    /// Size of checksummed sector metadata on disk in pages of [`OwnedPages::ALIGN`] bytes, see
    /// [`Self::disk_size()`]
    pub const DISK_PAGES: u32 = {
        assert!(Self::disk_size() <= usize::cast_from(u32::MAX));
        (Self::disk_size() / usize::cast_from(OwnedPages::ALIGN)).strict_cast::<u32>()
    };

    /// Size of checksummed sector metadata on disk.
    ///
    /// Sector metadata is padded with zeroes to a multiple of [`OwnedPages::ALIGN`], such that it
    /// can be written with direct I/O without read-modify-write, see [`Self::encode_for_disk()`].
    ///
    /// For sector plot size use [`sector_size()`].
    #[inline]
    pub const fn disk_size() -> usize {
        Self::ENCODED_SIZE.next_multiple_of(usize::cast_from(OwnedPages::ALIGN))
    }

    /// Encode checksummed sector metadata for storing on disk, padded with zeroes to
    /// [`Self::disk_size()`]
    pub fn encode_for_disk(&self) -> OwnedPages {
        let mut bytes = OwnedPages::zeroed(Self::DISK_PAGES * OwnedPages::ALIGN);
        self.encode_to(&mut bytes.as_mut_slice());
        bytes
    }

    /// Decode checksummed sector metadata stored on disk, the inverse of
    /// [`Self::encode_for_disk()`]
    pub fn decode_from_disk(
        bytes: &[u8; Self::disk_size()],
    ) -> Result<Self, parity_scale_codec::Error> {
        Self::decode(&mut bytes.as_slice())
    }
}

/// Root and proof corresponding to the same record
#[derive(Debug, Default, Copy, Clone, Encode, Decode)]
#[repr(C)]
pub(crate) struct RecordMetadata {
    /// Piece header
    pub(crate) piece_header: PieceHeader,
    /// Checksum (hash) of the whole piece
    pub(crate) piece_checksum: Blake3Hash,
}

const {
    assert!(align_of::<RecordMetadata>() == 1);
}

impl RecordMetadata {
    /// Size of SCALE-encoded record metadata
    pub(crate) const ENCODED_SIZE: usize = size_of::<Self>();
}

/// Raw sector before it is transformed and written to plot, used during plotting
#[derive(Debug, Clone)]
pub(crate) struct RawSector {
    /// List of records, likely downloaded from the network
    pub(crate) records: Vec<Record>,
    /// Metadata (root and proof) corresponding to the same record
    pub(crate) metadata: Vec<RecordMetadata>,
}

impl RawSector {
    /// Create new raw sector with internal vectors being allocated and filled with default values
    pub(crate) fn new(pieces_in_sector: u16) -> Self {
        Self {
            records: Record::new_zero_vec(usize::from(pieces_in_sector)),
            metadata: vec![RecordMetadata::default(); usize::from(pieces_in_sector)],
        }
    }
}

/// S-buckets at which proofs were found.
///
/// S-buckets are grouped by 8, within each `u8` bits right to left (LSB) indicate the presence
/// of a proof for corresponding s-bucket, so that the whole array of bytes can be thought as a
/// large set of bits.
///
/// There are always exactly [`Record::NUM_CHUNKS`] proofs produced/bits set to `1`.
pub type FoundProofs = [u8; Record::NUM_S_BUCKETS / usize::cast_from(u8::BITS)];

/// Error happening when trying to create [`SectorContentsMap`] from bytes
#[derive(Debug, Error, Copy, Clone, Eq, PartialEq)]
pub enum SectorContentsMapFromBytesError {
    /// Invalid bytes length
    #[error("Invalid bytes length, expected {expected}, actual {actual}")]
    InvalidBytesLength {
        /// Expected length
        expected: usize,
        /// Actual length
        actual: usize,
    },
    /// Checksum mismatch
    #[error("Checksum mismatch")]
    ChecksumMismatch,
}

/// Error happening when trying to encode [`SectorContentsMap`] into bytes
#[derive(Debug, Error, Copy, Clone, Eq, PartialEq)]
pub enum SectorContentsMapEncodeIntoError {
    /// Invalid bytes length
    #[error("Invalid bytes length, expected {expected}, actual {actual}")]
    InvalidBytesLength {
        /// Expected length
        expected: usize,
        /// Actual length
        actual: usize,
    },
}

/// Error happening when trying to create [`SectorContentsMap`] from bytes
#[derive(Debug, Error, Copy, Clone, Eq, PartialEq)]
pub enum SectorContentsMapIterationError {
    /// S-bucket provided is out of range
    #[error("S-bucket provided {provided} is out of range, max {max}")]
    SBucketOutOfRange {
        /// Provided s-bucket
        provided: usize,
        /// Max s-bucket
        max: usize,
    },
}

/// Map of sector contents.
///
/// Abstraction on top of bitfields that allow making sense of sector contents that contain
/// encoded (meaning erasure coded and encoded with existing PoSpace proof) chunks used at the same
/// time both in records (before writing to plot) and s-buckets (written into the plot) format
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct SectorContentsMap {
    /// Bitfields for each record, each bit is `true` if record chunk at corresponding position was
    /// used
    record_chunks_used: Vec<FoundProofs>,
}

impl SectorContentsMap {
    /// Create new sector contents map initialized with zeroes to store data for `pieces_in_sector`
    /// records
    pub fn new(pieces_in_sector: u16) -> Self {
        Self {
            record_chunks_used: vec![[0; _]; usize::from(pieces_in_sector)],
        }
    }

    /// Reconstruct sector contents map from bytes.
    ///
    /// Returns error if length of the vector doesn't match [`Self::encoded_size()`] for
    /// `pieces_in_sector`.
    pub fn from_bytes(
        bytes: &[u8],
        pieces_in_sector: u16,
    ) -> Result<Self, SectorContentsMapFromBytesError> {
        if bytes.len() != usize::cast_from(Self::encoded_size(pieces_in_sector)) {
            return Err(SectorContentsMapFromBytesError::InvalidBytesLength {
                expected: usize::cast_from(Self::encoded_size(pieces_in_sector)),
                actual: bytes.len(),
            });
        }

        let (single_records_bit_arrays, expected_checksum) =
            bytes.split_at(bytes.len() - Blake3Hash::SIZE);
        let expected_checksum = Blake3Hash::from_bytes_exact(expected_checksum)
            .expect("Correct size, no alignment requirements; qed");
        // Verify checksum
        let actual_checksum = Blake3Hash::from(blake3::hash(single_records_bit_arrays));
        if &actual_checksum != expected_checksum {
            debug!(
                %actual_checksum,
                %expected_checksum,
                "Hash doesn't match, corrupted bytes"
            );

            return Err(SectorContentsMapFromBytesError::ChecksumMismatch);
        }

        // Length was checked above, so there is no remainder
        let record_chunks_used = single_records_bit_arrays.as_chunks().0.to_vec();

        Ok(Self { record_chunks_used })
    }

    /// Size of sector contents map when encoded and stored in the plot for specified number of
    /// pieces in sector
    pub const fn encoded_size(pieces_in_sector: u16) -> u32 {
        const {
            assert!(
                size_of::<FoundProofs>() * usize::from(u16::MAX) + Blake3Hash::SIZE
                    <= usize::cast_from(u32::MAX)
            );
        }
        u32::from(pieces_in_sector) * const { size_of::<FoundProofs>().strict_cast::<u32>() }
            + <Blake3Hash as TrivialType>::SIZE
    }

    /// Encode internal contents into `output`, which doesn't need to be initialized.
    ///
    /// Returns `output` that is now fully initialized.
    pub fn encode_into<'a>(
        &self,
        output: &'a mut [MaybeUninit<u8>],
    ) -> Result<&'a mut [u8], SectorContentsMapEncodeIntoError> {
        let pieces_in_sector = u16::try_from(self.record_chunks_used.len())
            .expect("Constructors only accept `u16` number of pieces in a sector; qed");
        let expected = usize::cast_from(Self::encoded_size(pieces_in_sector));
        if output.len() != expected {
            return Err(SectorContentsMapEncodeIntoError::InvalidBytesLength {
                expected,
                actual: output.len(),
            });
        }

        let slice = self.record_chunks_used.as_flattened();
        // Write data and checksum
        let (data_output, checksum_output) = output.split_at_mut(slice.len());
        data_output.write_copy_of_slice(slice);
        checksum_output.write_copy_of_slice(blake3::hash(slice).as_bytes());

        // SAFETY: Data and checksum together cover the whole `output`, both were initialized above
        Ok(unsafe { output.assume_init_mut() })
    }

    /// Iterate over individual record chunks (s-buckets) that were used
    pub fn iter_record_chunks_used(&self) -> &[FoundProofs] {
        &self.record_chunks_used
    }

    /// Iterate mutably over individual record chunks (s-buckets) that were used
    pub fn iter_record_chunks_used_mut(&mut self) -> &mut [FoundProofs] {
        &mut self.record_chunks_used
    }

    /// Returns sizes of each s-bucket
    pub fn s_bucket_sizes(&self) -> Box<[u16; Record::NUM_S_BUCKETS]> {
        // Rayon doesn't support iteration over custom types yet
        let s_bucket_sizes = (u16::from(SBucket::ZERO)..=u16::from(SBucket::MAX))
            .into_par_iter()
            .map(SBucket::from)
            .map(|s_bucket| {
                let s_bucket_size = self
                    .iter_s_bucket_piece_offsets(s_bucket)
                    .expect("S-bucket guaranteed to be in range; qed")
                    .count();
                u16::try_from(s_bucket_size).expect(
                    "At most one chunk per piece, number of pieces in a sector is `u16`; qed",
                )
            })
            .collect::<Box<_>>();

        assert_eq!(s_bucket_sizes.len(), Record::NUM_S_BUCKETS);

        // SAFETY: Number of elements checked above
        unsafe {
            Box::from_raw(Box::into_raw(s_bucket_sizes).cast::<[u16; Record::NUM_S_BUCKETS]>())
        }
    }

    /// Creates an iterator of `(s_bucket, chunk_location)`, where `s_bucket` is the position of the
    /// chunk in the erasure coded record and `chunk_location` is the offset of the chunk in the
    /// plot (across all s-buckets).
    pub fn iter_record_chunk_to_plot(
        &self,
        piece_offset: PieceOffset,
    ) -> impl Iterator<Item = (SBucket, usize)> + '_ {
        // Iterate over all s-buckets
        (SBucket::ZERO..=SBucket::MAX)
            // In each s-bucket map all records used
            .flat_map(|s_bucket| {
                self.iter_s_bucket_piece_offsets(s_bucket)
                    .expect("S-bucket guaranteed to be in range; qed")
                    .map(move |current_piece_offset| (s_bucket, current_piece_offset))
            })
            // We've got contents of all s-buckets in a flat iterator, enumerating them so it is
            // possible to find in the plot later if desired
            .enumerate()
            // Everything about the piece offset we care about
            .filter_map(move |(chunk_location, (s_bucket, current_piece_offset))| {
                // In case record for `piece_offset` is found, return necessary information
                (current_piece_offset == piece_offset).then_some((s_bucket, chunk_location))
            })
            // Tiny optimization in case we have found chunks for all records already
            .take(Record::NUM_CHUNKS)
    }

    /// Creates an iterator of `Option<chunk_offset>`, where each entry corresponds
    /// s-bucket/position of the chunk in the erasure coded record, `chunk_offset` is the offset of
    /// the chunk in the corresponding s-bucket.
    ///
    /// Similar to `Self::iter_record_chunk_to_plot()`, but runs in parallel, returns entries for
    /// all s-buckets and offsets are within corresponding s-buckets rather than the whole plot.
    pub fn par_iter_record_chunk_to_plot(
        &self,
        piece_offset: PieceOffset,
    ) -> impl IndexedParallelIterator<Item = Option<usize>> + '_ {
        let piece_offset = usize::from(piece_offset);
        (u16::from(SBucket::ZERO)..=u16::from(SBucket::MAX))
            .into_par_iter()
            .map(SBucket::from)
            // In each s-bucket map all records used
            .map(move |s_bucket| {
                let byte_offset = usize::from(s_bucket) / usize::cast_from(u8::BITS);
                let bit_mask = 1 << (usize::from(s_bucket) % usize::cast_from(u8::BITS));

                if self.record_chunks_used[piece_offset][byte_offset] & bit_mask == 0 {
                    return None;
                }

                // How many other record chunks we have in s-bucket before piece offset we care
                // about
                let chunk_offset = self
                    .record_chunks_used
                    .iter()
                    .take(piece_offset)
                    .filter(move |record_chunks_used| {
                        record_chunks_used[byte_offset] & bit_mask != 0
                    })
                    .count();

                Some(chunk_offset)
            })
    }

    /// Creates an iterator of piece offsets to which corresponding chunks belong.
    ///
    /// Returns error if `s_bucket` is outside of [`Record::NUM_S_BUCKETS`] range.
    pub fn iter_s_bucket_piece_offsets(
        &self,
        s_bucket: SBucket,
    ) -> Result<impl Iterator<Item = PieceOffset> + '_, SectorContentsMapIterationError> {
        let s_bucket = usize::from(s_bucket);

        if s_bucket >= Record::NUM_S_BUCKETS {
            return Err(SectorContentsMapIterationError::SBucketOutOfRange {
                provided: s_bucket,
                max: Record::NUM_S_BUCKETS,
            });
        }

        Ok((PieceOffset::ZERO..)
            .zip(&self.record_chunks_used)
            .filter_map(move |(piece_offset, record_chunks_used)| {
                let byte_offset = s_bucket / usize::cast_from(u8::BITS);
                let bit_mask = 1 << (s_bucket % usize::cast_from(u8::BITS));

                (record_chunks_used[byte_offset] & bit_mask != 0).then_some(piece_offset)
            }))
    }

    /// Iterate over chunks of s-bucket indicating if record chunk is used at corresponding
    /// position.
    ///
    /// ## Panics
    /// Panics if `s_bucket` is outside of [`Record::NUM_S_BUCKETS`] range.
    pub fn iter_s_bucket_used_record_chunks_used(
        &self,
        s_bucket: SBucket,
    ) -> Result<impl Iterator<Item = bool> + '_, SectorContentsMapIterationError> {
        let s_bucket = usize::from(s_bucket);

        if s_bucket >= Record::NUM_S_BUCKETS {
            return Err(SectorContentsMapIterationError::SBucketOutOfRange {
                provided: s_bucket,
                max: Record::NUM_S_BUCKETS,
            });
        }

        Ok(self
            .record_chunks_used
            .iter()
            .map(move |record_chunks_used| {
                let byte_offset = s_bucket / usize::cast_from(u8::BITS);
                let bit_mask = 1 << (s_bucket % usize::cast_from(u8::BITS));

                record_chunks_used[byte_offset] & bit_mask != 0
            }))
    }
}
