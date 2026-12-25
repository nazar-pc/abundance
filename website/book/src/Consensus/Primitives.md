# Primitives

The consensus protocol is assembled from five primitives. This chapter describes each of them on its own: what it
computes and which properties it has. The chapters that follow say how the protocol uses them, and [Security] analyzes
attacks that combine primitives with protocol rules.

[Security]: Putting_it_together/Security.md

None of the five relies on the hardness of factoring or discrete logarithms, like elliptic-curve and RSA schemes do. A
large enough quantum computer breaks those schemes with Shor's algorithm. Hash functions and symmetric ciphers have no
such shortcut. The generic quantum attacks on them, Grover's algorithm and quantum collision search, only lower the
security level, and output sizes are chosen with that in mind. This is why blocks are sealed with hash-based one-time
signatures. Most of consensus is built on a single hash function, BLAKE3, which keeps the set of assumptions small.
Erasure coding needs no cryptographic assumption at all.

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

The pages can be read in any order, or when a later chapter links to them. Erasure coding, Proof-of-Space and one-time
signatures assume the page on hashing.
