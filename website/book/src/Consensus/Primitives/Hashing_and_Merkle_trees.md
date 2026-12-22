# Hashing and Merkle trees

Almost everything a block or a farm binds itself to is a BLAKE3 hash or a Merkle root built from BLAKE3 hashes. This
page describes the hash function and the ways it is used. It then describes the four kinds of Merkle trees and the
rules that keep the trees of different purposes apart. The pages where a tree is used describe what it contains.

## BLAKE3

### Why a single hash function

Consensus uses [BLAKE3] for every hash it computes. That covers hashing headers and bodies, inner nodes of all Merkle
trees, key derivation, auditing, the step functions of one-time signatures and the tables of Proof-of-Space. There are
three reasons for this.

[BLAKE3]: https://github.com/BLAKE3-team/BLAKE3-specs/blob/ac784c9f22a48327782f042ec2f4d8126b3b1744/blake3.pdf

First, a quantum computer doesn't break a hash function. Generic quantum attacks lower the security level of a hash.
They don't recover anything the way Shor's algorithm recovers elliptic-curve secret keys. Merkle trees need nothing
beyond the hash. So they are used wherever a list of values needs one root, where a pre-quantum scheme might use
polynomial or vector commitments.

Second, BLAKE3 is fast in the shape that consensus needs. Its compression function takes a 64-byte block, which is
exactly two 32-byte hashes. So an inner node of a Merkle tree costs one compression. Implementations hash several
independent blocks at once with SIMD instructions. The trees are written to hand them many pairs of nodes in one call.

Third, BLAKE3 has keyed hashing and key derivation built in, at no extra cost. This makes domain separation cheap
enough to use everywhere, as described below. One function also means one set of assumptions to rely on.

### Three modes

BLAKE3 has three modes, all used in consensus:

- **Plain hashing** `hash(input)`. It is used for hashing data, such as parts of a block header.
- **Keyed hashing** `keyed_hash(key, input)` with a 32-byte key. The key takes the place of the initialization vector.
  A flag tells keyed hashes apart from plain ones. The key doesn't occupy any of the 64 bytes of a block.
- **Key derivation** `derive_key(context, key_material)`. The context string is hashed in a mode of its own into a
  context key. That key then hashes the key material in yet another mode. The result is a 32-byte key.

### Keys as domain separators

A hash computed for one purpose must not be accepted for another. The usual way to ensure this is to prefix every input
with a tag. But a tag adds bytes. A pair of 32-byte nodes plus any tag no longer fits into one block, which doubles the
cost of every inner node.

So inner nodes of Merkle trees and the hashes that use a farm's derived keys are separated by key instead. Each purpose
has its own key, and the domain is separated without adding a byte to the input. Other hashes are plain and are told
apart by the layout of their input. The hashes of [one-time signatures] combine both. They are keyed per farm and start
their input with a one-byte domain separator.

[one-time signatures]: One_time_signatures.md

Keys come from two sources:

- **Fixed keys** are the plain BLAKE3 hash of a name, computed at compile time with [`ab_blake3::const_hash()`]. For
  example, inner nodes of the beacon chain header tree are hashed with the key
  `hash("beacon-chain-header-merkle-tree")`.
- **Derived keys** come from `derive_key`. The context names the application, a date and the purpose. This is the format
  BLAKE3's documentation recommends for contexts that must be globally unique. For example, the keys of a farm's seal
  keys are derived from the genesis root of the chain and the farm's shard membership commitments root with contexts
  like `"abundance 2026-12-22 WOTS+C public seed"` (see [`SealKeyHashingKeys`]).

[`ab_blake3::const_hash()`]: /rust-docs/ab_blake3/fn.const_hash.html
[`SealKeyHashingKeys`]: /rust-docs/ab_core_primitives/farm_commitments/struct.SealKeyHashingKeys.html

The fixed keys of trees, and the contexts of the keys of seal keys, are checked for uniqueness when the code compiles.
BLAKE3 runs key derivation in its own mode, so a derived key is not the output of the function that makes fixed keys.
The two kinds don't collide either.

### Keys as bindings

The key is also a free 32-byte input. Where a hash must be bound to a 32-byte value, that value is often the key itself.
For example, the leaf shard of a farm in a rotation is the keyed hash of its shard membership commitment and the
rotation's entropy, with the farm commitments root as the key. An audit hashes a chunk with the sector's slot challenge
as the key. When the rest of the input fits into one block, such a hash costs a single compression.

### The `ab-blake3` crate

Most hashing goes through [`ab-blake3`]. It produces the same outputs as the reference [`blake3`] crate. It adds
interfaces that consensus code needs:

- `single_block_*` and `single_chunk_*` functions for inputs of at most 64 and 1024 bytes, which skip the general tree
  logic of BLAKE3;
- `single_block_keyed_hash_many_exact()` and similar, which hash many one-block inputs at once with SIMD, used by the
  Merkle trees;
- `const fn` versions, used to compute fixed keys at compile time;
- a portable interface on 32-bit words, used by the GPU plotter.

[`ab-blake3`]: /rust-docs/ab_blake3/index.html
[`blake3`]: https://docs.rs/blake3

## Merkle trees

All trees come from [`ab-merkle-tree`], a generic crate. Leaves are hash-sized values prepared by the caller. Usually a
leaf is the plain hash of an item. Sometimes it is the item itself, when the item is already that size, such as a
32-byte record chunk.

Inner nodes are computed by a hasher ([`MerkleHasher`]). The hasher decides the node size and hashes many pairs at once.
The crate also ships a default BLAKE3 hasher, [`Blake3MerkleHasher`], with the fixed key
`hash("merkle-tree-inner-node")`. The trees of archived history use it at all levels. The other trees of the protocol
are type aliases in [`ab_core_primitives::trees`], each with its own key.

[`ab_core_primitives::trees`]: /rust-docs/ab_core_primitives/trees/index.html
[`ab-merkle-tree`]: /rust-docs/ab_merkle_tree/index.html
[`MerkleHasher`]: /rust-docs/ab_merkle_tree/trait.MerkleHasher.html
[`Blake3MerkleHasher`]: /rust-docs/ab_merkle_tree/blake3/struct.Blake3MerkleHasher.html

### Balanced and unbalanced trees

A [balanced tree] has a number of leaves that is a power of two and fixed at compile time. Its proofs all have
`log2(N)` nodes. It is used where the number of leaves is a property of the format, such as the chunks of a record.

[balanced tree]: /rust-docs/ab_merkle_tree/balanced/struct.BalancedMerkleTree.html

An [unbalanced tree] takes any number of leaves and is not padded. Leaves are paired from the left. A node without a
sibling moves up a level unchanged. So with 7 leaves, the seventh leaf is paired with the node above the fifth and
sixth:

```d2
...@src/prelude

vars: {d2-config: {layout-engine: elk}}
direction: up

L0 -> H0
L1 -> H0
L2 -> H1
L3 -> H1
L4 -> H2
L5 -> H2
H0 -> H3
H1 -> H3
H2 -> H4
L6 -> H4: "moves up\nunchanged" {style.stroke-dash: 3}
H3 -> Root
H4 -> Root
```

The proof of a leaf has as many nodes as the leaf has siblings on its path. The proof of `L6` is `[H2, H3]`, the proof
of `L0` is `[L1, H1, H4]`. A verifier needs the number of leaves to know which levels have a sibling. For a number of
leaves that is a power of two, the unbalanced and the balanced tree give the same root and proofs.

[unbalanced tree]: /rust-docs/ab_merkle_tree/unbalanced/struct.UnbalancedMerkleTree.html

### Committing to the number of leaves

Take a hasher that ignores the size of the tree. The root of the unbalanced tree `[a, b]` is then also the root of a
tree with the single leaf `keyed_hash(key, a ‖ b)`. So the root alone doesn't say how many leaves there are. Where the
number of leaves is fixed by the format, this doesn't matter. Where it varies, such as the number of segment roots in a
block body, the tree commits to it. An empty tree has no root.

So trees with a fixed key come in two kinds:

- Trees whose number of leaves is known at compile time use their key as is, and a single leaf is the root.
- Trees with a varying number of leaves hash the number of leaves with their base key. The result is the key of all
  inner nodes. A tree with a single leaf hashes that leaf with this key too, so even the smallest tree commits to its
  size.

The size is committed to only where it varies. A key that depends on the size breaks the composability described next.

### Composability

Take a hasher that ignores the size of the tree, and equal-sized subtrees, each with a power-of-two number of
consecutive leaves. A tree built from the roots of those subtrees has the same root as the tree over all leaves. Proofs
compose the same way. The proof of a leaf in its subtree, followed by the proof of the subtree root in the upper tree,
is the proof of the leaf in the whole tree. For example:

- **Archived history.** A record root is a tree of two nodes: the roots of the source chunks and of the parity chunks. A
  segment root is a tree of 256 record roots. All three levels use the same key. So a segment root is the root of one
  tree over all \\(2^{24} \\) chunks of the segment. A piece only carries the root of its parity chunks. The root of
  the source chunks is recomputed from the record it contains.
- **The tree of block roots.** The Merkle Mountain Range below gives the same root as an unbalanced tree with the same
  leaves.
- **Seal key commitments.** That tree has a leaf for each of a farm's \\(2^{20} \\) seal keys. Verifiers only recompute
  its root from a proof. A farmer computes it in parts, from the roots of subtrees and the levels above them.

```d2
...@src/prelude

direction: right

source_chunks: "2^15 source chunks"
parity_chunks: "2^15 parity chunks"
source_root: "Source chunks root"
parity_root: "Parity chunks root"
record_root: "Record root\n(one of 256)"
segment_root: "Segment root"

source_chunks -> source_root: "15 levels"
parity_chunks -> parity_root: "15 levels"
source_root -> record_root
parity_root -> record_root
record_root -> segment_root: "8 levels"
```

The same key at every level makes this one tree of \\(2^{24} \\) chunks. The proof of a chunk in its record has 16
nodes. The proof of the record in its segment has 8 nodes. Together they prove the chunk against the segment root. The
archiving pages describe how records and chunks are produced ([Erasure coding], [Segments], [Pieces]).

[Erasure coding]: Erasure_coding.md
[Segments]: ../Archival_history/Segments.md
[Pieces]: ../Archival_history/Pieces.md

### Merkle Mountain Range

A [Merkle Mountain Range] (MMR) is an unbalanced tree built incrementally. It keeps the roots of its largest perfect
subtrees, called peaks. There is one peak per set bit of the number of leaves. So appending a leaf and computing the
root take logarithmic time and memory, however long the MMR grows. Its root equals the root of an unbalanced tree over
the same leaves. The number of leaves changes with every append, so its hasher can't depend on it.

[Merkle Mountain Range]: /rust-docs/ab_merkle_tree/mmr/struct.MerkleMountainRange.html

The prefix of every block header, on every chain, carries `mmr_root`. It is the root of the MMR of the roots of all the
block's ancestors in its chain, from genesis to the parent. The node stores the MMR together with each block.
Verification checks that `mmr_root` is the root of the parent's MMR with the parent's root appended. A recent header can
therefore serve as the root for a short proof that any earlier block is its ancestor.

<!-- TODO: describe where ancestry proofs against `mmr_root` are used once that is decided -->

### Sparse Merkle trees

A [sparse Merkle tree] is a balanced tree with `2^BITS` leaves, almost all of them empty. `BITS` can be large enough
that the tree could never be stored. An empty leaf is 32 zero bytes. The parent of two all-zero nodes is all zeros
instead of their hash. So an empty subtree of any height costs nothing to compute. The root depends only on the occupied
leaves and their positions. A proof always has `BITS` nodes, and for a sparse tree most of them are zeros.

[sparse Merkle tree]: /rust-docs/ab_merkle_tree/sparse/struct.SparseMerkleTree.html

The state root in a block header is computed with two levels of sparse trees, with one level per bit of an address. The
tree of owners has a leaf at each owner's address, which is the root of that owner's own tree. An owner's tree has a
leaf for the slot of each contract that manages its state. The [Execution environment] part describes contracts and
their state.

[Execution environment]: ../../Execution_environment/Contracts_overview.md

### Fixed-size proofs

Data that is stored or sent in a fixed layout needs fixed-size proofs. But the proof of a leaf in an unbalanced tree
varies in length. In that case the proof field has room for the longest possible proof, and the unused nodes at its end
are zeros. For example, a piece carries the proof of its segment root in the super segment, in a field with room for the
largest possible super segment. Verification ends the proof at the first all-zero node. It rejects
the proof if any later node is not zero. So each proof has exactly one encoding. A real node is a hash and is never all
zeros in practice, so no real proof is cut short.

## Node sizes

A BLAKE3 output is 32 bytes, and that is the node size of almost every tree. Some trees use 16-byte nodes instead. Their
leaves are already 16-byte values and their proofs travel in every block, so halving the node size halves the proofs.
The trees of a farm's commitments are an example (see [Farm commitments]). A node is then

`first 16 bytes of keyed_hash(tree_key, left ‖ right ‖ 32 zero bytes)`

The pair is padded to a full block. That costs the same single compression as an unpadded 32-byte input. It also lets
many pairs be hashed at once with the same SIMD interface as the other trees. The shard membership commitments tree uses
a fixed `tree_key` like other trees, so any farm can reuse collisions found in it. A key derived from some public value
of each farm wouldn't change that, because any farm could copy that value. The `tree_key` of seal key commitments is
derived from the genesis root of the chain and the root of the farm's shard membership commitments, so it differs
between farms with different shard membership commitments (see [Farm commitments]). Farms that share that root, such as
farms created from one seed, share the key as well.

[Farm commitments]: ../Farming/Farm_commitments.md

16 bytes is also the size of every Proof-of-Time value, because it is an AES block (see [Proof-of-Time]). It is also
the size of every hash inside a one-time signature (see [One-time signatures]). [Security] analyzes why 16 bytes is
enough in each of these places and what attacks against 16-byte nodes cost.

[Proof-of-Time]: Proof_of_Time.md
[One-time signatures]: One_time_signatures.md
[Security]: ../Putting_it_together/Security.md
