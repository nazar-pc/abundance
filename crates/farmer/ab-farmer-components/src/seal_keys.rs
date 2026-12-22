//! Seal keys of a farm.
//!
//! A farm has [`WotsPlusCSealKeyIndex::NUM_KEYS`] WOTS+C seal keys, their public keys are the
//! leaves of the seal key commitments tree, see [`SealKeyCommitmentsMerkleTree`]. A seal key must
//! never seal two different pre-seal hashes, so seal keys are used in order, and the index of the
//! first seal key that was never handed out is stored durably before a seal key is handed out.
//!
//! [`SealKeys::new()`] returns [`SealKeys`], which seals with seal keys, and [`SealKeysWorker`],
//! which prepares the next seal keys ahead of time and stores the counter of seal keys. Both the
//! counter and seal key commitments are stored in [`SealKeysStorage`], a file of the farm or
//! [`MemorySealKeysStorage`].
//!
//! Generating public keys of all seal keys is expensive, so it is done once per identity and chain,
//! and only the roots of the subtrees of the seal key commitments tree are stored, each subtree has
//! [`SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES`] public keys of consecutive key indices. The seal key
//! commitments tree is the same as a tree over the roots of its subtrees, so public keys of one
//! subtree are generated again to compute paths of its seal keys.
//!
//! Storage starts with two copies of the counter of seal keys, 4 KiB each. A copy holds a sequence
//! number and the index of the first seal key that was never handed out under a BLAKE3 checksum,
//! padded with zeroes. Writes alternate between the copies, and the valid copy with the higher
//! sequence number is the latest one, so a torn write never loses the counter. Bytes are expected
//! to stay intact once they are synced: if the latest copy is corrupted later, the previous copy is
//! used, and the seal key handed out with the latest copy is handed out again. Seal key commitments
//! follow: roots of all subtrees, the root of the seal key commitments tree and a BLAKE3 checksum
//! of both.
//!
//! [`SealKeyCommitmentsMerkleTree`]: ab_core_primitives::trees::SealKeyCommitmentsMerkleTree

#[cfg(test)]
mod tests;

use crate::file_ext::FileExt;
use ab_core_primitives::block::header::{BlockHeaderWotsPlusCSeal, SealKeyCommitmentProof};
use ab_core_primitives::checksum::Blake3Checksummed;
use ab_core_primitives::farm_commitments::SealKeyHashingKeys;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::trees::SealKeyCommitmentsMerkleHasher;
use ab_core_primitives::wots_plus_c_seal::{
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicKey, WotsPlusCSealPublicSeed, WotsPlusCSealSecretSeed,
};
use ab_merkle_tree::balanced::BalancedMerkleTree;
use parity_scale_codec::{Decode, Encode};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::fs::File;
use std::sync::Arc;
use std::{fmt, io};
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// Number of leaves of a subtree of the seal key commitments tree, public keys of consecutive key
/// indices
pub const SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES: usize = 2usize.pow(8);
/// Number of leaves of the top levels of the seal key commitments tree, one per subtree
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
type SealKeyCommitmentsSubtreeMerkleTree<'a, 'key> = BalancedMerkleTree<
    'a,
    SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES,
    SealKeyCommitmentsMerkleHasher<'key>,
>;
/// Top levels of the seal key commitments tree over the roots of its subtrees, see
/// [`SealKeyCommitmentsSubtreeMerkleTree`]
type SealKeyCommitmentsTopMerkleTree<'a, 'key> =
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
/// Number of seal keys that are prepared ahead of their use.
///
/// One solution seals at most three blocks: on the beacon chain, on an intermediate shard and on a
/// leaf shard.
const RESERVED_KEYS: usize = 3;
/// Size of a copy of the counter of seal keys in storage
const COUNTER_COPY_SIZE: usize = 4096;
/// Offset of seal key commitments in storage, after both copies of the counter
const COMMITMENTS_OFFSET: u64 = {
    let Ok(offset) = u64::try_from(2 * COUNTER_COPY_SIZE) else {
        unreachable!();
    };
    offset
};
/// Size of seal key commitments in storage: roots of all subtrees, the root of the seal key
/// commitments tree and a BLAKE3 checksum of both
const COMMITMENTS_SIZE: usize =
    (SEAL_KEY_COMMITMENTS_TOP_LEAVES + 1) * WotsPlusCSealPublicKey::SIZE + Blake3Hash::SIZE;
/// Root of a subtree without real seal keys, see [`RealSealKeySubtrees`]
const PLACEHOLDER_SUBTREE_ROOT: [u8; WotsPlusCSealPublicKey::SIZE] =
    [0; WotsPlusCSealPublicKey::SIZE];

/// Errors of seal keys
#[derive(Debug, Error)]
pub enum SealKeysError {
    /// I/O error of seal keys storage
    #[error("Seal keys I/O error: {0}")]
    Io(#[from] io::Error),
    /// Neither of the copies of the counter of seal keys is valid
    #[error(
        "Neither of the copies of the counter of seal keys is valid, using the identity without it \
        could reuse seal keys, so the identity can't be used anymore"
    )]
    InvalidCounter,
    /// Public keys of a subtree don't match the stored root of the subtree
    #[error(
        "Public keys of subtree {subtree_index} don't match the stored root of the subtree, seal \
        key commitments don't belong to this secret seed or are corrupted"
    )]
    SubtreeRootMismatch {
        /// Index of the subtree
        subtree_index: usize,
    },
    /// No more seal keys, all of them were handed out or [`SealKeysWorker`] stopped
    #[error("No more seal keys, all of them were handed out or the seal keys worker stopped")]
    NoSealKeys,
    /// Signing failed, see [`WotsPlusCSealSecretSeed::sign()`]
    #[error("Signing with seal key {key_index:?} failed")]
    SigningFailed {
        /// Index of the seal key
        key_index: WotsPlusCSealKeyIndex,
    },
}

/// Storage of seal keys of [`SealKeys::STORAGE_SIZE`] bytes, see the [module documentation](self)
/// for its contents.
///
/// Only one instance of [`SealKeys`] may use the same storage at a time, otherwise seal keys can be
/// used more than once.
pub trait SealKeysStorage {
    /// Read exactly `buffer.len()` bytes at `offset` into `buffer`
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()>;

    /// Write all of `bytes` at `offset`
    fn write_all_at(&self, bytes: &[u8], offset: u64) -> io::Result<()>;

    /// Wait for written bytes to be stored durably
    fn sync_data(&self) -> io::Result<()>;
}

impl SealKeysStorage for File {
    #[inline]
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()> {
        FileExt::read_exact_at(self, buffer, offset)
    }

    #[inline]
    fn write_all_at(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        FileExt::write_all_at(self, bytes, offset)
    }

    #[inline]
    fn sync_data(&self) -> io::Result<()> {
        File::sync_data(self)
    }
}

/// Number of subtrees of the seal key commitments tree with real seal keys, the first ones.
///
/// Farms use [`Self::ALL`]. Generating public keys of all seal keys is expensive, so a small farm,
/// for example in tests, can have real seal keys in the first subtrees only, roots of the other
/// subtrees are a fixed placeholder. Its seals are valid, since verification only checks the path
/// of the public key of a seal key to the root, but it runs out of seal keys after
/// [`SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES`] seal keys per real subtree.
///
/// The root of seal key commitments depends on the number of real subtrees, so changing it for a
/// farm invalidates the sectors plotted before.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct RealSealKeySubtrees(usize);

impl RealSealKeySubtrees {
    /// All subtrees have real seal keys
    pub const ALL: Self = Self(SEAL_KEY_COMMITMENTS_TOP_LEAVES);

    /// Create a new instance, returns `None` unless `num_subtrees` is in
    /// `1..=SEAL_KEY_COMMITMENTS_TOP_LEAVES`
    #[inline]
    pub const fn new(num_subtrees: usize) -> Option<Self> {
        if num_subtrees > 0 && num_subtrees <= SEAL_KEY_COMMITMENTS_TOP_LEAVES {
            Some(Self(num_subtrees))
        } else {
            None
        }
    }

    /// Number of subtrees with real seal keys
    fn num_subtrees(self) -> usize {
        self.0
    }

    /// Number of real seal keys, seal keys at or above it count as used
    fn num_keys(self) -> u32 {
        self.0
            .checked_mul(SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES)
            .and_then(|num_keys| u32::try_from(num_keys).ok())
            .expect("At most all subtrees, whose leaves are `NUM_KEYS`; qed")
    }
}

/// Counter of seal keys, stored in two copies
#[derive(Debug, Default, Copy, Clone, Eq, PartialEq, Encode, Decode)]
struct SealKeyCounter {
    /// Sequence number of the write, the valid copy with the higher sequence number is the latest
    sequence_number: u64,
    /// Index of the first seal key that was never handed out, it is at most
    /// [`WotsPlusCSealKeyIndex::NUM_KEYS`], which means that all seal keys were handed out
    next_seal_key_index: u32,
}

impl SealKeyCounter {
    /// Offset of the copy that a write with `sequence_number` goes to, writes alternate between the
    /// two copies
    fn offset(sequence_number: u64) -> u64 {
        if sequence_number.is_multiple_of(2) {
            0
        } else {
            u64::try_from(COUNTER_COPY_SIZE).expect("Small constant fits into `u64`; qed")
        }
    }

    /// Read the latest valid copy from `storage`, `None` if neither of the copies is valid
    fn read_latest<Storage>(storage: &Storage) -> io::Result<Option<Self>>
    where
        Storage: SealKeysStorage,
    {
        let mut copies = [[0; COUNTER_COPY_SIZE]; 2];
        storage.read_exact_at(copies.as_flattened_mut(), 0)?;

        Ok(copies
            .into_iter()
            .filter_map(|copy| {
                let Blake3Checksummed(counter) =
                    Blake3Checksummed::<Self>::decode(&mut copy.as_slice()).ok()?;

                (counter.next_seal_key_index <= WotsPlusCSealKeyIndex::NUM_KEYS).then_some(counter)
            })
            .max_by_key(|counter| counter.sequence_number))
    }

    /// Write to the copy for the sequence number and wait for it to be stored durably
    fn write<Storage>(&self, storage: &Storage) -> io::Result<()>
    where
        Storage: SealKeysStorage,
    {
        let mut copy = [0; COUNTER_COPY_SIZE];
        Blake3Checksummed(self).encode_to(&mut copy.as_mut_slice());

        storage.write_all_at(&copy, Self::offset(self.sequence_number))?;
        storage.sync_data()
    }
}

/// Seal key prepared by [`SealKeysWorker`], its path is computed ahead of time
#[derive(Debug)]
struct PreparedSealKey {
    key_index: WotsPlusCSealKeyIndex,
    path: SealKeyCommitmentProof,
}

/// Subtree of the seal key commitments tree prepared for sealing with its seal keys
struct PreparedSealKeySubtree {
    subtree_index: usize,
    /// Paths of public keys of the subtree in the subtree
    subtree_paths: Box<
        [[[u8; WotsPlusCSealPublicKey::SIZE]; SUBTREE_PATH_LENGTH];
            SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES],
    >,
    /// Path of the root of the subtree in the top levels of the seal key commitments tree
    top_path: [[u8; WotsPlusCSealPublicKey::SIZE]; TOP_PATH_LENGTH],
}

/// Public keys of seal keys in subtree `subtree_index` of the seal key commitments tree
fn subtree_public_keys(
    secret_seed: &WotsPlusCSealSecretSeed,
    wots_public_seed: &WotsPlusCSealPublicSeed,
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
            .public_key(wots_public_seed, key_index)
            .as_bytes();
    }

    public_keys
}

/// Read roots of subtrees and the root of seal key commitments from `storage`, written by
/// [`write_seal_key_commitments()`].
///
/// Returns `None` if they are not valid for `hashing_keys` and `real_subtrees`: the checksum
/// doesn't match after a torn write, roots of subtrees without real seal keys are not placeholders
/// or roots of subtrees with real seal keys are, or the stored root is not the root of the stored
/// roots of subtrees, which also happens for another identity or another chain, whose tree is keyed
/// differently.
#[expect(
    clippy::type_complexity,
    reason = "Roots of subtrees and the root are used together right away"
)]
fn read_seal_key_commitments<Storage>(
    storage: &Storage,
    hashing_keys: &SealKeyHashingKeys,
    real_subtrees: RealSealKeySubtrees,
) -> io::Result<
    Option<(
        Box<[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES]>,
        [u8; WotsPlusCSealPublicKey::SIZE],
    )>,
>
where
    Storage: SealKeysStorage,
{
    let mut bytes = Box::new([0; COMMITMENTS_SIZE]);
    storage.read_exact_at(bytes.as_mut_slice(), COMMITMENTS_OFFSET)?;
    let (contents, checksum) = bytes.split_at(COMMITMENTS_SIZE - Blake3Hash::SIZE);
    if blake3::hash(contents).as_bytes() != checksum {
        return Ok(None);
    }

    let (subtree_roots_bytes, seal_key_commitments_root) =
        contents.split_at(SEAL_KEY_COMMITMENTS_TOP_LEAVES * WotsPlusCSealPublicKey::SIZE);
    let mut subtree_roots = Box::new([[0; WotsPlusCSealPublicKey::SIZE]; _]);
    subtree_roots
        .as_flattened_mut()
        .copy_from_slice(subtree_roots_bytes);
    let seal_key_commitments_root =
        <[u8; WotsPlusCSealPublicKey::SIZE]>::try_from(seal_key_commitments_root)
            .expect("The rest of the contents is the root; qed");

    if subtree_roots
        .iter()
        .enumerate()
        .any(|(subtree_index, subtree_root)| {
            (subtree_index < real_subtrees.num_subtrees())
                == (*subtree_root == PLACEHOLDER_SUBTREE_ROOT)
        })
    {
        return Ok(None);
    }

    if SealKeyCommitmentsTopMerkleTree::compute_root_only(
        &hashing_keys.seal_key_commitments_tree_key,
        &subtree_roots,
    ) != seal_key_commitments_root
    {
        return Ok(None);
    }

    Ok(Some((subtree_roots, seal_key_commitments_root)))
}

/// Write roots of subtrees and the root of seal key commitments to `storage` and wait for them to
/// be stored durably
fn write_seal_key_commitments<Storage>(
    storage: &Storage,
    subtree_roots: &[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES],
    seal_key_commitments_root: &[u8; WotsPlusCSealPublicKey::SIZE],
) -> io::Result<()>
where
    Storage: SealKeysStorage,
{
    let mut bytes = Box::new([0; COMMITMENTS_SIZE]);
    let (contents, checksum) = bytes.split_at_mut(COMMITMENTS_SIZE - Blake3Hash::SIZE);
    let (subtree_roots_bytes, root_bytes) =
        contents.split_at_mut(SEAL_KEY_COMMITMENTS_TOP_LEAVES * WotsPlusCSealPublicKey::SIZE);
    subtree_roots_bytes.copy_from_slice(subtree_roots.as_flattened());
    root_bytes.copy_from_slice(seal_key_commitments_root);
    checksum.copy_from_slice(blake3::hash(contents).as_bytes());

    storage.write_all_at(bytes.as_slice(), COMMITMENTS_OFFSET)?;
    storage.sync_data()
}

/// Worker that hands out seal keys to [`SealKeys`], [`SealKeys::new()`] returns it
#[must_use = "Seal keys are not handed out unless the worker is running"]
pub struct SealKeysWorker<Storage> {
    storage: Storage,
    secret_seed: WotsPlusCSealSecretSeed,
    hashing_keys: SealKeyHashingKeys,
    subtree_roots: Box<[[u8; WotsPlusCSealPublicKey::SIZE]; SEAL_KEY_COMMITMENTS_TOP_LEAVES]>,
    /// The latest written counter of seal keys
    counter: SealKeyCounter,
    /// Number of real seal keys, see [`RealSealKeySubtrees`]
    num_keys: u32,
    key_sender: mpsc::Sender<PreparedSealKey>,
}

impl<Storage> fmt::Debug for SealKeysWorker<Storage> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealKeysWorker")
            .field("hashing_keys", &self.hashing_keys)
            .field("counter", &self.counter)
            .field("num_keys", &self.num_keys)
            .finish_non_exhaustive()
    }
}

impl<Storage> SealKeysWorker<Storage>
where
    Storage: SealKeysStorage,
{
    /// Run the worker until [`SealKeys`] is dropped or all seal keys are handed out, returns an
    /// error if writing the counter fails or a stored root of a subtree is wrong.
    ///
    /// The worker keeps three seal keys prepared ahead of their use. Before handing out a seal key,
    /// it durably stores the index after it as the index of the first seal key that was never
    /// handed out, so a seal key is never handed out again, even after a crash. A restart skips
    /// seal keys that were handed out but not used, at most three of them.
    ///
    /// NOTE: Returned future is async, but does blocking operations and should be running in
    /// dedicated thread.
    pub async fn run(mut self) -> Result<(), SealKeysError> {
        // Subtree of the last seal key that was handed out
        let mut prepared_subtree = None::<PreparedSealKeySubtree>;

        loop {
            let next_seal_key_index = self.counter.next_seal_key_index;
            if next_seal_key_index >= self.num_keys {
                warn!(
                    "All seal keys were handed out, no more blocks can be sealed once they are used"
                );
                return Ok(());
            }

            let Ok(permit) = self.key_sender.reserve().await else {
                // Seal keys were dropped
                return Ok(());
            };

            self.counter = SealKeyCounter {
                sequence_number: self
                    .counter
                    .sequence_number
                    .checked_add(1)
                    .expect("There are never as many writes as `u64::MAX`; qed"),
                next_seal_key_index: next_seal_key_index
                    .checked_add(1)
                    .expect("Key index is below the number of seal keys; qed"),
            };
            self.counter.write(&self.storage)?;

            let key_index = WotsPlusCSealKeyIndex::new(next_seal_key_index)
                .expect("Key index is below the number of real seal keys; qed");
            let leaf_index = usize::from(key_index);
            let subtree_index = leaf_index / SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES;

            let prepared_subtree = if let Some(prepared_subtree) = &mut prepared_subtree
                && prepared_subtree.subtree_index == subtree_index
            {
                prepared_subtree
            } else {
                prepared_subtree.insert(self.prepare_subtree(subtree_index)?)
            };

            let subtree_path = prepared_subtree
                .subtree_paths
                .get(leaf_index % SEAL_KEY_COMMITMENTS_SUBTREE_LEAVES)
                .expect("Remainder is below the number of leaves of a subtree; qed");
            let mut path = SealKeyCommitmentProof::default();
            let (path_in_subtree, path_in_top) = path.split_at_mut(SUBTREE_PATH_LENGTH);
            path_in_subtree.copy_from_slice(subtree_path);
            path_in_top.copy_from_slice(&prepared_subtree.top_path);

            permit.send(PreparedSealKey { key_index, path });
        }
    }

    /// Prepare subtree `subtree_index` for sealing with its seal keys.
    ///
    /// Generates public keys of the subtree again and computes paths of all its seal keys.
    fn prepare_subtree(
        &self,
        subtree_index: usize,
    ) -> Result<PreparedSealKeySubtree, SealKeysError> {
        let seal_key_commitments_tree_key = &self.hashing_keys.seal_key_commitments_tree_key;

        let subtree_public_keys = subtree_public_keys(
            &self.secret_seed,
            &self.hashing_keys.wots_public_seed,
            subtree_index,
        );
        let subtree = SealKeyCommitmentsSubtreeMerkleTree::new(
            seal_key_commitments_tree_key,
            &subtree_public_keys,
        );
        // Wrong stored roots would result in seals that don't recover the root of the farm, so
        // they are checked before they are used
        let subtree_root = self
            .subtree_roots
            .get(subtree_index)
            .expect("Subtree index is below the number of subtrees; qed");
        if subtree.root() != *subtree_root {
            return Err(SealKeysError::SubtreeRootMismatch { subtree_index });
        }

        let top_path = SealKeyCommitmentsTopMerkleTree::new_boxed(
            seal_key_commitments_tree_key,
            &self.subtree_roots,
        )
        .all_proofs()
        .nth(subtree_index)
        .expect("Subtree index is below the number of subtrees; qed");

        let mut subtree_paths = Box::new([[[0; WotsPlusCSealPublicKey::SIZE]; _]; _]);
        for (subtree_path, proof) in subtree_paths.iter_mut().zip(subtree.all_proofs()) {
            *subtree_path = proof;
        }

        Ok(PreparedSealKeySubtree {
            subtree_index,
            subtree_paths,
            top_path,
        })
    }
}

/// Seals with seal keys of a farm, see the [module documentation](self).
///
/// Seal keys come from [`SealKeysWorker`], which hands out each seal key only once, even after a
/// crash, and prepares them ahead of time, so sealing normally only signs.
#[derive(Debug)]
pub struct SealKeys {
    secret_seed: WotsPlusCSealSecretSeed,
    wots_public_seed: WotsPlusCSealPublicSeed,
    seal_key_commitments_root: [u8; WotsPlusCSealPublicKey::SIZE],
    key_receiver: mpsc::Receiver<PreparedSealKey>,
}

impl SealKeys {
    /// Size of seal keys storage, see the [module documentation](self) for its contents
    pub const STORAGE_SIZE: usize = 2 * COUNTER_COPY_SIZE + COMMITMENTS_SIZE;

    /// Create the counter of seal keys in `storage` for a new identity, before the identity exists.
    ///
    /// Storage must have at least [`Self::STORAGE_SIZE`] bytes. A valid counter that already
    /// exists is kept, since seal keys handed out with it may have been used by an identity that
    /// is restored later, while for another identity it only skips seal keys. A counter without a
    /// valid copy is only written again if its second copy was never written, which is what
    /// interrupted creation leaves, since the second copy is first written when the first seal key
    /// is handed out. Any other counter without a valid copy is an error. Seal key commitments are
    /// generated later, see [`Self::new()`].
    pub fn create<Storage>(storage: &Storage) -> Result<(), SealKeysError>
    where
        Storage: SealKeysStorage,
    {
        if let Some(counter) = SealKeyCounter::read_latest(storage)? {
            if counter.next_seal_key_index > 0 {
                warn!(
                    next_seal_key_index = counter.next_seal_key_index,
                    "Counter of seal keys already exists and is kept, the new identity skips seal \
                    keys that were handed out with it"
                );
            }

            return Ok(());
        }

        let mut second_copy = [0; COUNTER_COPY_SIZE];
        storage.read_exact_at(&mut second_copy, SealKeyCounter::offset(1))?;
        if second_copy != [0; COUNTER_COPY_SIZE] {
            return Err(SealKeysError::InvalidCounter);
        }

        Ok(SealKeyCounter::default().write(storage)?)
    }

    /// Open seal keys of the farm with `secret_seed` and `hashing_keys` in `storage`, whose counter
    /// was created with [`Self::create()`].
    ///
    /// `hashing_keys` are derived from the shard membership commitments of the farm, see
    /// [`ShardMembershipCommitments::seal_key_hashing_keys()`].
    ///
    /// [`ShardMembershipCommitments::seal_key_hashing_keys()`]: crate::farm_commitments::ShardMembershipCommitments::seal_key_hashing_keys
    ///
    /// Seal key commitments are generated and stored if they are not stored yet, or are stored for
    /// another identity, another chain or another number of `real_subtrees`. That generates public
    /// keys of all seal keys in real subtrees, which is very expensive, in parallel on the current
    /// rayon thread pool, call this inside [`rayon::ThreadPool::install()`] to choose the thread
    /// pool. Stored roots of subtrees that don't belong to `secret_seed` are detected by the
    /// worker, see [`SealKeysError::SubtreeRootMismatch`].
    ///
    /// Returns seal keys and the worker that hands them out, which needs to be running for
    /// [`Self::seal()`] to work. Nothing is written to the counter until the worker runs, see
    /// [`SealKeysWorker::run()`].
    pub fn new<Storage>(
        storage: Storage,
        secret_seed: &WotsPlusCSealSecretSeed,
        hashing_keys: &SealKeyHashingKeys,
        real_subtrees: RealSealKeySubtrees,
    ) -> Result<(Self, SealKeysWorker<Storage>), SealKeysError>
    where
        Storage: SealKeysStorage,
    {
        let counter =
            SealKeyCounter::read_latest(&storage)?.ok_or(SealKeysError::InvalidCounter)?;
        let hashing_keys = *hashing_keys;

        let (subtree_roots, seal_key_commitments_root) = if let Some(seal_key_commitments) =
            read_seal_key_commitments(&storage, &hashing_keys, real_subtrees)?
        {
            seal_key_commitments
        } else {
            info!("Generating seal key commitments, this may take a while");

            let mut subtree_roots = Box::new([PLACEHOLDER_SUBTREE_ROOT; _]);
            subtree_roots
                .par_iter_mut()
                .take(real_subtrees.num_subtrees())
                .enumerate()
                .for_each(|(subtree_index, subtree_root)| {
                    *subtree_root = SealKeyCommitmentsSubtreeMerkleTree::compute_root_only(
                        &hashing_keys.seal_key_commitments_tree_key,
                        &subtree_public_keys(
                            secret_seed,
                            &hashing_keys.wots_public_seed,
                            subtree_index,
                        ),
                    );
                });
            let seal_key_commitments_root = SealKeyCommitmentsTopMerkleTree::compute_root_only(
                &hashing_keys.seal_key_commitments_tree_key,
                &subtree_roots,
            );
            write_seal_key_commitments(&storage, &subtree_roots, &seal_key_commitments_root)?;

            info!("Seal key commitments generated");
            (subtree_roots, seal_key_commitments_root)
        };

        let num_keys = real_subtrees.num_keys();
        let (key_sender, key_receiver) = mpsc::channel(RESERVED_KEYS);

        let seal_keys = Self {
            secret_seed: *secret_seed,
            wots_public_seed: hashing_keys.wots_public_seed,
            seal_key_commitments_root,
            key_receiver,
        };
        let worker = SealKeysWorker {
            storage,
            secret_seed: *secret_seed,
            hashing_keys,
            subtree_roots,
            counter,
            num_keys,
            key_sender,
        };

        Ok((seal_keys, worker))
    }

    /// Root of the seal key commitments tree
    pub fn seal_key_commitments_root(&self) -> [u8; WotsPlusCSealPublicKey::SIZE] {
        self.seal_key_commitments_root
    }

    /// Seal `pre_seal_hash` with the next seal key.
    ///
    /// Waits for the next seal key from [`SealKeysWorker`], which normally prepared it ahead of
    /// time, and signs with it. Every call uses a new seal key, the seal key is used up even if
    /// signing fails, which in practice never happens. The index of the seal key is
    /// [`BlockHeaderWotsPlusCSeal::key_index`] of the returned seal.
    pub async fn seal(
        &mut self,
        pre_seal_hash: &Blake3Hash,
    ) -> Result<BlockHeaderWotsPlusCSeal, SealKeysError> {
        let Some(PreparedSealKey { key_index, path }) = self.key_receiver.recv().await else {
            return Err(SealKeysError::NoSealKeys);
        };

        let signature = self
            .secret_seed
            .sign(&self.wots_public_seed, key_index, pre_seal_hash)
            .ok_or(SealKeysError::SigningFailed { key_index })?;

        Ok(BlockHeaderWotsPlusCSeal {
            key_index,
            path,
            signature,
        })
    }
}

/// Storage of seal keys in memory, for farms that don't store anything on disk.
///
/// Like any storage, it needs [`SealKeys::create()`] before [`SealKeys::new()`]. Clones share the
/// same bytes, so a clone can be used to open seal keys again after the previous instance is
/// dropped.
#[derive(Clone)]
pub struct MemorySealKeysStorage {
    bytes: Arc<Mutex<Box<[u8; SealKeys::STORAGE_SIZE]>>>,
}

impl fmt::Debug for MemorySealKeysStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemorySealKeysStorage")
            .finish_non_exhaustive()
    }
}

impl Default for MemorySealKeysStorage {
    fn default() -> Self {
        Self {
            bytes: Arc::new(Mutex::new(Box::new([0; _]))),
        }
    }
}

impl SealKeysStorage for MemorySealKeysStorage {
    fn read_exact_at(&self, buffer: &mut [u8], offset: u64) -> io::Result<()> {
        let bytes = self.bytes.lock();
        let maybe_bytes = usize::try_from(offset)
            .ok()
            .and_then(|offset| bytes.get(offset..offset.checked_add(buffer.len())?));
        let Some(bytes) = maybe_bytes else {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Read past the end of seal keys storage",
            ));
        };

        buffer.copy_from_slice(bytes);
        Ok(())
    }

    fn write_all_at(&self, bytes: &[u8], offset: u64) -> io::Result<()> {
        let mut stored_bytes = self.bytes.lock();
        let maybe_stored_bytes = usize::try_from(offset)
            .ok()
            .and_then(|offset| stored_bytes.get_mut(offset..offset.checked_add(bytes.len())?));
        let Some(stored_bytes) = maybe_stored_bytes else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Write past the end of seal keys storage",
            ));
        };

        stored_bytes.copy_from_slice(bytes);
        Ok(())
    }

    #[inline]
    fn sync_data(&self) -> io::Result<()> {
        Ok(())
    }
}
