//! Farm identity

use ab_core_primitives::ed25519::{Ed25519PublicKey, Ed25519Signature};
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_farmer_components::identity_secret::IdentitySecret;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use parity_scale_codec::{Decode, Encode};
use rand::TryRng;
use rand::rngs::{SysError, SysRng};
use std::path::Path;
use std::{fs, io};
use thiserror::Error;
use tracing::debug;
use zeroize::{Zeroize, Zeroizing};

#[derive(Debug, Encode, Decode, Zeroize)]
struct IdentityFileContents {
    identity_secret: [u8; IdentitySecret::SIZE],
}

/// Errors happening when trying to create/open single disk farm
#[derive(Debug, Error)]
pub enum IdentityError {
    /// I/O error occurred
    #[error("Identity I/O error: {0}")]
    Io(#[from] io::Error),
    /// Decoding error
    #[error("Decoding error: {0}")]
    Decoding(#[from] parity_scale_codec::Error),
    /// Failed to generate identity seed
    #[error("Failed to generate identity seed: {0}")]
    IdentitySeedGeneration(#[from] SysError),
}

/// Identity of a farm, stored in a file next to the farm.
///
/// Holds the identity secret, which all secrets of the farm are derived from, see
/// [`IdentitySecret`]. Until blocks are sealed with WOTS+C, the identity secret is also the ed25519
/// secret key of the farm.
#[derive(Debug, Clone)]
pub struct Identity {
    identity_secret: IdentitySecret,
}

impl Identity {
    pub(crate) const FILE_NAME: &'static str = "identity.bin";

    /// Size of the identity file on disk
    pub fn file_size() -> usize {
        IdentityFileContents {
            identity_secret: [0; _],
        }
        .encoded_size()
    }

    /// Opens the existing identity, or creates a new one.
    ///
    /// The identity of a farm is opened or created with
    /// [`SingleDiskFarm::open_or_create_identity()`](crate::single_disk_farm::SingleDiskFarm::open_or_create_identity)
    /// instead, which creates its seal keys first.
    pub fn open_or_create<B>(base_directory: B) -> Result<Self, IdentityError>
    where
        B: AsRef<Path>,
    {
        if let Some(identity) = Self::open(base_directory.as_ref())? {
            Ok(identity)
        } else {
            Self::create(base_directory)
        }
    }

    /// Opens the existing identity, returns `Ok(None)` if it doesn't exist
    pub fn open<B>(base_directory: B) -> Result<Option<Self>, IdentityError>
    where
        B: AsRef<Path>,
    {
        let identity_file = base_directory.as_ref().join(Self::FILE_NAME);
        if identity_file.exists() {
            debug!("Opening existing keypair");
            let bytes = Zeroizing::new(fs::read(identity_file)?);
            let identity_file_contents =
                Zeroizing::new(IdentityFileContents::decode(&mut bytes.as_ref())?);

            Ok(Some(Self {
                identity_secret: IdentitySecret::new(identity_file_contents.identity_secret),
            }))
        } else {
            debug!("Existing keypair not found");
            Ok(None)
        }
    }

    /// Creates new identity, overrides identity that might already exist.
    ///
    /// The identity of a farm is created with
    /// [`SingleDiskFarm::open_or_create_identity()`](crate::single_disk_farm::SingleDiskFarm::open_or_create_identity)
    /// instead, which creates its seal keys first.
    pub fn create<B>(base_directory: B) -> Result<Self, IdentityError>
    where
        B: AsRef<Path>,
    {
        let identity_file = base_directory.as_ref().join(Self::FILE_NAME);
        debug!("Generating new keypair");

        let mut identity_file_contents = Zeroizing::new(IdentityFileContents {
            identity_secret: [0; _],
        });
        SysRng.try_fill_bytes(&mut identity_file_contents.identity_secret)?;

        fs::write(
            identity_file,
            Zeroizing::new(identity_file_contents.encode()),
        )?;

        Ok(Self {
            identity_secret: IdentitySecret::new(identity_file_contents.identity_secret),
        })
    }

    /// Returns the public key of the identity
    pub fn public_key(&self) -> Ed25519PublicKey {
        Ed25519PublicKey::from(VerifyingKey::from(&self.signing_key()))
    }

    /// Identity secret, which all secrets of the farm are derived from
    pub fn identity_secret(&self) -> &IdentitySecret {
        &self.identity_secret
    }

    /// Secret seed of shard membership commitment chains of the farm
    pub fn shard_membership_commitments_seed(&self) -> ShardMembershipCommitmentsSeed {
        self.identity_secret.shard_membership_commitments_seed()
    }

    /// Returns the secret key of the identity
    pub fn secret_key(&self) -> [u8; 32] {
        *self.identity_secret.as_bytes()
    }

    /// Sign block's pre-seal hash
    pub fn sign_pre_seal_hash(&self, pre_seal_hash: &Blake3Hash) -> Ed25519Signature {
        Ed25519Signature::from(self.signing_key().sign(pre_seal_hash.as_ref()))
    }

    fn signing_key(&self) -> SigningKey {
        SigningKey::from(self.identity_secret.as_bytes())
    }
}
