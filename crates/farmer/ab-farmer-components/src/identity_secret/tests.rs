use crate::identity_secret::IdentitySecret;

const IDENTITY_SECRET: [u8; IdentitySecret::SIZE] = [1; _];

#[test]
fn identity_secret_debug() {
    assert_eq!(
        format!("{:?}", IdentitySecret::new(IDENTITY_SECRET)),
        "IdentitySecret(..)"
    );
}

/// Secrets are derived with the documented contexts and inputs, which existing farms rely on
#[test]
fn identity_secret_derivations() {
    let identity_secret = IdentitySecret::new(IDENTITY_SECRET);

    assert_eq!(
        identity_secret.identity_hash().as_bytes(),
        &blake3::derive_key("abundance 2026-12-13 identity hash", &IDENTITY_SECRET)
    );

    assert_eq!(
        identity_secret
            .shard_membership_commitments_seed()
            .as_bytes(),
        &blake3::derive_key(
            "abundance 2026-12-13 shard membership commitments seed",
            &IDENTITY_SECRET
        )
    );
    assert_eq!(
        identity_secret.wots_secret_seed().as_bytes(),
        &blake3::derive_key("abundance 2026-12-13 WOTS+C secret seed", &IDENTITY_SECRET)
    );
    assert_eq!(
        *identity_secret.libp2p_secret_key(),
        blake3::derive_key("abundance 2026-12-13 libp2p key", &IDENTITY_SECRET)
    );
}
