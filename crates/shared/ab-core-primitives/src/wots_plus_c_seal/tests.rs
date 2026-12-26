use crate::hashes::Blake3Hash;
#[cfg(feature = "serde")]
use crate::wots_plus_c_seal::WotsPlusCSealPublicKey;
use crate::wots_plus_c_seal::{
    ChainSecretsBlock, ChainStepBlock, HashDomain, MAX_SIGNING_ATTEMPTS, MessageDigestBlock, N,
    PARAMS, PublicKeyInput, RANDOMIZER_BYTES, RandomizerBlock, WotsPlusCSealHasher,
    WotsPlusCSealKeyIndex, WotsPlusCSealPublicSeed, WotsPlusCSealScratch, WotsPlusCSealSecretSeed,
    WotsPlusCSealSignature,
};
use ab_blake3::{const_hash, const_keyed_hash, single_block_keyed_hash};
use ab_io_type::trivial_type::TrivialType;
use ab_wots::wots_plus_c::{WotsCHasher, WotsPlusC};
use ab_wots::{ChainStep, HASH_BYTES, NUM_LANES, WotsHasher};
#[cfg(feature = "serde")]
use core::fmt;
#[cfg(feature = "scale-codec")]
use parity_scale_codec::{Decode, Encode, MaxEncodedLen};
#[cfg(feature = "serde")]
use serde::de::value::{Error, StrDeserializer, U32Deserializer};
#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

const PUBLIC_SEED: WotsPlusCSealPublicSeed = WotsPlusCSealPublicSeed::new([1; _]);
const SECRET_SEED: WotsPlusCSealSecretSeed = WotsPlusCSealSecretSeed::new([2; _]);
const MESSAGE: Blake3Hash = Blake3Hash::new([3; _]);

fn key_index(index: u32) -> WotsPlusCSealKeyIndex {
    WotsPlusCSealKeyIndex::new(index).unwrap()
}

/// Human-readable serialization with the [`fmt::Formatter`] serializer of `serde`
#[cfg(feature = "serde")]
struct HumanReadable<'a, T>(&'a T);

#[cfg(feature = "serde")]
impl<T> fmt::Display for HumanReadable<'_, T>
where
    T: Serialize,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.serialize(f)
    }
}

/// Hasher that hashes everything one input at a time with the single-input methods of
/// [`WotsPlusCSealHasher`], which batch methods must match
struct SingleLaneHasher(WotsPlusCSealHasher);

impl WotsHasher<N> for SingleLaneHasher {
    type KeyAddress = WotsPlusCSealKeyIndex;
    type SecretSeed = WotsPlusCSealSecretSeed;

    fn chain_secrets<const NUM_CHAINS: usize>(
        &self,
        secret_seed: &WotsPlusCSealSecretSeed,
        key: &WotsPlusCSealKeyIndex,
    ) -> [[u8; HASH_BYTES::<N>]; NUM_CHAINS] {
        let mut secrets = [[0; HASH_BYTES::<N>]; NUM_CHAINS];
        for (pair, pair_index) in secrets.as_chunks_mut::<2>().0.iter_mut().zip(0..) {
            let block = ChainSecretsBlock::new(*key, pair_index, &self.0.public_seed);
            let hash = single_block_keyed_hash(secret_seed.as_bytes(), block.as_bytes()).unwrap();
            *pair = array_reshape::unflatten(hash);
        }
        secrets
    }

    fn chain_step(&self, step: &ChainStep<'_, WotsPlusCSealKeyIndex, N>) -> [u8; HASH_BYTES::<N>] {
        self.0.chain_step(step)
    }

    fn compress_public_key<const NUM_CHAINS: usize>(
        &self,
        key: &WotsPlusCSealKeyIndex,
        chain_ends: &[[u8; HASH_BYTES::<N>]; NUM_CHAINS],
    ) -> [u8; HASH_BYTES::<N>] {
        self.0.compress_public_key(key, chain_ends)
    }
}

impl WotsCHasher<N> for SingleLaneHasher {
    const RANDOMIZER_BYTES: usize = RANDOMIZER_BYTES;

    type Message = Blake3Hash;

    fn randomizer(
        &self,
        secret_seed: &WotsPlusCSealSecretSeed,
        key: &WotsPlusCSealKeyIndex,
        message: &Blake3Hash,
        attempt: u32,
    ) -> [u8; RANDOMIZER_BYTES] {
        self.0.randomizer(secret_seed, key, message, attempt)
    }

    fn message_digest(
        &self,
        key: &WotsPlusCSealKeyIndex,
        randomizer: &[u8; RANDOMIZER_BYTES],
        message: &Blake3Hash,
    ) -> Option<[u8; HASH_BYTES::<N>]> {
        self.0.message_digest(key, randomizer, message)
    }
}

#[test]
fn key_index_encoding() {
    let max = WotsPlusCSealKeyIndex::NUM_KEYS - 1;
    assert_eq!(u32::from(key_index(0)), 0);
    assert_eq!(u32::from(key_index(max)), max);
    assert_eq!(WotsPlusCSealKeyIndex::new(max + 1), None);
    assert_eq!(WotsPlusCSealKeyIndex::new(u32::MAX), None);

    assert_eq!(key_index(0x01_23_45).to_le_bytes(), [0x45, 0x23, 0x01]);
    assert_eq!(key_index(max).to_le_bytes(), [0xff, 0xff, 0x0f]);
    for index in [0, 0x01_23_45, max] {
        assert_eq!(
            WotsPlusCSealKeyIndex::from_le_bytes(key_index(index).to_le_bytes()),
            Some(key_index(index))
        );
    }
    assert_eq!(
        WotsPlusCSealKeyIndex::from_le_bytes([0x00, 0x00, 0x10]),
        None
    );
    assert_eq!(WotsPlusCSealKeyIndex::from_le_bytes([0xff; _]), None);
    assert_eq!(
        format!("{:?}", key_index(max)),
        "WotsPlusCSealKeyIndex(1048575)"
    );
    assert_eq!(WotsPlusCSealKeyIndex::default(), key_index(0));
    assert_eq!(usize::from(key_index(0x01_23_45)), 0x01_23_45);
    assert_eq!(usize::from(key_index(max)), 1_048_575);
}

/// Parsing accepts the same encodings as [`WotsPlusCSealKeyIndex::from_le_bytes()`]
#[test]
fn key_index_parsing() {
    let (parsed, remainder) =
        WotsPlusCSealKeyIndex::try_from_bytes(&[0xff, 0xff, 0x0f, 1]).unwrap();
    assert_eq!(*parsed, key_index(WotsPlusCSealKeyIndex::NUM_KEYS - 1));
    assert_eq!(remainder, [1]);
    assert!(WotsPlusCSealKeyIndex::try_from_bytes(&[0x00, 0x00, 0x10]).is_none());
    assert!(WotsPlusCSealKeyIndex::try_from_bytes(&[0xff; 3]).is_none());
}

/// SCALE encoding is the 3-byte encoding, decoding rejects indices that are out of range
#[cfg(feature = "scale-codec")]
#[test]
fn key_index_scale_codec() {
    let max = key_index(WotsPlusCSealKeyIndex::NUM_KEYS - 1);
    assert_eq!(WotsPlusCSealKeyIndex::max_encoded_len(), 3);
    assert_eq!(max.encode(), [0xff, 0xff, 0x0f]);
    assert_eq!(
        WotsPlusCSealKeyIndex::decode(&mut [0xff, 0xff, 0x0f].as_slice()),
        Ok(max)
    );
    WotsPlusCSealKeyIndex::decode(&mut [0x00, 0x00, 0x10].as_slice()).unwrap_err();
    WotsPlusCSealKeyIndex::decode(&mut [0xff; 3].as_slice()).unwrap_err();
}

/// Serialization uses the index as a number, deserialization rejects indices that are out of range
#[cfg(feature = "serde")]
#[test]
fn key_index_serde() {
    let max = WotsPlusCSealKeyIndex::NUM_KEYS - 1;
    assert_eq!(HumanReadable(&key_index(max)).to_string(), "1048575");
    assert_eq!(
        WotsPlusCSealKeyIndex::deserialize(U32Deserializer::<Error>::new(max)).unwrap(),
        key_index(max)
    );
    WotsPlusCSealKeyIndex::deserialize(U32Deserializer::<Error>::new(max + 1)).unwrap_err();
}

#[test]
fn secret_seed_debug() {
    assert_eq!(format!("{SECRET_SEED:?}"), "WotsPlusCSealSecretSeed(..)");
}

/// Inputs are laid out as documented, and each kind of hash uses the documented key
#[test]
fn hash_inputs() {
    let hasher = WotsPlusCSealHasher::new(&PUBLIC_SEED);
    let key = key_index(0x01_23_45);
    let key_bytes = [0x45, 0x23, 0x01];
    let randomizer = [4; RANDOMIZER_BYTES];

    let mut chain_secrets_input = [0; 64];
    chain_secrets_input[..4].copy_from_slice(&[0, 0x45, 0x23, 0x01]);
    chain_secrets_input[5..37].copy_from_slice(PUBLIC_SEED.as_bytes());
    for (pair, pair_index) in hasher
        .chain_secrets::<16>(&SECRET_SEED, &key)
        .as_chunks::<2>()
        .0
        .iter()
        .zip(0..)
    {
        chain_secrets_input[4] = pair_index;
        assert_eq!(
            ChainSecretsBlock::new(key, pair_index, &PUBLIC_SEED).as_bytes(),
            &chain_secrets_input
        );
        let hash = const_keyed_hash(SECRET_SEED.as_bytes(), &chain_secrets_input);
        assert_eq!(pair.as_flattened(), hash);
    }

    let mut chain_step_input = [0; 64];
    chain_step_input[..7].copy_from_slice(&[1, 0x45, 0x23, 0x01, 0x0f, 0x00, 0xfe]);
    chain_step_input[7..23].copy_from_slice(&[5; 16]);
    let chain_step = ChainStepBlock {
        key_index: key_bytes,
        chain: 15,
        position: 254,
        value: [5; _],
        ..ChainStepBlock::EMPTY
    };
    assert_eq!(chain_step.as_bytes(), &chain_step_input);

    let chain_ends = core::array::from_fn::<_, 16, _>(|chain| [u8::try_from(chain).unwrap(); 16]);
    let mut public_key_input = [0; 260];
    public_key_input[..4].copy_from_slice(&[2, 0x45, 0x23, 0x01]);
    public_key_input[4..].copy_from_slice(chain_ends.as_flattened());
    let public_key = PublicKeyInput {
        domain: HashDomain::PublicKey,
        key_index: key_bytes,
        chain_ends,
    };
    assert_eq!(public_key.as_bytes(), &public_key_input);
    assert_eq!(
        hasher.compress_public_key(&key, &chain_ends),
        const_keyed_hash(PUBLIC_SEED.as_bytes(), &public_key_input)[..16]
    );

    let mut message_digest_input = [0; 64];
    message_digest_input[..4].copy_from_slice(&[3, 0x45, 0x23, 0x01]);
    message_digest_input[4..13].copy_from_slice(&randomizer);
    message_digest_input[13..45].copy_from_slice(MESSAGE.as_bytes());
    let mut message_digest = MessageDigestBlock::EMPTY;
    message_digest.set(key, &randomizer, &MESSAGE);
    assert_eq!(message_digest.as_bytes(), &message_digest_input);
    assert_eq!(
        hasher.message_digest(&key, &randomizer, &MESSAGE).unwrap(),
        const_keyed_hash(PUBLIC_SEED.as_bytes(), &message_digest_input)[..16]
    );

    let mut randomizer_input = [0; 64];
    randomizer_input[..8].copy_from_slice(&[4, 0x45, 0x23, 0x01, 0x78, 0x56, 0x34, 0x12]);
    randomizer_input[8..40].copy_from_slice(MESSAGE.as_bytes());
    randomizer_input[40..].copy_from_slice(&PUBLIC_SEED.as_bytes()[..24]);
    let mut randomizer_block = RandomizerBlock::EMPTY;
    randomizer_block.set(key, 0x12_34_56_78, &MESSAGE, &PUBLIC_SEED);
    assert_eq!(randomizer_block.as_bytes(), &randomizer_input);
    assert_eq!(
        hasher.randomizer(&SECRET_SEED, &key, &MESSAGE, 0x12_34_56_78),
        const_keyed_hash(SECRET_SEED.as_bytes(), &randomizer_input)[..RANDOMIZER_BYTES]
    );
}

#[test]
fn signing_attempts() {
    let hasher = WotsPlusCSealHasher::new(&PUBLIC_SEED);
    let key = key_index(5);
    // Reused like in signing, so that the second batch runs on a used scratch
    let mut scratch = WotsPlusCSealScratch::default();

    // The last batch of signing repeats `u32::MAX`
    for first_attempt in [0, u32::MAX - 7] {
        let attempts =
            core::array::from_fn::<_, { NUM_LANES::<N, WotsPlusCSealHasher> }, _>(|lane| {
                first_attempt.saturating_add(u32::try_from(lane).unwrap())
            });
        let results =
            hasher.signing_attempts(&SECRET_SEED, &key, &MESSAGE, &attempts, &mut scratch);
        for (&attempt, (randomizer, digest)) in attempts.iter().zip(results) {
            assert_eq!(
                randomizer,
                hasher.randomizer(&SECRET_SEED, &key, &MESSAGE, attempt)
            );
            assert_eq!(digest, hasher.message_digest(&key, &randomizer, &MESSAGE));
        }
    }
}

/// The message digest of an all-zero signature is not valid, so it is rejected without walking
/// chains
#[test]
fn invalid_message_digest() {
    assert_eq!(
        WotsPlusCSealSignature::default().public_key(&PUBLIC_SEED, key_index(1), &MESSAGE),
        None
    );
}

/// Batch methods give the same keys and signatures as hashing one input at a time
#[test]
#[cfg_attr(
    miri,
    ignore = "Generates keys and signs, which takes minutes under Miri"
)]
fn batch_hashing() {
    let wots = WotsPlusC::<PARAMS, _>::new(WotsPlusCSealHasher::new(&PUBLIC_SEED));
    let single_lane_wots =
        WotsPlusC::<PARAMS, _>::new(SingleLaneHasher(WotsPlusCSealHasher::new(&PUBLIC_SEED)));
    let key = key_index(5);

    assert_eq!(
        wots.public_key(&SECRET_SEED, &key),
        single_lane_wots.public_key(&SECRET_SEED, &key)
    );
    assert_eq!(
        wots.sign(&SECRET_SEED, &key, &MESSAGE, MAX_SIGNING_ATTEMPTS),
        single_lane_wots.sign(&SECRET_SEED, &key, &MESSAGE, MAX_SIGNING_ATTEMPTS)
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Generates keys and signs, which takes minutes under Miri"
)]
fn sign_and_recover() {
    for index in [0, WotsPlusCSealKeyIndex::NUM_KEYS - 1] {
        let key = key_index(index);
        let public_key = SECRET_SEED.public_key(&PUBLIC_SEED, key);
        let signature = SECRET_SEED.sign(&PUBLIC_SEED, key, &MESSAGE).unwrap();

        assert_eq!(
            signature.public_key(&PUBLIC_SEED, key, &MESSAGE),
            Some(public_key)
        );
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "Generates keys and signs, which takes minutes under Miri"
)]
fn invalid_signatures() {
    let key = key_index(1);
    let public_key = Some(SECRET_SEED.public_key(&PUBLIC_SEED, key));
    let signature = SECRET_SEED.sign(&PUBLIC_SEED, key, &MESSAGE).unwrap();
    assert_eq!(
        signature.public_key(&PUBLIC_SEED, key, &MESSAGE),
        public_key
    );

    // The message digest binds the message, the key index, the public seed and the randomizer, so
    // changing any of them fails at the sum of digits
    let other_message = Blake3Hash::new([4; _]);
    assert_eq!(
        signature.public_key(&PUBLIC_SEED, key, &other_message),
        None
    );
    assert_eq!(
        signature.public_key(&PUBLIC_SEED, key_index(2), &MESSAGE),
        None
    );
    assert_eq!(
        signature.public_key(&WotsPlusCSealPublicSeed::new([5; _]), key, &MESSAGE),
        None
    );
    let mut bytes = *signature.as_bytes();
    bytes[0] ^= 1;
    assert_eq!(
        WotsPlusCSealSignature::new(bytes).public_key(&PUBLIC_SEED, key, &MESSAGE),
        None
    );

    // The first byte of the first chain value and the last byte of the last chain value
    for tampered_byte in [RANDOMIZER_BYTES, WotsPlusCSealSignature::SIZE - 1] {
        let mut bytes = *signature.as_bytes();
        bytes[tampered_byte] ^= 1;
        let tampered_public_key =
            WotsPlusCSealSignature::new(bytes).public_key(&PUBLIC_SEED, key, &MESSAGE);
        assert!(tampered_public_key.is_some());
        assert_ne!(tampered_public_key, public_key);
    }
}

/// The human-readable form is the lowercase hex of [`Display`](fmt::Display), which round-trips, and
/// hex of a wrong length is rejected
#[cfg(feature = "serde")]
#[test]
fn serde_human_readable() {
    let public_key =
        WotsPlusCSealPublicKey::new(core::array::from_fn(|index| u8::try_from(index).unwrap()));
    let public_key_hex = HumanReadable(&public_key).to_string();
    assert_eq!(public_key_hex, "000102030405060708090a0b0c0d0e0f");
    assert_eq!(public_key_hex, public_key.to_string());
    assert_eq!(
        WotsPlusCSealPublicKey::deserialize(StrDeserializer::<Error>::new(&public_key_hex))
            .unwrap(),
        public_key
    );
    for length in [
        WotsPlusCSealPublicKey::SIZE - 1,
        WotsPlusCSealPublicKey::SIZE + 1,
    ] {
        let hex = "00".repeat(length);
        WotsPlusCSealPublicKey::deserialize(StrDeserializer::<Error>::new(&hex)).unwrap_err();
    }

    let signature = WotsPlusCSealSignature::new(core::array::from_fn(|index| {
        u8::try_from(index % 256).unwrap()
    }));
    let signature_hex = HumanReadable(&signature).to_string();
    assert!(signature_hex.starts_with("000102030405060708090a0b0c0d0e0f"));
    assert_eq!(signature_hex, signature.to_string());
    assert_eq!(
        WotsPlusCSealSignature::deserialize(StrDeserializer::<Error>::new(&signature_hex)).unwrap(),
        signature
    );
    for length in [
        WotsPlusCSealSignature::SIZE - 1,
        WotsPlusCSealSignature::SIZE + 1,
    ] {
        let hex = "00".repeat(length);
        WotsPlusCSealSignature::deserialize(StrDeserializer::<Error>::new(&hex)).unwrap_err();
    }
}

/// Key index of known answers, which uses all three bytes of the encoding
const KNOWN_ANSWERS_KEY_INDEX: u32 = 0x03_ff_ff;

/// Values that an independent implementation of the documented hashes computes, which must not
/// change
#[test]
#[cfg_attr(
    miri,
    ignore = "Generates keys and signs, which takes minutes under Miri"
)]
fn known_answers() {
    let key = key_index(KNOWN_ANSWERS_KEY_INDEX);
    let public_key = SECRET_SEED.public_key(&PUBLIC_SEED, key);
    let signature = SECRET_SEED.sign(&PUBLIC_SEED, key, &MESSAGE).unwrap();

    assert_eq!(public_key.to_string(), "c85691c9b4f1b88424fa6cce6a4d9917");
    assert_eq!(
        Blake3Hash::new(const_hash(signature.as_bytes())).to_string(),
        "40f2c08bca51bff735e51e9c255ee4b9e5d6156b27eda77289579d1dcf359a22"
    );
}

/// A signature with the key of [`known_answers()`] recovers its public key, which walks chains and
/// compresses the public key like verifiers do, without generating keys or signing.
///
/// Chains of a key are walked together until the longest one ends, so the message is chosen such
/// that the smallest digit of its message digest is large (95) and the walk is short, which matters
/// under Miri. It is the first message starting with a little-endian counter followed by bytes of
/// [`MESSAGE`] whose smallest digit is that large.
#[test]
fn known_answer_recovery() {
    let key = key_index(KNOWN_ANSWERS_KEY_INDEX);
    let mut message = *MESSAGE.as_bytes();
    *message.first_chunk_mut().unwrap() = 2_557_201_u32.to_le_bytes();
    let message = Blake3Hash::new(message);
    let mut signature = [0; WotsPlusCSealSignature::SIZE];
    hex::decode_to_slice(
        "259dc110948642b5efaee0b17abb9837c59ab70528be997c89998ede7ae5a79983eeaa77f560b41c034f506a8a\
         b9bfa79296c04cff21c4cf099dbabbdfd9b884703959db36c3844b09302b0fe898f0a56010ea0f15498e23ca3c\
         20be81739885e1ad2eec83ecc4a704098ed0b9fd0bb788b51f6326c919ee4c709a6084cc224583d11e2d3eb953\
         e2bf1066c0e656ccad65e6bd170d3fb502f3f78a05b5ed03c08cfc0045e3ba668d703cd5bccf42a59ceeb77495\
         c3fa6b7e8dd760de99f77ce8101e973476b3504ffa5886d01ffada14a2a2f80b42e0925cf893525f3f335a3654\
         9f3e636efb4072b7030fa37e4f6b4c14c06b49e8d0b4dc837c9d2918fabe3e3d44dad8629c99c3d3",
        &mut signature,
    )
    .unwrap();
    assert_eq!(
        Blake3Hash::new(const_hash(&signature)).to_string(),
        "ded8765bfc1cff6ff333ffd8e1b0649965e4dde6a6ff8d4e70a64ece1aa0af86"
    );

    let public_key = WotsPlusCSealSignature::new(signature)
        .public_key(&PUBLIC_SEED, key, &message)
        .unwrap();
    assert_eq!(public_key.to_string(), "c85691c9b4f1b88424fa6cce6a4d9917");
}
