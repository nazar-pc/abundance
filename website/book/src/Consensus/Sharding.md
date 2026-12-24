# Sharding

The previous chapters describe the beacon chain as if it were the only chain. This chapter adds the chains below it:
intermediate shards and leaf shards. [How/Sharding] explains why they exist and what sharding has to achieve. This
chapter describes how it works. It needs [Farming], [Blocks] and [Archival history].

[How/Sharding]: ../How/Sharding.md
[Farming]: Farming.md
[Blocks]: Blocks.md
[Archival history]: Archival_history.md

The beacon chain is a shard too, the one with index 0. In this chapter, "shards" without further detail means
intermediate and leaf shards, and a "shard block" is a block of one of them.

Most of the protocol is the same with shards. All chains share the slots and challenges of one Proof-of-Time chain and
one global history. Farms plot, audit and prove in the same way, whichever chains their blocks end up on. What changes
is this:

|                      | Beacon chain                                                       | Intermediate and leaf shards                                           | See                      |
|----------------------|--------------------------------------------------------------------|------------------------------------------------------------------------|--------------------------|
| Consensus parameters | Derived from earlier blocks, carried in beacon chain block headers | Follow from the beacon chain block that a shard block references       | [Shard blocks]           |
| Who produces blocks  | Any farm                                                           | Farms assigned to the shard in the current rotation                    | [Shard assignment]       |
| Solution range       | Adjusted at retargets                                              | The range of the beacon chain, multiplied by the number of shards      | [Farming on many chains] |
| Block body           | Intermediate shard blocks, Proof-of-Time checkpoints               | Leaf shard blocks on intermediate shards, transactions on leaf shards  | [Shard blocks]           |
| New segments         | Added to a super segment right away                                | Sent up to the beacon chain, added once the beacon chain confirms them | [Sharded history]        |

[Shard blocks]: Sharding/Shard_blocks.md
[Shard assignment]: Sharding/Shard_assignment.md
[Farming on many chains]: Sharding/Farming_on_many_chains.md
[Sharded history]: Sharding/Sharded_history.md

[Shard hierarchy] describes how shards are numbered and how their number changes.

[Shard hierarchy]: Sharding/Shard_hierarchy.md

## From a transaction to the plots

A transaction on a leaf shard passes through every part of the protocol:

```d2
...@src/prelude

grid-rows: 2
*.width: 200

leaf: "Leaf shard\nblock"
intermediate: "Intermediate\nshard block"
beacon: "Beacon chain\nblock"

plots: "Plots of\nall farms"
pieces: "Pieces"
super_segment: "Super segment"

leaf -> intermediate -> beacon
beacon -> super_segment
super_segment -> pieces -> plots
```

1. A farm assigned to the leaf shard produces a block with the transaction. The state of the leaf shard changes, and the
   leaf shard block header commits to the new state root.
2. An intermediate shard block includes the leaf shard block, and a beacon chain block includes the intermediate shard
   block. From here on, the transaction and its effects can be proven against the beacon chain block (see
   [Proving data of any shard]).
3. Once the leaf shard confirms the block, it archives it into a segment of its own. The root of the segment goes into a
   later leaf shard block, and up to the beacon chain the same way.
4. The beacon chain waits until the segment is unlikely to be replaced,
   `shard_confirmation_depth + block_confirmation_depth` blocks, and adds it to a super segment. Now its pieces have a
   place in the global history (see [Sharded history]).
5. Farms of all shards store pieces of the segment when they plot or replot sectors.

[Proving data of any shard]: Sharding/Shard_blocks.md#proving-data-of-any-shard

## Implementation notes

Shard indices, the number of shards and shard assignment are in [`ab_core_primitives::shard`]. Headers and bodies of
shard blocks are in [`ab_core_primitives::block`]. The rules for segments of shards on the beacon chain are in
[`ab_client_consensus_common::consensus_parameters`].

[`ab_core_primitives::shard`]: /rust-docs/ab_core_primitives/shard/index.html
[`ab_core_primitives::block`]: /rust-docs/ab_core_primitives/block/index.html
[`ab_client_consensus_common::consensus_parameters`]: /rust-docs/ab_client_consensus_common/consensus_parameters/index.html
