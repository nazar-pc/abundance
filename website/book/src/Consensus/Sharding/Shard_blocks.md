# Shard blocks

The beacon chain is the only chain that everyone follows. So whatever happens on any shard has to be provable to someone
who only knows a beacon chain block root. A beacon chain block commits to intermediate shard blocks, and an intermediate
shard block commits to leaf shard blocks. The commitments are placed so that proofs through several levels stay short.

This page describes what blocks of intermediate and leaf shards consist of, how blocks include the blocks of child
shards, and how data is proven across levels. It builds on [Blocks], which describes the parts that all chains share.

[Blocks]: ../Blocks.md

The exact layouts are in the rustdoc of [`BeaconChainHeader`], [`IntermediateShardHeader`], [`LeafShardHeader`] and the
corresponding bodies:

| Part                 | Beacon chain                                                       | Intermediate shard              | Leaf shard                 |
|----------------------|--------------------------------------------------------------------|---------------------------------|----------------------------|
| Header prefix        | yes                                                                | yes                             | yes                        |
| Header result        | yes                                                                | yes                             | yes                        |
| Consensus info       | yes                                                                | yes                             | yes                        |
| Beacon chain info    |                                                                    | yes                             | yes                        |
| Child blocks root    | Intermediate shard blocks root                                     | Leaf shard blocks root          |                            |
| Consensus parameters | yes                                                                |                                 |                            |
| Seal                 | yes                                                                | yes                             | yes                        |
| Body                 | Own segments, intermediate shard blocks, Proof-of-Time checkpoints | Own segments, leaf shard blocks | Own segments, transactions |

[`BeaconChainHeader`]: /rust-docs/ab_core_primitives/block/header/struct.BeaconChainHeader.html
[`IntermediateShardHeader`]: /rust-docs/ab_core_primitives/block/header/struct.IntermediateShardHeader.html
[`LeafShardHeader`]: /rust-docs/ab_core_primitives/block/header/struct.LeafShardHeader.html

## The beacon chain reference

A shard block header doesn't have the consensus parameters that a beacon chain block header has. It has the block number
and the block root of a beacon chain block instead ([`BlockHeaderBeaconChainInfo`]). A shard block is checked with the
values that apply to the beacon chain block right after the referenced one:

- the solution range and the number of shards;
- the Proof-of-Time chain and its slot iterations;
- the shard rotation and its entropy (see [Shard assignment]);
- the history size, against which the solution is checked.

These are the values that a farm uses for its next solution. So one solution can be valid for a beacon chain block, an
intermediate shard block and a leaf shard block in the same slot.

[`BlockHeaderBeaconChainInfo`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderBeaconChainInfo.html
[Shard assignment]: Shard_assignment.md

Forks of the beacon chain can have different parameters and different Proof-of-Time outputs. This is why the header has
the block root and not only the block number: the root says which fork the shard block belongs to.

<!-- TODO: describe which beacon chain blocks a shard block can reference (how recent, how it relates to the reference
     of the parent block), what happens to shard blocks when the referenced beacon chain block is replaced, and which
     fork a shard prefers, once it is decided -->

The slot and the Proof-of-Time outputs are in the shard block header itself, like in beacon chain block headers. The
checkpoints are only in beacon chain block bodies.

<!-- TODO: describe how the Proof-of-Time outputs of a shard block are checked when its slots are not covered by
     checkpoints of a beacon chain block yet, once it is decided -->

The block root is the root of a tree over the header parts, like on the beacon chain. The leaves are in this order:
prefix, result, consensus info, seal, beacon chain reference. An intermediate shard block header has the root of the
included leaf shard blocks as the sixth leaf.

## Leaf shard blocks

Leaf shard blocks are the only blocks with transactions. The body ([`LeafShardBody`]) has two parts:

- the leaf shard's own new segments, if there are any;
- the transactions.

[`LeafShardBody`]: /rust-docs/ab_core_primitives/block/body/struct.LeafShardBody.html

The body root is the root of a tree with two leaves, the root of own segments and the root of transactions.

## Intermediate shard blocks

An intermediate shard block has the leaf shard blocks it includes instead of transactions. The body
([`IntermediateShardBody`]) has two parts:

- the intermediate shard's own new segments, if there are any;
- for each included leaf shard block: its header, the root of its transactions and its own segments.

[`IntermediateShardBody`]: /rust-docs/ab_core_primitives/block/body/struct.IntermediateShardBody.html

The transactions stay on the leaf shard. Their root is there because the body root of a leaf shard block is computed
from it and from the root of segments. So with both, anyone can check that the segments really belong to the header.

The intermediate shard block header has one part more than a leaf shard block header: the root of the tree over the
block roots of the included leaf shard blocks.

## Beacon chain blocks

For each included intermediate shard block, the body of a beacon chain block has:

- its header;
- its own segments;
- how many leaf shard blocks it includes;
- the segments of those leaf shard blocks, with the shard index and the position of the block they come from.

Leaf shard block headers stop at the intermediate shard (see [Three levels]). The segments of leaf shards go all the way
up, because the beacon chain builds global history from them (see [Sharded history]). They are small, 32 bytes for 128
MiB of blocks.

[Three levels]: Shard_hierarchy.md#three-levels
[Sharded history]: Sharded_history.md

Without leaf shard block headers, the beacon chain can still check these segments against the intermediate shard block
header. The body root of an intermediate shard block has three leaves:

1. the root of its own segments;
2. the root of the segments of the leaf shard blocks;
3. the root of the block roots of the leaf shard blocks.

The third one is in the intermediate shard block header, and the other two are computed from the beacon chain block
body. The tree of segments of leaf shard blocks has one leaf for each leaf shard block, 32 zero bytes if the block has
no segments.

Most trees hash the parts of a block in the way they are stored. This one doesn't. A leaf shard block doesn't store its
shard index next to its segments, because its header has it already, and so its own body root doesn't cover it. The
intermediate shard block adds the shard index of the leaf shard to the hash of its segments. The beacon chain needs
that: it doesn't have leaf shard block headers, so without the shard index in the hash, nothing would prove which shard
a segment came from. This way, each level can check everything it stores against the headers it has, and no level stores
anything only for the sake of a proof.

## Rules for included blocks

A parent block can include several blocks of the same child shard, or none. So a shard isn't tied to the pace of its
parent. A block includes at most 65535 child blocks, and it is only valid if:

- all included blocks are of child shards of the block's shard;
- they are ordered by shard index, and blocks of the same shard by block number, without repetitions;
- the body root in the header of each included block matches the segments that are included with it.

These are properties of the block alone, so they are checked before anything is known about the chain it extends. A
beacon chain block has to follow further rules for the segments it includes, which depend on earlier blocks.
[Sharded history] describes them.

When a shard switches to another fork, later blocks of the parent include the blocks of the new fork, with block numbers
that were already included before. The earlier blocks remain in the parent's history, but they no longer belong to the
shard.

<!-- TODO: describe which child shard blocks can be included (minimum depth, continuity of block numbers and parent
     links, solutions and seals of included headers) once it is decided -->

## Proving data of any shard

A value in the state of a leaf shard is proven against a beacon chain block root in five steps:

```d2
...@src/prelude

grid-rows: 2
*.width: 200

beacon: "Beacon chain\nblock root"
intermediate_blocks: "Intermediate shard\nblocks root"
intermediate: "Intermediate shard\nblock root"

value: "State root of\nthe leaf shard"
leaf: "Leaf shard\nblock root"
leaf_blocks: "Leaf shard\nblocks root"

beacon -> intermediate_blocks -> intermediate
intermediate -> leaf_blocks
leaf_blocks -> leaf -> value
```

| From                           | To                             | Hashes                            |
|--------------------------------|--------------------------------|-----------------------------------|
| Beacon chain block root        | Intermediate shard blocks root | 2                                 |
| Intermediate shard blocks root | Intermediate shard block root  | up to 10 for 1023 included blocks |
| Intermediate shard block root  | Leaf shard blocks root         | 2                                 |
| Leaf shard blocks root         | Leaf shard block root          | up to 10 for 1023 included blocks |
| Leaf shard block root          | State root, in the result part | 3                                 |

That is at most 27 hashes of 32 bytes and the 64-byte result part, less than 1 KB, even with the maximum number of
shards and a block of each of them. A proof of the value in the state of the leaf shard comes on top.

Each step goes through a block header only. This is why the roots of included blocks are in headers, although bodies
commit to them too: a proof through the body would need three or four more hashes for each level.

Transactions and segments are proven in the same way, through the body root instead of the state root. Older blocks are
covered as well. The header of every block commits to all its ancestors through `mmr_root` (see
[Merkle Mountain Range]), so a recent beacon chain block root is enough to prove a block at any level of the hierarchy
that was ever included.

[Merkle Mountain Range]: ../Primitives/Hashing_and_Merkle_trees.md#merkle-mountain-range

<!-- TODO: describe cross-shard communication once execution is specified -->
