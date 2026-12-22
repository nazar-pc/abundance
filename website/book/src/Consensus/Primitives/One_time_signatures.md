# One-time signatures

Every block is sealed. The farm whose solution won the slot signs the hash of the block header without the seal, called
the pre-seal hash. This way nobody else can attach different contents to its solution. The signature scheme is WOTS+C,
a hash-based one-time signature.

This page describes the scheme by itself: how hash chains make a signature, why a key may sign only once, what WOTS+C
changes compared to WOTS+, and the parameters used for seals. [Farm identity and seal keys] and [Farm commitments]
describe which keys a farm has and how they are committed to. [Block production and sealing] describes the act of
sealing a block.

[Farm identity and seal keys]: ../Farming/Farm_identity_and_seal_keys.md
[Farm commitments]: ../Farming/Farm_commitments.md
[Block production and sealing]: ../Blocks/Block_production_and_sealing.md

## Why hash-based one-time signatures

Elliptic-curve signatures such as Ed25519 are broken by a quantum computer running Shor's algorithm. It recovers the
secret key from the public key. The rest of consensus relies only on BLAKE3, AES and ChaCha8 (see [Primitives]). A
seal built from BLAKE3 alone therefore adds no new assumption.

[Primitives]: ../Primitives.md

Signatures whose security rests only on a hash function exist, but they are large. The seal is part of every block
header, so its size is paid by everything that stores or verifies headers, including light clients. Header size was
the main cost to minimize.

Sizes of post-quantum options at the 128-bit security level, from their specifications:

| Scheme                          | Signature   | Public key                   | Kind                 |
|---------------------------------|-------------|------------------------------|----------------------|
| ML-DSA-44 (FIPS 204)            | 2420 B      | 1312 B                       | lattice-based        |
| Falcon-512                      | about 666 B | 897 B                        | lattice-based        |
| SLH-DSA-128s (FIPS 205)         | 7856 B      | 32 B                         | stateless hash-based |
| SLH-DSA-128f (FIPS 205)         | 17088 B     | 32 B                         | stateless hash-based |
| WOTS+C with the seal parameters | 265 B       | recovered from the signature | one-time hash-based  |

SLH-DSA is large because it is stateless. A single public key can sign any number of messages. Each signature therefore
carries a few-time signature and a chain of one-time signatures, with their Merkle proofs through a hypertree of keys.
Its small variants also sign slowly, because FIPS 205 trades signing time for size.

A seal doesn't need any of that. Each key seals one block. A farm can prepare many keys in advance and commit to all of
them in a Merkle tree. A one-time signature is then enough, as long as the farm never uses a key twice. That duty falls
on the farmer, which keeps a durable count of used keys (see [Farm identity and seal keys]).

The second property that made WOTS+C fit is that its public key doesn't have to be sent. The verifier computes it from
the signature and the message. It only needs a way to check that the result belongs to the signer. For seals, that is a
Merkle proof in the farm's tree of public keys. The root of that tree is bound to the farm's sectors (see
[What the verifier recovers](#what-the-verifier-recovers)).

## Hash chains

A Winternitz one-time key consists of several secret values, one for each chain. Each secret is the start of a hash
chain. Hashing it gives the value at position 1, hashing that gives position 2, and so on up to position `w - 1`. Here
`w` is the Winternitz parameter. The ends of all chains are hashed together into the public key.

To sign, the message is split into digits of `log2(w)` bits, one digit per chain. For a digit `d`, the signature
contains the value at position `d` of its chain. The verifier hashes each revealed value the remaining `w - 1 - d` times
and arrives at the chain ends. It then hashes the chain ends into the public key. If the signature was made with the
right key for this message, the result is the signer's public key.

```d2
...@src/prelude

direction: right

secret: "position 0\nchain secret"
revealed: "position d\nin the signature"
end: "position w - 1\nchain end"
pk: "public key"

secret -> revealed: "d steps\n(signer)"
revealed -> end: "w - 1 - d steps\n(verifier)"
end -> pk: "compressed with\nthe other chain ends"
```

A hash can only be computed forward, so a revealed value tells nothing about the positions before it. A larger `w`
means fewer, longer chains. Each digit covers more bits of the message, so the signature has fewer values. In exchange,
signing, verifying and generating keys take more hashing.

Anyone can hash a revealed value one more step, which turns digit `d` into `d + 1`. On their own, hash chains would
therefore let a forger raise digits of a valid signature. It could then sign any message whose digits are all at least
as large. A Winternitz scheme must make sure that no digit can be raised without lowering another. Lowering a digit
requires computing a chain backwards. WOTS+ and WOTS+C differ in how they achieve this.

## WOTS+ and WOTS+C

WOTS+ (the variant used inside SLH-DSA) appends checksum digits. The checksum is the sum of `w - 1 - d` over all message
digits. It is written in base `w` and signed with extra chains. Raising a message digit lowers the checksum. A forger
would then have to lower a checksum digit, which means going backwards in a checksum chain. With 16-byte messages and
`w = 256`, WOTS+ needs 16 message chains and 2 checksum chains.

WOTS+C, from the [SPHINCS+C] paper, removes the checksum chains. The signer doesn't sign the message directly. It hashes
the message with a randomizer into a message digest. It accepts the digest only if its digits sum up to a fixed target
sum. Raising one digit of a valid digest would then require lowering another to keep the sum. The fixed sum thus plays
the role of the checksum. A forger holding one signature can use it only for a digest with exactly the same digits. To
forge, it therefore needs another message and randomizer whose digest has those digits.

[SPHINCS+C]: https://eprint.iacr.org/2022/778

The signer finds a valid digest by trying randomizers of attempts 0, 1, 2 and so on. The randomizer of the first valid
attempt becomes part of the signature. The verifier computes the same digest from the randomizer and the message. It
rejects the signature if the digits don't sum up to the target. The expected number of attempts follows from the
parameters. It is the inverse of the share of digests whose digits have the target sum.

Two consequences shape the choice:

- **Smaller signatures.** The checksum chains are replaced by a randomizer, which is shorter than two chain values.
- **Constant verification cost.** Signing walks exactly `target_sum` chain steps from the secrets. Verification walks
  the rest, `chains * (w - 1) - target_sum`, whatever the message. With WOTS+ the cost of verification depends on the
  digits.

WOTS+C can also shrink signatures further by removing chains. The corresponding bits of the digest must then be zero.
Each removed chain costs `w` times more signing attempts. Block seals don't use this option.

## Why a key signs only once

A single signature reveals one position per chain. The checksum or the fixed digit sum stops anyone from moving those
positions up.

Two signatures of different messages with the same key reveal, in each chain, the lower of the two positions. Every
position above it can be computed from there. In every chain where the two digits differ, the forger can now choose any
digit from the lower one upwards. It can raise a digit in one chain and compensate with a lower digit in another, taken
from the other message. That keeps the checksum or the digit sum intact. Finding a digest that fits takes little work,
so a key that signed two different messages is practically broken. With `w = 256` every chain has many positions, which
makes this cheaper than with a smaller `w`.

Signing the same message twice is harmless. Signing is deterministic and gives the same signature again.

## Randomizers

In SPHINCS+C, the randomizer is the attempt number. That is only safe when attackers can't influence the signed message.
The pre-seal hash commits to block contents that others can influence. On the beacon chain these include information
about child shard blocks, and on leaf shards they include transactions.

With predictable randomizers, an attacker could search for two messages whose digests have the same digits. It would get
one of them sealed and reuse the signature for the other. That is a birthday search. It takes about \\(2^{64} \\) hash
evaluations for a 128-bit digest instead of \\(2^{128} \\).

Seal randomizers are therefore derived with a hash keyed with the farm's secret seed. Its input is the attempt number,
the message, the key index and part of the public seed. Nobody without the secret seed can predict the randomizers. The
signatures of one key reveal nothing about the randomizers of another.

Randomizers must also be long enough that an attacker can't guess which of the randomizers giving valid digests the
signer will use. [`MIN_RANDOMIZER_BITS`] computes the minimum length from the parameters, so that such attacks don't get
below the security level of the scheme. For the block seal parameters it is 69 bits, rounded up to 9 bytes.

[`MIN_RANDOMIZER_BITS`]: /rust-docs/ab_wots/wots_plus_c/constant.MIN_RANDOMIZER_BITS.html

The same reasoning applies to the message itself. If attackers can influence what is signed, the signed hash must be
twice as long as the security level. Otherwise a collision of it would be enough. The pre-seal hash is a 32-byte BLAKE3
hash, twice the 16-byte security level.

How long signing takes reveals how many attempts were needed. That doesn't help a forger.

## What the verifier recovers

Seal verification doesn't take a public key as input. It recovers one ([`WotsPlusCSealSignature::public_key()`]). It
takes the key index, the message and the signature, and computes the digest. It checks the digit sum, walks the chains
to their ends and compresses them. The output is a public key. It is the signer's if the signature is valid, and an
unrelated value otherwise. Only a digest with the wrong digit sum is rejected outright. Whether the recovered key is the
right one is decided by whatever the caller compares it with.

[`WotsPlusCSealSignature::public_key()`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/struct.WotsPlusCSealSignature.html#method.public_key

For seals, the comparison is indirect. A seal carries the key index, the signature and a Merkle proof. The proof
connects that key's public key to the root of the farm's seal key commitments tree. That is a Merkle tree over all
\\(2^{20} \\) public keys of the farm. The verifier recovers the public key and hashes it up the proof to a root. It
uses that root to recompute the farm commitments root, which is an input of the sector ID of the solution. If the seal
was not made with one of the farm's own keys, the sector ID comes out different. The solution then fails verification.

No public key appears in the header. A seal can't be checked apart from the solution it belongs to. [Farm commitments]
describes how the farm commitments root is built, and [Block verification] describes the checks.

[Block verification]: ../Blocks/Block_verification.md

## Parameters of seals

The module [`ab_core_primitives::wots_plus_c_seal`] fixes the parameters and the hasher of seals and keeps them private.
The rest of the code only sees seal types.

[`ab_core_primitives::wots_plus_c_seal`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/index.html

| Parameter                 | Value                                                                                  |
|---------------------------|----------------------------------------------------------------------------------------|
| Hash length `n`           | 16 bytes, every chain value, public key and message digest                             |
| Winternitz parameter `w`  | 256: digits of 8 bits, chains of 255 steps                                             |
| Chains                    | 16, one per byte of the 16-byte message digest; all 128 bits of the digest are checked |
| Target sum                | 2040, the average sum of 16 digits                                                     |
| Randomizer                | 9 bytes                                                                                |
| Signature                 | 9 + 16 × 16 = 265 bytes, randomizer followed by one value per chain                    |
| Expected signing attempts | about 748                                                                              |
| Maximum signing attempts  | \\( 2^{17} \\); failing all of them has a probability below \\( 2^{-250} \\)           |
| Chain steps               | 4080 to generate a key, 2040 to sign, 2040 to verify                                   |
| Seal keys per farm        | \\( 2^{20} \\), identified by a 3-byte key index                                       |

The parameters were chosen for the smallest signature whose signing stays well within a block's time budget. The design
set a limit of 50 ms for signing in the worst case (single thread, at a failure probability of \\(10^{-9} \\)).
`w = 256` without removed chains is the smallest option within it, and it is far below the limit. On the machine used
for the design's benchmarks, signing took about 60 µs on average and under half a millisecond in that worst case.
Verification took about 45 µs.

Removing one chain would save 15 bytes. It would also take about 256 times as many attempts, about 90 ms in the worst
case. A smaller `w` makes key generation and verification cheaper, and usually signing too, at the cost of larger
signatures. None of that speed was needed, so size decided.

A seal in a header consists of one byte of seal type, the 3-byte key index, the proof and the 265-byte signature. The
proof has 20 nodes of 16 bytes ([`SealKeyCommitmentProof`], 320 bytes). The whole seal is 589 bytes, about a fifth of a
beacon chain header. Verifying a seal takes about 2,070 BLAKE3 compressions: 2040 chain steps, one for the digest, five
for compressing the 16 chain ends and 20 for the proof.

[`SealKeyCommitmentProof`]: /rust-docs/ab_core_primitives/block/header/struct.SealKeyCommitmentProof.html

## Hashing inside a signature

All hashes of a seal key are keyed BLAKE3 hashes truncated to their output size. Two seeds serve as keys:

- The **public seed** keys the chain steps, the compression of chain ends into the public key and the message digest.
  Verifiers compute all of these. The public seed is derived from the genesis root of the chain and the root of the
  farm's shard membership commitments, which verifiers recompute from the solution (see [`SealKeyHashingKeys`]). So
  every farm has a different one on every chain.
- The **secret seed** keys the derivation of chain secrets and of randomizers. Only the signer computes these. In the
  reference farmer, the secret seed is derived from the farm's identity secret. Verifiers never see it.

[`SealKeyHashingKeys`]: /rust-docs/ab_core_primitives/farm_commitments/struct.SealKeyHashingKeys.html

Every hash input starts with a byte naming its kind: chain secrets, chain step, public key, message digest or
randomizer. The key index follows, then the chain index and position where they apply. Each hash call therefore acts as
a separate function. A value computed for one key, chain or position can't be reused for another. An attacker who
targets many keys at once gains nothing from their number.

The key index is also the leaf index of the public key in the seal key commitments tree. This ties each leaf to its
position. [Block production and sealing] explains why that matters for stealing solutions.

Chain secrets and randomizers also take the public seed as input. The same secret seed used with another public seed
therefore gives unrelated secrets and randomizers. Every input except the public key fits into a single 64-byte BLAKE3
block, so up to 16 of them are hashed at once with SIMD. The [module documentation] gives the exact layouts, and
known-answer tests pin them.

[module documentation]: /rust-docs/ab_core_primitives/wots_plus_c_seal/index.html

## Security level

With 16-byte hashes, forging a seal takes about \\(2^{128} \\) hash evaluations for a classical attacker. The attacker
has to find a digest with exactly the digits of a known signature, or a preimage of a chain value. Grover's algorithm
reduces this to about \\(2^{64} \\) for a quantum attacker. That is NIST security category 1, the same level as
SLH-DSA-128. An outsider can't produce a second valid seal of the same message with the same key either. Seals, and with
them block roots, can't be altered by anyone but the signer.

All of this assumes that no key signs two different messages. Reusing a key once makes forging with that key practical.
Any seal key of a farm can seal any solution from that farm's sectors, so the damage extends to the whole farm.
Verifiers keep no record of used keys. Preventing reuse is up to the farmer (see [Farm identity and seal keys]).
[Security] analyzes the sizes of all hashes and the cost of attacks against them.

[Security]: ../Putting_it_together/Security.md

> [!TIP]
> **With shards**
>
> Intermediate and leaf shard headers end with the same kind of seal. One solution can seal up to three blocks in the
> same slot, one on the beacon chain, one on an intermediate shard and one on a leaf shard. Each of them uses its own
> seal key. See [Farming on many chains].

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md

## Implementation notes

The generic schemes are in [`ab-wots`], written for Abundance. WOTS+ is in [`ab_wots::wots_plus`] and WOTS+C in
[`ab_wots::wots_plus_c`]. Both are generic over the hash length, the Winternitz parameter and the hash functions. A
hasher that processes many inputs at once declares its number of lanes. Chains are walked in batches that keep all lanes
busy.

Optional features provide the WOTS+ of FIPS 205 with SHA2 and SHAKE, and the WOTS+C of SPHINCS+C with SHAKE. Tests
check them against test vectors of those specifications. The crate is `no_std` and needs no allocator. It never panics
as long as its hasher doesn't.

[`ab-wots`]: /rust-docs/ab_wots/index.html
[`ab_wots::wots_plus`]: /rust-docs/ab_wots/wots_plus/index.html
[`ab_wots::wots_plus_c`]: /rust-docs/ab_wots/wots_plus_c/index.html

The seal instantiation, with its BLAKE3 hasher of 16 lanes, is [`ab_core_primitives::wots_plus_c_seal`]. Its main types
are [`WotsPlusCSealSecretSeed`] (key generation and signing), [`WotsPlusCSealSignature`] (recovering the public key) and
[`WotsPlusCSealKeyIndex`]. The seal in a header is [`BlockHeaderWotsPlusCSeal`].

[`WotsPlusCSealSecretSeed`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/struct.WotsPlusCSealSecretSeed.html
[`WotsPlusCSealSignature`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/struct.WotsPlusCSealSignature.html
[`WotsPlusCSealKeyIndex`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/struct.WotsPlusCSealKeyIndex.html
[`BlockHeaderWotsPlusCSeal`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderWotsPlusCSeal.html
