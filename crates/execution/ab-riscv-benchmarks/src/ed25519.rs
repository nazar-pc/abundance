//! Primitives related to Ed25519

use ab_io_type::trivial_type::TrivialType;
use core::fmt;
use derive_more::{Deref, From, Into};
use ed25519_dalek::{Signature, SignatureError, Verifier, VerifyingKey};

/// Ed25519 public key
#[derive(
    Default, Copy, Clone, PartialEq, Eq, Ord, PartialOrd, Hash, Deref, From, Into, TrivialType,
)]
#[repr(C)]
pub struct Ed25519PublicKey([u8; Ed25519PublicKey::SIZE]);

impl From<VerifyingKey> for Ed25519PublicKey {
    #[inline(always)]
    fn from(verification_key: VerifyingKey) -> Self {
        Ed25519PublicKey(verification_key.to_bytes())
    }
}

impl fmt::Debug for Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Ed25519PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl AsRef<[u8]> for Ed25519PublicKey {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Ed25519PublicKey {
    /// Public key size in bytes
    pub const SIZE: usize = 32;

    /// Verify Ed25519 signature
    #[inline]
    pub fn verify(&self, signature: &Ed25519Signature, msg: &[u8]) -> Result<(), SignatureError> {
        // TODO: Switch to RFC8032 / NIST validation criteria instead once
        //  https://github.com/dalek-cryptography/curve25519-dalek/issues/626 is resolved
        VerifyingKey::from_bytes(&self.0)?.verify(msg, &Signature::from_bytes(signature))
    }
}

/// Ed25519 signature
#[derive(Copy, Clone, PartialEq, Eq, Ord, PartialOrd, Hash, Deref, From, Into, TrivialType)]
#[repr(C)]
pub struct Ed25519Signature([u8; Ed25519Signature::SIZE]);

impl From<Signature> for Ed25519Signature {
    #[inline(always)]
    fn from(signature: Signature) -> Self {
        Ed25519Signature::from(signature.to_bytes())
    }
}

impl Default for Ed25519Signature {
    fn default() -> Self {
        Self([0; _])
    }
}

impl fmt::Debug for Ed25519Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Ed25519Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl AsRef<[u8]> for Ed25519Signature {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl Ed25519Signature {
    /// Signature size in bytes
    pub const SIZE: usize = 64;
}
