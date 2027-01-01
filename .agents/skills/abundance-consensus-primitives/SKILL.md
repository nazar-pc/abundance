---
name: abundance-consensus-primitives
description: Design intent behind the blockchain structure of the `abundance` repository. Use when working on blocks, headers, bodies, segments, super segments, pieces, solutions, Proof-of-Space, block seals, archiving, Merkle trees, consensus constants or sync in `ab-core-primitives`, `ab-merkle-tree`, `ab-archiving`, `ab-proof-of-space`, `ab-proof-of-space-gpu` or the `ab-client-*` crates, and before reporting a bug or proposing a change to block formats, parsers, builders or commitment structure there.
---

# Consensus primitives: design intent

Read `CONTRIBUTING.md` first, this only adds what is specific to blocks, archiving and Merkle trees. The consensus part
of the book in `website/book/src/Consensus/` explains the protocol, read the chapters covering the area first. Rustdoc
on the items themselves is up to date and authoritative, so check it before assuming something is undocumented. Older
background on why things look the way they do is in blog posts under `website/main/content/blog/` (for example
`2025/2025-03-31-hierarchical-subspace-protocol.md`, `2025/2025-05-19-what-does-a-block-look-like.md`,
`2025/2025-04-28-proving-blocks-and-segments.md` and the two super segments posts from 2026). The posts are
historical, the code wins where they disagree.

## The system is mostly not built yet

The design is a hierarchy of the beacon chain, intermediate shards and leaf shards, see the book's `Consensus/Sharding`.
Only the beacon chain is implemented, and only partially. Intermediate and leaf shard blocks have formats, parsers and
builders, but nothing produces or imports them yet. So "nothing uses this field", "this check can't fail today" or "this
layout is overkill for current usage" is not an argument for removing or simplifying something. Judge a design by what
the full hierarchy needs, and ask when that isn't clear.

## Why the commitment structure looks like this

The book's `Consensus/Blocks.md` describes the header parts, the block root, the body and the encoding, and the other
pages of that chapter describe production, verification and confirmation of blocks.

The whole point of the structure is recursive verifiability: anyone must be able to prove, with a short proof, claims
like "this leaf shard block didn't commit to this segment" or "this intermediate shard block included wrong data",
against a header from the level above. Cross-shard communication will prove leaf shard transactions through the beacon
chain. This drives several choices that look odd in isolation:

- Proofs go against the block root, a Merkle root over header fields, rather than a hash of the serialized header, so
  proving one field doesn't require the whole header.
- Segment roots are not stored in headers. They are in bodies and proven against the header through the body root.
  Intermediate shards also commit to the shard index and local segment index of leaf shard segments, so data seen on the
  beacon chain can be verified against an intermediate shard header without leaf shard headers. Where hashing doesn't
  follow the byte layout literally (shard index mixed into segment roots, for example), that is deliberate.
- Some header fields duplicate data that is also committed in the body (the roots of child shard block roots, see their
  rustdoc). This redundancy is on purpose, to keep proofs through the header short. Don't propose removing it, and don't
  propose dropping the same data from the body root either.
- Header size matters for light clients, so adding fields to headers needs a strong reason.

## Parsers, builders and owned types

- The layout comments at the top of `try_from_bytes()` in `block/header.rs` and `block/body.rs` are the specification.
  When a builder and a parser disagree, the builder is changed to match the parser. Encoding is canonical: parsers
  accept exactly the bytes builders write, which is why `to_owned()` can just copy the parsed bytes into an owned buffer
  and the single `.expect()` there holds.
- Padding is computed from the memory address of the bytes, not from their offset in the slice, so that a body can be
  parsed and used in place inside a larger allocation (a memory-mapped file, a network buffer) without copying. Owned
  buffers are 16-byte aligned for the same reason. This is not a bug in offset arithmetic.
- There is one, checked, parsing path. Unchecked parsers of blocks and bodies were removed after measuring that the
  checks cost about as much as hashing the same bytes, while the duplicated logic made block APIs harder to follow.
  Don't reintroduce `*_unchecked` twins without a measured, meaningful gain. If one is ever justified, it may only skip
  compute-heavy consistency checks on trusted data (read back from the database after a checksum), never anything whose
  absence could cause unsafety or a panic.
- Owned types (`Owned*Header`, `Owned*Body`, `Owned*Block`) hold a `SharedAlignedBuffer` with the borrowed view attached
  through `Yoke`, and cache roots/hashes so they are computed once. `to_owned()` is meant to be cheap and infallible.
- A parsed view may keep the bytes it was parsed from and hash them in one go, with its fields read-only
  (`pub mut(self)`) so they can't diverge from those bytes, like `BlockHeaderConsensusParameters`. Such a view only
  comes from its parser, and builders take the owned counterpart (`OwnedBlockHeaderConsensusParameters`). Hashing the
  encoding instead of feeding fields one by one keeps the hash unambiguous (presence flags included) without a second
  encoder that can drift from the parser.
- Size limits are a consensus matter (a maximum block size of a few MB that will grow over time, so it is part of chain
  state, see "Terminology and constants"). They are checked on raw bytes at the untrusted boundary where blocks come
  from the network, not during parsing. Parsers stay size-agnostic except for structural bounds, such as rejecting
  bodies longer than `u32::MAX` bytes because an owned buffer can't hold them. Such bounds stay even where they "can't
  be hit today".

## Merkle trees

The book's `Consensus/Primitives/Hashing_and_Merkle_trees.md` explains tree keys, composability, when the number of
leaves is committed to and 16-byte nodes. Rules behind the current API on top of that:

- `ab-merkle-tree` is a generic, domain-free crate: no protocol-specific keys, tree aliases or size policies in it.
  Those live in `ab_core_primitives::trees` and `ab_core_primitives::farm_commitments`.
- Proposals to commit to the number of leaves in every tree were rejected, it breaks composability.
- Anything that pre-hashes, prefixes a size or otherwise adds bytes to a node pair costs an extra compression per node,
  so it needs a very good reason. Batch APIs in `ab-blake3` (`single_block_keyed_hash_many_exact()`, `const` variants)
  already exist, check before adding new ones.
- Consensus only has the whole seal key commitments tree (`SealKeyCommitmentsMerkleTree`), whose roots verifiers
  recover from paths, and its hasher (`SealKeyCommitmentsMerkleHasher`) for computing parts of it. Partial trees are a
  farmer implementation detail: `ab-farmer-components` keeps the roots of subtrees and computes the rest on the fly.
- Trees that need the number of leaves upfront take `TrustedLen` iterators. Prefer the bound style
  `Iter: IntoIterator<Item = ..., IntoIter: TrustedLen>`.

## Merkle tree performance

Trees hash as many pairs at once as `MerkleHasher::PARALLEL_PAIRS` declares, aiming at peak performance with as little
extra stack as possible:

- A hasher with `PARALLEL_PAIRS == 1` must compile to the same code as a plain sequential tree, which is why trees keep
  a separate sequential path next to the batched one (`SparseMerkleTree::compute_root_only()`, for example). Don't
  merge them to share code, and compare the generated code of both when changing either.
- `SparseMerkleTree` is tuned for the state trees in `ab_core_primitives::trees`. The tree of owners has a contiguous
  range of entries at the offset of its shard, sparse ranges from other shards with more gaps than entries, and
  scattered entries, while trees of individual owners have very few entries, mostly without neighbors. Isolated leaves
  dominate both, which is why their paths are lifted together in lanes. Merging lanes of clustered leaves was tried and
  rejected: the gain on the tree of owners wasn't worth the extra code, and trees of individual owners got slower.
  Measure changes with the `sparse_scattered()` cases in `benches/sparse.rs`, which are the closest to these
  distributions.
- Tree tests use the cheap hashers in `tests/integration/test_hasher.rs`, so they stay fast under Miri. BLAKE3 hashers
  are tested once, in `tests/integration/blake3.rs`.

## Super segments and shard segments

The book's `Consensus/Sharding/Sharded_history.md` describes how segments of shards are confirmed on the beacon chain,
and rustdoc of `derive_super_segment_for_block()` and `check_beacon_chain_shard_segments()` in
`ab-client-consensus-common` has the details. On top of that:

- Recent blocks may differ between forks, so they are always read through the ancestry of the block being verified
  (`shard_segment_roots()` takes a descendant root), never by number on the best chain. Super segments themselves don't
  depend on the fork, their base block and the blocks after it are confirmed.
- The highest confirmed local segment index of each shard is consensus state that belongs to beacon chain state, which
  doesn't exist yet. Until then the database derives it from persisted super segments, and Snap sync has no verifiable
  way to get it (see the `TODO` in the database).

## Solutions and pieces

- Solutions and pieces don't carry indices that can be derived, see "Piece indices that are not carried" in the book's
  `Consensus/Archival_history/Pieces.md`. Finding the super segment header with a binary search by segment index is
  cheap enough, don't add the super segment index back to save it.
- The book's `Consensus/Farming/` pages explain farm identity, seal keys, farm commitments, the genesis binding, the
  replot schedule and how verifiers recompute the farm commitments root from a solution and its seal. Rules for code
  on top of that:
  - Solution verification takes the genesis root, the rotation index, the seal and the pre-seal hash rather than a root
    and recomputes the root itself, so a verifier can't pass a root that doesn't come from the solution and the block.
    Don't add the roots to solutions or headers, and don't add separate checks of the shard membership commitment, its
    proof or the seal: a wrong one already results in a different root.
  - Binding `SectorId` or the Proof-of-Space seed to the chain directly was rejected as more invasive than deriving
    `SealKeyHashingKeys` from the genesis root. The contents of the genesis segment (zero padding included) play
    no part in preventing plotting before launch.
  - Farmers receive the shard rotation index in `SlotInfo`, which determines the shard membership commitment to reveal,
    and don't need to know anything else about shards.
  - Don't add an identifier of the farm to solutions. The shard membership commitments root, which verifiers recompute
    from the solution, identifies the farm, and the keys of its seal keys are derived from it.
- `ab_core_primitives::wots_plus_c_seal` provides WOTS+C one-time signatures for block seals, the book's
  `Consensus/Primitives/One_time_signatures.md` explains the scheme and why it is used the way it is. Its parameters and
  BLAKE3 hasher are fixed and private, so callers only see seal-specific types. Hash layouts are consensus, pinned by
  known-answer tests.
- Block production doesn't verify solutions again, block import does that, and so does every other node. The slot worker
  in `ab-client-block-authoring` hands all solutions for a slot to `BlockProducer`, which only checks which shards a
  solution can be used on and uses the first one. More than one for the same shard is assumed too rare to be worth
  handling. Producers for several kinds of shards are to be combined in a `BlockProducer` as well, the slot worker
  doesn't choose between shards.
- The farmer trusts its node by design: it signs the pre-seal hash its node sends without checking what it commits to,
  so the lack of such checks on the farmer side is not a bug.

## Proof-of-Space

The book's `Consensus/Primitives/Proof_of_Space.md` explains how Proof-of-Space is used as a masking function, and
`Consensus/Security.md` the attacks on storage. Proposals that were evaluated and not taken up:

- The plot format, proof fragments, chaining and plot filter of Chia's newer Proof-of-Space (CHIP-48). They make
  Proof-of-Space output cheap to store and look up on hard disks, while plots here store masked history and no proofs.
  A proof that is cheap to complete from a few stored bytes is what a masking function must not have (see
  "Compressing plots" in `Consensus/Security.md`).
- Tunable matching from CHIP-48, where the right entry carries a match key and a hash of each candidate pair has to
  have some zero bits. Every key bit doubles the cost of building a table, while verification stays the same. In a
  form that keeps buckets local, and the GPU design with them, it adds only hashing and lookups. Dedicated hardware
  does those far more cheaply than a farmer's CPU, and the memory that building tables needs, which such hardware
  can't shrink much, stays the same. Increasing `K` raises the memory too, so it is the lever for making tables more
  expensive to build. Lowering `K` and compensating with matching would be weaker still.
- Table building with hashes based on AES instructions, as in CHIP-48. The maintainer doesn't consider it a productive
  direction.

Optimizations of the GPU implementation that were tried in the CPU one (`ab-proof-of-space`) and didn't make it faster:

- Writing `y`s into buckets right after they are computed in the single-threaded `Table::create()`, instead of
  collecting all of them first. It was slower on Zen 4.
- Writing proofs in words instead of bytes.
- Deriving metadata of the second table from positions instead of storing it. Metadata is packed into 5 bytes on CPU,
  so reading 8 bytes of positions instead costs as much as not writing metadata saves.
- A different distance between buckets. It is not a power of two on CPU already.

## Archiving and sync

- Archiver code in `ab-archiving` and `ab-client-archiving` derives from single-chain Subspace. Conditions that only
  make sense there (several sync strategies, Substrate-era finalization comments, assumptions that every chain is the
  beacon chain) are artifacts to fix, not intent to preserve. Only the beacon chain genesis block is padded to a full
  segment.
- There is exactly one sync mechanism, "Snap sync", which is not implemented yet. Call it that, not "special sync" or
  "fast sync". Its contract, which archiver tests already model: all known segment headers are stored first, then a
  block from the end of the last known segment is inserted directly without its parent.

## Terminology and constants

- Definitions and terminology of the book's consensus overview apply to code too: "confirmed", never "final" or
  "finalized" (code under `subspace/` and blog posts are left as is), "block number" for height only, `block_offset`
  and `fork_offset`, "next best block", not "next block".
- Confirmation-related constants are `*_confirmation_depth` (`block_confirmation_depth`, `shard_confirmation_depth`, and
  `soft_confirmation_depth` on the database side, which only controls when blocks are written to disk). The database and
  other client crates take the individual values they need instead of the whole `ConsensusConstants`, to make mocking
  easier and keep arguments minimal.
- `ConsensusConstants` is for parameters that never change on a chain. The maximum block size is expected to rise over
  time, so it belongs to chain state, which doesn't exist yet. Don't move it into `ConsensusConstants`.
- The book's `Consensus/Parameters.md` has all planned values and how they depend on each other. The reasoning behind the
  ones that decide security is in `Consensus/Security.md`, with the models used to compute them.
  Don't propose other values without redoing these computations.
- Several values in `ab-node`'s chain spec are reduced for testing, with the production value in a `TODO` comment
  next to them. Reason about relationships between constants (such as whether one depth exceeds another) with both sets
  in mind, and don't call the test values bugs.
