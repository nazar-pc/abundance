//! Identity secret of a farm

#[cfg(test)]
mod tests;

use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealSecretSeed;
use std::fmt;
use zeroize::Zeroize;

/// Secret of a farm identity, which all secrets of the farm are derived from.
///
/// Every secret is derived with BLAKE3's `derive_key` and its own context, so knowing one of them
/// reveals nothing about the others or the identity secret.
#[derive(Clone)]
pub struct IdentitySecret([u8; IdentitySecret::SIZE]);

impl fmt::Debug for IdentitySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The secret is redacted to not end up in logs
        f.debug_tuple("IdentitySecret").finish_non_exhaustive()
    }
}

impl Drop for IdentitySecret {
    #[inline]
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl IdentitySecret {
    /// Size in bytes
    pub const SIZE: usize = 32;
    /// Context of [`Self::shard_membership_commitments_seed()`]
    const SHARD_MEMBERSHIP_COMMITMENTS_SEED_CONTEXT: &'static str =
        "abundance 2026-12-13 shard membership commitments seed";
    /// Context of [`Self::wots_secret_seed()`]
    const WOTS_SECRET_SEED_CONTEXT: &'static str = "abundance 2026-12-13 WOTS+C secret seed";

    /// Create a new instance
    #[inline(always)]
    pub const fn new(bytes: [u8; Self::SIZE]) -> Self {
        Self(bytes)
    }

    /// Get internal representation.
    ///
    /// The identity secret is also the ed25519 secret key of the farm, whose public key hash is the
    /// identity hash.
    #[inline(always)]
    pub const fn as_bytes(&self) -> &[u8; Self::SIZE] {
        &self.0
    }

    /// Secret seed of shard membership commitment chains of the farm
    #[inline]
    pub fn shard_membership_commitments_seed(&self) -> ShardMembershipCommitmentsSeed {
        ShardMembershipCommitmentsSeed::new(blake3::derive_key(
            Self::SHARD_MEMBERSHIP_COMMITMENTS_SEED_CONTEXT,
            &self.0,
        ))
    }

    /// Secret seed of WOTS+C seal keys of the farm
    #[inline]
    pub fn wots_secret_seed(&self) -> WotsPlusCSealSecretSeed {
        WotsPlusCSealSecretSeed::new(blake3::derive_key(Self::WOTS_SECRET_SEED_CONTEXT, &self.0))
    }
}

// Secrets derived from the same identity secret are distinct only if their contexts are
const {
    let contexts = [
        IdentitySecret::SHARD_MEMBERSHIP_COMMITMENTS_SEED_CONTEXT.as_bytes(),
        IdentitySecret::WOTS_SECRET_SEED_CONTEXT.as_bytes(),
    ];

    let mut i = 0;
    while i < contexts.len() {
        let mut j = i + 1;
        while j < contexts.len() {
            assert!(
                contexts[i] != contexts[j],
                "Contexts of secrets derived from the identity secret must be distinct"
            );
            j += 1;
        }
        i += 1;
    }
}
