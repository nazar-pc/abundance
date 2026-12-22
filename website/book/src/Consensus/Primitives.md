# Primitives

The consensus protocol is assembled from five primitives. Each one is a self-contained function with properties of its
own. This chapter describes each primitive on its own: what it computes and which properties it has. The chapters that
follow say how the protocol uses it. Attacks that combine primitives with protocol rules are analyzed in [Security].

[Security]: Putting_it_together/Security.md

None of the five relies on the hardness of factoring or discrete logarithms. Elliptic-curve and RSA schemes are built on
those problems. A quantum computer large enough to run Shor's algorithm recovers the secret key of such a scheme from
its public key. This breaks any signature built on these schemes. The cryptographic primitives of consensus are built
from hash functions and symmetric ciphers only. These have no such shortcut. The generic quantum attacks are Grover's
algorithm and quantum collision search. They only lower the security level. Output sizes are chosen with that in mind.
This is why blocks are sealed with hash-based one-time signatures rather than with a conventional signature scheme.
Most of consensus is built on a single hash function, BLAKE3. This keeps the set of assumptions it depends on small.

| Primitive                  | What it provides                                             | Where consensus uses it                     | Built from      |
|----------------------------|--------------------------------------------------------------|---------------------------------------------|-----------------|
| [Hashing and Merkle trees] | Hashes, keyed hashes, Merkle trees                           | Block roots, pieces, farm commitments       | BLAKE3          |
| [Erasure coding]           | Data extended 1:2, any half recovers it                      | Pieces of a segment, chunks of a record     | Reed-Solomon    |
| [Proof-of-Space]           | \\( 2^{15} \\) proofs per seed, slow to make, fast to verify | Plotting, solutions                         | ChaCha8, BLAKE3 |
| [Proof-of-Time]            | A strictly sequential delay                                  | Slots, challenges, shard membership entropy | AES-128, BLAKE3 |
| [One-time signatures]      | WOTS+C signatures, public key recovered from them            | Block seals                                 | BLAKE3          |

[Hashing and Merkle trees]: Primitives/Hashing_and_Merkle_trees.md
[Erasure coding]: Primitives/Erasure_coding.md
[Proof-of-Space]: Primitives/Proof_of_Space.md
[Proof-of-Time]: Primitives/Proof_of_Time.md
[One-time signatures]: Primitives/One_time_signatures.md

Erasure coding is the only primitive with no cryptographic assumption. Hash sizes are chosen per use. Most hashes are
32 bytes. Block seals use 16-byte hashes, which give 128-bit classical security, NIST security category 1. [Security]
compares these levels with the attacks against them.

The primitives are implemented in [`ab-blake3`], [`ab-merkle-tree`], [`ab-erasure-coding`], [`ab-proof-of-space`],
[`ab-proof-of-time`] and [`ab-wots`].

[`ab-blake3`]: /rust-docs/ab_blake3/index.html
[`ab-merkle-tree`]: /rust-docs/ab_merkle_tree/index.html
[`ab-erasure-coding`]: /rust-docs/ab_erasure_coding/index.html
[`ab-proof-of-space`]: /rust-docs/ab_proof_of_space/index.html
[`ab-proof-of-time`]: /rust-docs/ab_proof_of_time/index.html
[`ab-wots`]: /rust-docs/ab_wots/index.html

The data types shared across consensus are defined in [`ab-core-primitives`]. These include the protocol's Merkle
trees, Proof-of-Space and Proof-of-Time values, and block seals.

[`ab-core-primitives`]: /rust-docs/ab_core_primitives/index.html

Proof-of-Space is derived from Chia's construction. Proof-of-Time is derived from the one in Subspace consensus. The
idea of erasure coding archived history also comes from Subspace, though the construction differs. The sub-pages say
what was taken over and what changed.

The pages can be read in any order, or when a later chapter links to them. Erasure coding, Proof-of-Space and one-time
signatures assume the page on hashing.
