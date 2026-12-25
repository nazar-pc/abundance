# Blocks

A block extends its chain by one step. Its header claims a slot with a solution, links to the parent block and commits
to everything the block contains. Its body carries the data that the header commits to. Many users of a block need only
one value from it, such as the state root or one segment root. Light clients and other shards are examples. So the
block root is built in a way that lets any one part of a header be proven with a short Merkle proof, without the rest
of the header or the body. Every node also verifies every block it imports. So blocks are encoded in a layout that can
be checked where the bytes are, without copying them into other data structures.

This page describes what a block consists of and what each part commits to. The other pages of this chapter describe
what happens to a block:

- [Proof-of-Time in blocks]: how blocks carry the Proof-of-Time chain forward and inject entropy into it.
- [Block production and sealing]: how a node builds a block with a farm's solution, and how the farm seals it.
- [Block verification]: every rule a block must satisfy before it is imported.
- [Confirmation]: when a block can no longer be replaced, and what that enables.
- [Genesis and bootstrap]: how the chain starts, and when each periodic rule first takes effect.

[Proof-of-Time in blocks]: Blocks/Proof_of_Time_in_blocks.md
[Block production and sealing]: Blocks/Block_production_and_sealing.md
[Block verification]: Blocks/Block_verification.md
[Confirmation]: Blocks/Confirmation.md
[Genesis and bootstrap]: Blocks/Genesis_and_bootstrap.md

The chapter assumes [Slots], [Archival history] and [Farming]. This page describes beacon chain blocks. [Shard blocks]
compares them with the blocks of other shards.

[Slots]: Slots.md
[Archival history]: Archival_history.md
[Farming]: Farming.md

## Header parts

A block header is a sequence of parts. Each part is hashed on its own into the block root, as described below. Four
parts are the same in the headers of every chain, the beacon chain included. The beacon chain header adds two parts of
its own. The rustdoc of [`BeaconChainHeader`] links the types of all parts.

[`BeaconChainHeader`]: /rust-docs/ab_core_primitives/block/header/struct.BeaconChainHeader.html

### Parts of every header

- **Prefix** ([`BlockHeaderPrefix`]): what is known about the block before building it starts. The block number and
  the shard index say where the block belongs. The shard index also determines which kind of header follows: the
  beacon chain is the shard with index 0. The timestamp is checked as described in [Block timestamps]. The parent root
  is the block root of the parent block. `mmr_root` commits to the block roots of all ancestors of the block in its
  chain, so that a recent header can prove that any earlier block is its ancestor (see [Merkle Mountain Range]).
- **Result** ([`BlockHeaderResult`]): what can only be computed once the contents of the block are fixed. The body root
  commits to the body and the state root to the state of contracts. Both are described below.
- **Consensus info** ([`BlockHeaderConsensusInfo`]): the slot that the block claims, the Proof-of-Time output of that
  slot, the Proof-of-Time output of its future slot, and the solution. The outputs tie the block to the Proof-of-Time
  chain (see [Slots] and [Proof-of-Time in blocks]). The solution proves that the farm's plot holds a chunk of archived
  history that is close enough to the slot's challenge (see [Proving]).
- **Seal** ([`BlockHeaderSeal`]): a byte with the seal type, followed by the seal. WOTS+C is the only seal type. The
  seal is a one-time signature of the pre-seal hash by the farm whose solution is in the header. It also carries the
  index of the seal key and the proof of its public key in the farm's seal key commitments tree (see
  [One-time signatures] and [Farm identity and seal keys]).

[`BlockHeaderPrefix`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderPrefix.html
[Block timestamps]: Slots.md#block-timestamps
[Merkle Mountain Range]: Primitives/Hashing_and_Merkle_trees.md#merkle-mountain-range
[`BlockHeaderResult`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderResult.html
[`BlockHeaderConsensusInfo`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderConsensusInfo.html
[Proving]: Farming/Proving.md
[`BlockHeaderSeal`]: /rust-docs/ab_core_primitives/block/header/enum.BlockHeaderSeal.html
[One-time signatures]: Primitives/One_time_signatures.md
[Farm identity and seal keys]: Farming/Farm_identity_and_seal_keys.md

A beacon chain header takes 2662 to 2746 bytes, depending on which optional consensus parameters it carries. The
1832-byte solution and the 589-byte seal make up most of it.

### Parts of beacon chain headers

**Intermediate shard blocks root.** The root of a Merkle tree over the block roots of the intermediate shard blocks
that the body includes (see [Shard blocks]). The body root commits to the same value. It is repeated in the header on
purpose: a proof of an intermediate shard block against a beacon chain block root then goes through the header alone,
which keeps it short. On a single chain the body includes no intermediate shard blocks, and this root is 32 zero bytes.

[Shard blocks]: Sharding/Shard_blocks.md

**Consensus parameters** ([`BlockHeaderConsensusParameters`]). Values that follow from the chain before the block.
Every node derives them itself, and verification rejects a block whose header carries different ones (see
[Block verification]). Three of them are always present ([`BlockHeaderFixedConsensusParameters`]):

- `solution_range`: the solution range that the solution of this block must be within (see [Auditing]).
- `slot_iterations`: the number of Proof-of-Time iterations of the slot right after the parent block's slot (see
  [Slots]).
- `num_shards`: the number of intermediate shards and the number of leaf shards per intermediate shard (see
  [Shard hierarchy]).

[`BlockHeaderConsensusParameters`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderConsensusParameters.html
[`BlockHeaderFixedConsensusParameters`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderFixedConsensusParameters.html
[Auditing]: Farming/Auditing.md
[Shard hierarchy]: Sharding/Shard_hierarchy.md

A byte of flags follows. It says which of three optional values are present:

- `super_segment_root`, in a block that creates a super segment (see [Global history]);
- `next_solution_range`, in a block at a retarget: the solution range from the next block on (see [Auditing]);
- `pot_parameters_change`, a pending change of Proof-of-Time parameters: the slot at which it takes effect, the number
  of iterations from that slot on, and the entropy injected there. It is present from the block that schedules the
  change until the slot iterations of a block include it (see [Proof-of-Time in blocks]).

[Global history]: Archival_history/Global_history.md

> [!TIP]
> **With shards**
>
> Intermediate and leaf shard block headers have the same four shared parts. Instead of the parts of beacon chain
> headers, they reference a beacon chain block by its block number and block root ([`BlockHeaderBeaconChainInfo`]),
> and an intermediate shard header also carries the root of the leaf shard blocks it includes. See [Shard blocks].

[`BlockHeaderBeaconChainInfo`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderBeaconChainInfo.html

## The block root

A block is identified by its block root ([`BlockRoot`]). Other blockchains call this value the block hash, but it is
not a hash of the encoded header. It is the root of a Merkle tree with one leaf per header part. Each leaf is the
BLAKE3 hash of the encoding of its part. The intermediate shard blocks root is already a hash, so it is a leaf as it
is. The leaves are in this order:

1. prefix;
2. result;
3. consensus info;
4. seal;
5. intermediate shard blocks root;
6. consensus parameters.

[`BlockRoot`]: /rust-docs/ab_core_primitives/block/struct.BlockRoot.html

The tree is an unbalanced tree (see [Balanced and unbalanced trees]). Its inner nodes are hashed with a key that is
different for each kind of header (see [Keys as domain separators]).

[Balanced and unbalanced trees]: Primitives/Hashing_and_Merkle_trees.md#balanced-and-unbalanced-trees
[Keys as domain separators]: Primitives/Hashing_and_Merkle_trees.md#keys-as-domain-separators

```d2
...@src/prelude

direction: up

prefix: "Prefix"
result: "Result"
consensus_info: "Consensus info"
seal: "Seal"
shard_blocks: "Intermediate shard\nblocks root"
parameters: "Consensus\nparameters"

pair_1: "Keyed hash"
pair_2: "Keyed hash"
pair_3: "Keyed hash"
upper: "Keyed hash"
root: "Block root"

prefix -> pair_1
result -> pair_1
consensus_info -> pair_2
seal -> pair_2
shard_blocks -> pair_3
parameters -> pair_3
pair_1 -> upper
pair_2 -> upper
upper -> root
pair_3 -> root
```

A tree with six leaves has proofs of at most three hashes. Someone who trusts a block root can check one part with
that part and its proof alone. For example, the state root comes with the 64-byte result part and a proof of three
hashes, instead of a whole header of about 2.7 KB.

The seal is one of the leaves, so the block root identifies the sealed block.

Block roots are how blocks refer to each other. A header carries the block root of its parent, and the Merkle Mountain
Range in the prefix is built from block roots. Shard blocks reference beacon chain blocks by block root, and a parent
shard commits to the block roots of the child shard blocks it includes.

## The pre-seal hash

The seal signs the pre-seal hash. A seal can't sign itself, so the pre-seal hash covers every part of the header except
the seal. The seal is the last part of every header. So the pre-seal hash is the BLAKE3 hash of the encoded header up
to the seal, a contiguous range of bytes. It is not a node of the tree of the block root.

Through the body root and the state root, the pre-seal hash covers the body and the state too. So the seal binds the
farm's solution to the whole contents of the block. [Block production and sealing] describes how a farm seals a block.

## The body

A beacon chain block body ([`BeaconChainBody`]) has three parts:

- **Own segments** ([`OwnSegments`]): the roots of the beacon chain's own segments that the block includes, with the
  local segment index of the first of them. Most blocks include none. [Including new segments in blocks] describes
  which block includes which segments.
- **Intermediate shard blocks** ([`IntermediateShardBlocksInfo`]): the headers of the intermediate shard blocks that
  the beacon chain block includes, with their own segments and the segments of the leaf shard blocks they include. See
  [Shard blocks].
- **Proof-of-Time checkpoints** ([`PotCheckpoints`]): the checkpoints of every slot after the parent block's future
  slot, up to and including the block's own future slot. See [Proof-of-Time in blocks].

[`BeaconChainBody`]: /rust-docs/ab_core_primitives/block/body/struct.BeaconChainBody.html
[`OwnSegments`]: /rust-docs/ab_core_primitives/block/body/struct.OwnSegments.html
[Including new segments in blocks]: Archival_history/Segments.md#including-new-segments-in-blocks
[`IntermediateShardBlocksInfo`]: /rust-docs/ab_core_primitives/block/body/struct.IntermediateShardBlocksInfo.html
[`PotCheckpoints`]: /rust-docs/ab_core_primitives/pot/struct.PotCheckpoints.html

The body root in the header is the root of a balanced Merkle tree with four leaves:

1. the root of own segments, or 32 zero bytes if the block includes none;
2. the root of the segments of the included intermediate shard blocks, including the segments of their leaf shards;
3. the root of the block roots of the included intermediate shard blocks, the value that the header repeats;
4. the BLAKE3 hash of all Proof-of-Time checkpoints.

Segment roots are not stored in headers. A segment root is proven against the body root, and the body root against
the block root through the result part. The segments of shards have a leaf of their own, so they can be proven without
the headers of the shard blocks that carry them.

## The state root

The state root commits to the state of contracts. Contracts keep their state in storage slots, which have nothing to do
with the slots of consensus. Each storage slot is owned by one contract and managed by one contract, which may be the
same (see [Storage model]).

[Storage model]: ../Execution_environment/Contracts_overview.md#storage-model

The state root is the root of a sparse Merkle tree over the 128-bit addresses of owners (see [Sparse Merkle trees]). The
leaf at the address of an owner is the root of that owner's own sparse tree, which has a leaf at the address of each
contract that manages one of its storage slots. That leaf is the BLAKE3 hash of the contents of the storage slot.

[Sparse Merkle trees]: Primitives/Hashing_and_Merkle_trees.md#sparse-merkle-trees

Every node computes the state root itself when it imports a block, and rejects a block whose header carries a
different one (see [Block verification]).

<!-- TODO: describe how executing the transactions of a block changes the state root once execution is specified, and
     which contracts' storage slots the state root covers (today the state of system contracts) -->

## Encoding

Blocks are not serialized with a general-purpose format. A block is its header, zero bytes up to the next 16-byte
boundary, and its body. Headers and bodies have a fixed layout. Values are stored as they are in memory, as
little-endian integers and byte arrays. Zero padding makes values that need alignment start at aligned addresses.
Variable parts are preceded by their counts, and optional values by flags, like the consensus parameters.

So a parser doesn't decode a block into new data structures. It checks the bytes in place and returns references into
them. It checks lengths, counts, flags, padding and values for which not every bit pattern is valid. A block can be
verified in the buffer that holds it, without copying it. Padding must be zero and unknown flags are rejected, so every
block has exactly one encoding. Hashes of encoded bytes, such as the pre-seal hash, therefore depend only on the
contents of the block. The same bytes of the header and body are what archiving copies into segments (see
[Segments]).

[Segments]: Archival_history/Segments.md

The layout descriptions on the `try_from_bytes()` functions in [`ab_core_primitives::block`] are the specification of
the encoding.

[`ab_core_primitives::block`]: /rust-docs/ab_core_primitives/block/index.html

## Implementation notes

Headers are in [`ab_core_primitives::block::header`] and bodies in [`ab_core_primitives::block::body`]. The Merkle
trees of block roots and body roots are type aliases in [`ab_core_primitives::trees`]. [`GlobalState`] computes the
state root.

[`ab_core_primitives::block::header`]: /rust-docs/ab_core_primitives/block/header/index.html
[`ab_core_primitives::block::body`]: /rust-docs/ab_core_primitives/block/body/index.html
[`ab_core_primitives::trees`]: /rust-docs/ab_core_primitives/trees/index.html
[`GlobalState`]: /rust-docs/ab_client_consensus_common/state/struct.GlobalState.html
