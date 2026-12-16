//! Seal key commitments of a farm.
//!
//! A farm has [`WotsPlusCSealKeyIndex::NUM_KEYS`] WOTS+C seal keys, their public keys are the
//! leaves of the seal key commitments tree, see [`SealKeyCommitmentsMerkleTree`]. Generating all of
//! them is expensive, so it is done once per identity, and the roots of the subtrees of the tree
//! are stored on disk, see [`SealKeyCommitments::open_or_create()`].
//!
//! Keeping the public keys of all seal keys in memory would take too much space. The seal key
//! commitments tree is the same as [`SealKeyCommitmentsTopMerkleTree`] over the roots of its
//! subtrees ([`SealKeyCommitmentsSubtreeMerkleTree`]), so only the roots of subtrees are kept, and
//! the public keys of one subtree are generated again to seal with its seal keys, see
//! [`SealKeyCommitments::prepare_subtree()`].
//!
//! [`SealKeyCommitmentsMerkleTree`]: ab_core_primitives::trees::SealKeyCommitmentsMerkleTree

#[cfg(test)]
mod tests;

use ab_core_primitives::block::header::{BlockHeaderWotsPlusCSeal, SealKeyCommitmentProof};
use ab_core_primitives::farm_commitments::FarmCommitmentsHashingKeys;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::trees::SealKeyCommitmentsMerkleHasher;
use ab_core_primitives::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealSecretSeed,
};
use ab_merkle_tree::balanced::BalancedMerkleTree;
use rayon::prelude::*;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::{fmt, fs, io};
use thiserror::Error;
use tracing::{info, warn};

/// Number of leaves of [`SealKeyCommitmentsSubtreeMerkleTree`], public keys of consecutive key
/// indices
pub const SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES: usize = 2usize.pow(8);
/// Number of leaves of [`SealKeyCommitmentsTopMerkleTree`], one per subtree
pub const SEAL_KEY_COMMITMENTS_TOP_LEAVES: usize = 2usize.pow(12);

const {
    assert!(
        SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES.ilog2() + SEAL_KEY_COMMITMENTS_TOP_LEAVES.ilog2()
            == WotsPlusCSealKeyIndex::NUM_KEYS.ilog2(),
        "Subtrees and top levels make up the whole seal key commitments tree"
    );
}

/// Subtree of the seal key commitments tree over public keys of consecutive key indices.
///
/// The seal key commitments tree is the same as [`SealKeyCommitmentsTopMerkleTree`] over the roots
/// of its subtrees, which allows working with one subtree of keys at a time instead of keeping all
/// leaves, see [`SealKeyCommitmentsMerkleTree`].
///
/// [`SealKeyCommitmentsMerkleTree`]: ab_core_primitives::trees::SealKeyCommitmentsMerkleTree
pub type SealKeyCommitmentsSubtreeMerkleTree<'a, 'key> = BalancedMerkleTree<
    'a,
    SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES,
    SealKeyCommitmentsMerkleHasher<'key>,
>;
/// Top levels of the seal key commitments tree over the roots of its subtrees, see
/// [`SealKeyCommitmentsSubtreeMerkleTree`]
pub type SealKeyCommitmentsTopMerkleTree<'a, 'key> =
    BalancedMerkleTree<'a, SEAL_KEY_COMMITMENTS_TOP_LEAVES, SealKeyCommitmentsMerkleHasher<'key>>;

/// Number of nodes in the path of a public key in its subtree
const SUBTREE_PATH_LENGTH: usize = {
    let Ok(length) = usize::try_from(SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES.ilog2()) else {
        unreachable!();
    };
    length
};
/// Number of nodes in the path of the root of a subtree in the top levels
const TOP_PATH_LENGTH: usize = {
    let Ok(length) = usize::try_from(SEAL_KEY_COMMITMENTS_TOP_LEAVES.ilog2()) else {
        unreachable!();
    };
    length
};

/// Errors of seal key commitments
#[derive(Debug, Error)]
pub enum SealKeyCommitmentsError {
    /// Public keys of a subtree don't match the stored root of the subtree
    #[error(
        "Public keys of subtree {subtree_index} don't match the stored root of the subtree, seal \
        key commitments don't belong to this secret seed or are corrupted"
    )]
    SubtreeRootMismatch {
        /// Index of the subtree
        subtree_index: usize,
    },
    /// The seal key was prepared for seal key commitments with another root, see
    /// [`PreparedSealKey`]
    #[error("Seal key {key_index:?} was prepared for seal key commitments of another farm")]
    PreparedForOtherSealKeyCommitments {
        /// Index of the seal key
        key_index: WotsPlusCSealKeyIndex,
    },
    /// Signing failed, see [`WotsPlusCSealSecretSeed::sign()`]
    #[error("Signing with seal key {key_index:?} failed")]
    SigningFailed {
        /// Index of the seal key
        key_index: WotsPlusCSealKeyIndex,
    },
}

/// Errors of reading seal key commitments from a file
#[derive(Debug, Error)]
pub enum SealKeyCommitmentsFileError {
    /// I/O error
    #[error("Seal key commitments I/O error: {0}")]
    Io(#[from] io::Error),
    /// The file has the wrong size
    #[error("Seal key commitments file has size {size}, expected {expected}")]
    WrongSize {
        /// Size of the file
        size: usize,
        /// Expected size
        expected: usize,
    },
    /// The checksum doesn't match the contents, which happens after a torn write
    #[error("Seal key commitments file checksum mismatch")]
    ChecksumMismatch,
    /// The stored root doesn't match the stored roots of subtrees, which happens when the file
    /// belongs to another identity, whose seal key commitments tree is keyed differently
    #[error("Seal key commitments file doesn't belong to this identity")]
    RootMismatch,
}

/// Seal key prepared for sealing, see [`PreparedSealKeySubtree::prepare()`].
///
/// It is bound to the seal key commitments it was prepared for, sealing with it consumes it, see
/// [`SealKeyCommitments::seal()`]. Nothing prevents preparing the same seal key again, using each
/// seal key only once is up to the caller.
#[derive(Debug)]
pub struct PreparedSealKey {
    key_index: WotsPlusCSealKeyIndex,
    path: SealKeyCommitmentProof,
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
}

impl PreparedSealKey {
    /// Index of the seal key
    pub fn key_index(&self) -> WotsPlusCSealKeyIndex {
        self.key_index
    }
}

#[derive(Debug)]
struct PreparedSealKeySubtreeInner {
    subtree_index: usize,
    /// Paths of public keys of the subtree in the subtree
    subtree_paths: [[[u8; WotsPlusCSealPublicKey::SIZE]; SUBTREE_PATH_LENGTH];
        SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES],
    /// Path of the root of the subtree in the top levels of the seal key commitments tree
    top_path: [[u8; WotsPlusCSealPublicKey::SIZE]; TOP_PATH_LENGTH],
    /// Root of the seal key commitments the subtree was prepared for
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
}

/// Subtree of the seal key commitments tree prepared for sealing with its seal keys, see
/// [`SealKeyCommitments::prepare_subtree()`].
///
/// It is cheap to clone, clones share the prepared paths.
#[derive(Debug, Clone)]
pub struct PreparedSealKeySubtree {
    inner: Arc<PreparedSealKeySubtreeInner>,
}

impl PreparedSealKeySubtree {
    /// Prepare the seal key at `key_index` for sealing, see [`SealKeyCommitments::seal()`].
    ///
    /// Returns `None` if the seal key is not in this subtree. The same seal key can be prepared
    /// any number of times, using each seal key only once is up to the caller.
    pub fn prepare(&self, key_index: WotsPlusCSealKeyIndex) -> Option<PreparedSealKey> {
        let inner = &*self.inner;
        let leaf_index = usize::from(key_index);
        if leaf_index / SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES != inner.subtree_index {
            return None;
        }
        let subtree_path = inner
            .subtree_paths
            .get(leaf_index % SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES)
            .expect("Remainder is below the number of leaves of a subtree; qed");

        let mut path = SealKeyCommitmentProof::default();
        let (path_in_subtree, path_in_top) = path.split_at_mut(subtree_path.len());
        path_in_subtree.copy_from_slice(subtree_path);
        path_in_top.copy_from_slice(&inner.top_path);

        Some(PreparedSealKey {
            key_index,
            path,
            seal_key_commitments_root: inner.seal_key_commitments_root,
        })
    }
}

/// Seal key commitments of a farm.
///
/// Holds the roots of all subtrees of the seal key commitments tree and its root. The public keys
/// of a subtree are generated again from the secret seed to seal with one of its seal keys, see
/// [`Self::prepare_subtree()`].
pub struct SealKeyCommitments {
    secret_seed: WotsPlusCSealSecretSeed,
    hashing_keys: FarmCommitmentsHashingKeys,
    subtree_roots: Box<[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES]>,
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
}

impl fmt::Debug for SealKeyCommitments {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealKeyCommitments")
            .field("hashing_keys", &self.hashing_keys)
            .field("seal_key_commitments_root", &self.seal_key_commitments_root)
            .finish_non_exhaustive()
    }
}

impl SealKeyCommitments {
    /// Name of the file with seal key commitments in the farm directory
    pub const FILE_NAME: &'static str = "seal_key_commitments.bin";
    /// Size of the file with seal key commitments.
    ///
    /// The file contains the roots of all subtrees, the root of the seal key commitments tree and a
    /// BLAKE3 checksum of both, in this order.
    pub const FILE_SIZE: usize =
        (SEAL_KEY_COMMITMENTS_TOP_LEAVES + 1) * WotsPlusCSealPublicKey::SIZE + Blake3Hash::SIZE;

    /// Generate seal key commitments of the farm with `secret_seed` and `identity_hash`.
    ///
    /// Generates all [`WotsPlusCSealKeyIndex::NUM_KEYS`] seal keys, which is very expensive.
    /// Subtrees are generated in parallel on the current rayon thread pool, call this inside
    /// [`rayon::ThreadPool::install()`] to choose the thread pool.
    pub fn new(secret_seed: &WotsPlusCSealSecretSeed, identity_hash: &Blake3Hash) -> Self {
        let hashing_keys = FarmCommitmentsHashingKeys::derive(identity_hash);

        let mut subtree_roots = Box::new([[0; WotsPlusCSealPublicKey::SIZE]; _]);
        subtree_roots
            .par_iter_mut()
            .enumerate()
            .for_each(|(subtree_index, subtree_root)| {
                *subtree_root = SealKeyCommitmentsSubtreeMerkleTree::compute_root_only(
                    &hashing_keys.seal_key_commitments_tree_key,
                    &Self::subtree_public_keys(secret_seed, &hashing_keys, subtree_index),
                );
            });

        Self::from_subtree_roots(secret_seed, identity_hash, subtree_roots)
    }

    /// Create seal key commitments of the farm with `secret_seed` and `identity_hash` from the
    /// roots of their subtrees computed earlier.
    ///
    /// A wrong root of a subtree is detected when the subtree is prepared for sealing, see
    /// [`Self::prepare_subtree()`].
    fn from_subtree_roots(
        secret_seed: &WotsPlusCSealSecretSeed,
        identity_hash: &Blake3Hash,
        subtree_roots: Box<[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES]>,
    ) -> Self {
        let hashing_keys = FarmCommitmentsHashingKeys::derive(identity_hash);
        let seal_key_commitments_root = SealKeyCommitmentsTopMerkleTree::compute_root_only(
            &hashing_keys.seal_key_commitments_tree_key,
            &subtree_roots,
        );

        Self {
            secret_seed: *secret_seed,
            hashing_keys,
            subtree_roots,
            seal_key_commitments_root,
        }
    }

    /// Open seal key commitments stored in the file at `path`, or generate and store them if the
    /// file is missing or invalid.
    ///
    /// Generating them is very expensive, see [`Self::new()`]. A file that was written only
    /// partially, is corrupted or belongs to another identity is detected and replaced.
    pub fn open_or_create(
        path: &Path,
        secret_seed: &WotsPlusCSealSecretSeed,
        identity_hash: &Blake3Hash,
    ) -> io::Result<Self> {
        match Self::read_from(path, secret_seed, identity_hash) {
            Ok(Some(seal_key_commitments)) => {
                return Ok(seal_key_commitments);
            }
            Ok(None) => {
                info!("Generating seal key commitments, this may take a while");
            }
            Err(SealKeyCommitmentsFileError::Io(error)) => {
                return Err(error);
            }
            Err(error) => {
                warn!(
                    %error,
                    "Seal key commitments file is invalid, generating seal key commitments again, \
                    this may take a while"
                );
            }
        }

        let seal_key_commitments = Self::new(secret_seed, identity_hash);
        seal_key_commitments.write_to(path)?;
        info!("Seal key commitments generated");

        Ok(seal_key_commitments)
    }

    /// Read seal key commitments of the farm with `secret_seed` and `identity_hash` from the file
    /// at `path`, written by [`Self::write_to()`].
    ///
    /// Returns `Ok(None)` if the file doesn't exist. The root of the seal key commitments tree is
    /// computed from the roots of subtrees again and compared with the stored root.
    fn read_from(
        path: &Path,
        secret_seed: &WotsPlusCSealSecretSeed,
        identity_hash: &Blake3Hash,
    ) -> Result<Option<Self>, SealKeyCommitmentsFileError> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    return Ok(None);
                }

                return Err(error.into());
            }
        };

        let Ok(bytes) = <&[u8; Self::FILE_SIZE]>::try_from(bytes.as_slice()) else {
            return Err(SealKeyCommitmentsFileError::WrongSize {
                size: bytes.len(),
                expected: Self::FILE_SIZE,
            });
        };
        let (contents, checksum) = bytes.split_at(Self::FILE_SIZE - Blake3Hash::SIZE);
        if blake3::hash(contents).as_bytes() != checksum {
            return Err(SealKeyCommitmentsFileError::ChecksumMismatch);
        }

        let (subtree_roots_bytes, seal_key_commitments_root) =
            contents.split_at(SEAL_KEY_COMMITMENTS_TOP_LEAVES * WotsPlusCSealPublicKey::SIZE);
        let mut subtree_roots = Box::new([[0; WotsPlusCSealPublicKey::SIZE]; _]);
        subtree_roots
            .as_flattened_mut()
            .copy_from_slice(subtree_roots_bytes);

        let seal_key_commitments =
            Self::from_subtree_roots(secret_seed, identity_hash, subtree_roots);
        if seal_key_commitments.seal_key_commitments_root != seal_key_commitments_root {
            return Err(SealKeyCommitmentsFileError::RootMismatch);
        }

        Ok(Some(seal_key_commitments))
    }

    /// Write seal key commitments to the file at `path`, see [`Self::FILE_SIZE`] for the format.
    ///
    /// The file is written in place and synced to disk. If writing is interrupted, the checksum
    /// doesn't match and [`Self::open_or_create()`] generates seal key commitments again.
    fn write_to(&self, path: &Path) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(Self::FILE_SIZE);
        bytes.extend_from_slice(self.subtree_roots.as_flattened());
        bytes.extend_from_slice(&self.seal_key_commitments_root);
        let checksum = blake3::hash(&bytes);
        bytes.extend_from_slice(checksum.as_bytes());

        let mut file = File::create(path)?;
        file.write_all(&bytes)?;
        file.sync_data()
    }

    /// Root of the seal key commitments tree
    pub fn seal_key_commitments_root(&self) -> [u8; WotsPlusCSealPublicKey::SIZE] {
        self.seal_key_commitments_root
    }

    /// Prepare the subtree with the seal key at `key_index` for sealing.
    ///
    /// Generates the public keys of the subtree again, which is expensive, and computes the paths
    /// of all its seal keys, so that sealing with any of them only signs, see
    /// [`PreparedSealKeySubtree::prepare()`] and [`Self::seal()`]. Keys are used in order, so the
    /// subtree of the next key can be prepared ahead of time.
    pub fn prepare_subtree(
        &self,
        key_index: WotsPlusCSealKeyIndex,
    ) -> Result<PreparedSealKeySubtree, SealKeyCommitmentsError> {
        let subtree_index = usize::from(key_index) / SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES;
        let seal_key_commitments_tree_key = &self.hashing_keys.seal_key_commitments_tree_key;

        let subtree_public_keys =
            Self::subtree_public_keys(&self.secret_seed, &self.hashing_keys, subtree_index);
        let subtree = SealKeyCommitmentsSubtreeMerkleTree::new(
            seal_key_commitments_tree_key,
            &subtree_public_keys,
        );
        // Wrong stored roots would result in seals that don't recover the root of the farm, so
        // they are checked before they are used
        let subtree_root = self.subtree_roots.get(subtree_index).expect(
            "Subtree index is below the number of subtrees, key index is below `NUM_KEYS`; qed",
        );
        if subtree.root() != *subtree_root {
            return Err(SealKeyCommitmentsError::SubtreeRootMismatch { subtree_index });
        }

        let top_path = SealKeyCommitmentsTopMerkleTree::new_boxed(
            seal_key_commitments_tree_key,
            &self.subtree_roots,
        )
        .all_proofs()
        .nth(subtree_index)
        .expect(
            "Subtree index is below the number of subtrees, key index is below `NUM_KEYS`; qed",
        );

        let mut inner = Arc::new(PreparedSealKeySubtreeInner {
            subtree_index,
            subtree_paths: [[[0; WotsPlusCSealPublicKey::SIZE]; _]; _],
            top_path,
            seal_key_commitments_root: self.seal_key_commitments_root,
        });
        let subtree_paths = &mut Arc::get_mut(&mut inner)
            .expect("Just created, not shared yet; qed")
            .subtree_paths;
        for (subtree_path, proof) in subtree_paths.iter_mut().zip(subtree.all_proofs()) {
            *subtree_path = proof;
        }

        Ok(PreparedSealKeySubtree { inner })
    }

    /// Seal `pre_seal_hash` with a prepared seal key.
    ///
    /// Only signs, the path of the seal key was computed when it was prepared, see
    /// [`PreparedSealKeySubtree::prepare()`]. Fails if the seal key was prepared for other seal key
    /// commitments, or if signing fails, which in practice never happens.
    ///
    /// # Security
    ///
    /// A seal key must never seal two different pre-seal hashes, see
    /// [`WotsPlusCSealSecretSeed::sign()`]. Prepared seal keys don't track that, the caller must
    /// use each seal key only once.
    pub fn seal(
        &self,
        prepared_seal_key: PreparedSealKey,
        pre_seal_hash: &Blake3Hash,
    ) -> Result<BlockHeaderWotsPlusCSeal, SealKeyCommitmentsError> {
        let PreparedSealKey {
            key_index,
            path,
            seal_key_commitments_root,
        } = prepared_seal_key;

        // A seal key prepared for another farm would sign with the seal key of this farm at the
        // same index, whose public key is not in the path
        if seal_key_commitments_root != self.seal_key_commitments_root {
            return Err(SealKeyCommitmentsError::PreparedForOtherSealKeyCommitments { key_index });
        }

        let signature = self
            .secret_seed
            .sign(
                &self.hashing_keys.wots_public_seed,
                key_index,
                pre_seal_hash,
            )
            .ok_or(SealKeyCommitmentsError::SigningFailed { key_index })?;

        Ok(BlockHeaderWotsPlusCSeal {
            key_index,
            path,
            signature,
        })
    }

    /// Public keys of seal keys in subtree `subtree_index` of the seal key commitments tree
    fn subtree_public_keys(
        secret_seed: &WotsPlusCSealSecretSeed,
        hashing_keys: &FarmCommitmentsHashingKeys,
        subtree_index: usize,
    ) -> [[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES] {
        let first_key_index = subtree_index
            .checked_mul(SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES)
            .expect("Subtree index is below the number of subtrees; qed");

        let mut public_keys = [[0; WotsPlusCSealPublicKey::SIZE]; _];
        for (key_index, public_key) in (first_key_index..).zip(&mut public_keys) {
            let key_index = u32::try_from(key_index)
                .ok()
                .and_then(WotsPlusCSealKeyIndex::new)
                .expect("Subtree index is below the number of subtrees; qed");
            *public_key = *secret_seed
                .public_key(&hashing_keys.wots_public_seed, key_index)
                .as_bytes();
        }

        public_keys
    }
}
