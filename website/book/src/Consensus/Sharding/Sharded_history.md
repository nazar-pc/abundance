# Sharded history

Every shard archives its own blocks into its own segments, as described in [Segments]. But farms on all shards plot one
global history, and solutions are checked against it on every chain. The beacon chain builds it by ordering the segments
of individual shards in super segments (see [Global history]).

[Segments]: ../Archival_history/Segments.md
[Global history]: ../Archival_history/Global_history.md

The beacon chain adds its own segments to a super segment right away, because every node of the beacon chain has derived
them itself. It can't do that with segments of other shards. Nodes of the beacon chain don't follow those shards, so
they can't know whether a segment root is right.

The confirmation of a shard isn't enough either. An intermediate or leaf shard confirms blocks from its own point of
view. An attacker who gets most of the space of a shard for one rotation can make it confirm invalid blocks, and later
farms have to be able to replace them. So the beacon chain confirms segments of shards again, after a much longer wait.
This page describes how that works.

## The way up

1. A leaf shard confirms and archives its blocks. When a segment is complete, the next leaf shard block includes its
   root and its local segment index.
2. An intermediate shard block includes the leaf shard block with its segments. The intermediate shard also archives its
   own blocks, and includes the roots of its own segments.
3. A beacon chain block includes the intermediate shard block, with its own segments and those of the leaf shard blocks
   in it. The header of the intermediate shard block commits to all of them (see [Beacon chain blocks]).

[Beacon chain blocks]: Shard_blocks.md#beacon-chain-blocks

Only roots and indices move up. The segments themselves stay on the nodes that follow the shard, until farms plot their
pieces.

## When the beacon chain confirms a segment

The beacon chain block that includes a segment of a shard is the *base block* of that segment. The next
`shard_confirmation_depth` beacon chain blocks are its *shard confirmation window*. If no block in the window shows that
the shard replaced the segment, the segment is confirmed by the beacon chain.

Block `n` creates the super segment with the confirmed segments of base block
`n - block_confirmation_depth - shard_confirmation_depth`. For example, with `block_confirmation_depth` of 5 and
`shard_confirmation_depth` of 2:

```d2
...@src/prelude

grid-rows: 1
grid-gap: 20

base: "n − 7\nbase\nblock"
window: "Shard confirmation window" {
  grid-rows: 1
  w1: "n − 6"
  w2: "n − 5"
}
rest: "Can still be replaced" {
  grid-rows: 1
  b4: "n − 4"
  b3: "…"
  b1: "n − 1"
}
target: "n\ncreates super\nsegment"

base -> window -> rest -> target
```

All blocks that the super segment depends on are confirmed when block `n` is added. All chains that can still be
extended contain these blocks, so they all create the same super segment.

With the planned depths of 200 and 1080 blocks, a super segment includes a segment 1280 blocks after its base block,
about 4 hours and 16 minutes.

## When a shard replaces a segment

The last blocks of a shard are replaced by another fork from time to time, for example when two farms win at almost the
same time. The parents then include the blocks of the new fork, and the beacon chain may see a segment that it has seen
before. This is normal and changes nothing. A segment contains only blocks that the shard has confirmed, so both forks
include the same segment with the same root.

A segment is replaced if the shard includes a different root for the same local segment index. This only happens if the
shard replaced blocks that it had confirmed. All later segments are replaced too, because each segment contains the
segment header of the one before it.

If this happens within the window, the segments of the base block are dropped, starting with the replaced one. For
example, the base block includes segments 7 and 8 of a shard, and 7′ and 8′ are segments with the same local segment
indices but different roots:

| Segments of the shard in the window | Super segment of block `n` | Dropped |
|-------------------------------------|----------------------------|---------|
| None                                | 7, 8                       |         |
| 7, 8                                | 7, 8                       |         |
| 9                                   | 7, 8                       |         |
| 8′, 9                               | 7                          | 8       |
| 7′, 8′                              |                            | 7, 8    |

The block that includes a new segment is the base block of that segment, with a window of its own. So replacing a
segment starts the wait from the beginning.

A segment that is included again with the same root isn't new in that block. It replaces nothing, and the block isn't
another base block for it. So every segment is added to a super segment once, however often it is included.

### Replaced segments are a signal

Anyone who follows the beacon chain sees when a shard replaces a segment, and that something is wrong with the shard. A
node can then start to follow the shard, although none of its farms is assigned to it. It doesn't produce blocks there,
but it adds one more honest participant to the shard while the shard needs them the most.

## Which segments a block can include

A beacon chain block with segments of shards must follow these rules ([`check_beacon_chain_shard_segments()`]):

- **No confirmed segments.** Once the window of a base block has passed, the segments that were not dropped can't be
  included again, even though their super segment is created `block_confirmation_depth` blocks later. Otherwise the same
  local segment index could end up in global history twice.
- **No gaps.** The first segment of a shard in the block has a local segment index at most one above the segment of the
  shard that was included most recently. It can be lower if another fork of the shard includes segments again. A shard
  that has no included segments yet starts with index 0. Further segments of the shard in the same block continue one by
  one.
- **No replacement within a block.** If a shard replaced a segment, the old and the new one can't be in the same block.
  The new one goes into a later block, so that it always starts a new window.

[`check_beacon_chain_shard_segments()`]: /rust-docs/ab_client_consensus_common/super_segments/fn.check_beacon_chain_shard_segments.html

A block that breaks any of them is invalid. Together they guarantee that the segments of each shard are in global
history exactly once, in the order of their local segment indices and without gaps.

What was included before is always looked up on the chain that the block extends. Different forks of the beacon chain
can include different shard blocks, and the rules apply to each of them separately.

A shard can't replace a segment that the beacon chain has confirmed, whatever happens on the shard. Nodes of the shard
that confirmed another fork than the beacon chain can't continue on it. They have to start again with the fork that the
beacon chain confirmed.

## Why the wait is long

If most of the space of a leaf shard belongs to an attacker in one rotation, a segment with invalid blocks can reach the
beacon chain, and the beacon chain includes its root without noticing. There are no fraud proofs or challenges. The
farms of the next rotation correct it: honest farms don't build on invalid blocks. They extend the last valid block,
their fork overtakes the invalid one, and the beacon chain sees another root for the same local segment index.

So the wait has to span several rotations, with other farms in each of them. The planned `shard_confirmation_depth` of
1080 blocks is three times the `shard_rotation_interval` of 360 blocks. For an invalid segment to get into global
history, the attacker has to stay ahead of honest farms in all of these rotations together.
[How much space a leaf shard needs] shows how rare that is.

[How much space a leaf shard needs]: ../Security.md#how-much-space-a-leaf-shard-needs

A transaction on a shard has the same two levels of confirmation. The shard confirms it after `block_confirmation_depth`
blocks of its own. That is as safe as the farms that are assigned to the shard at that time. Once the beacon chain has
confirmed it too, replacing it would take a majority over several rotations. Other shards don't follow the shard and
only see it through the beacon chain. So they have to wait for the beacon chain too before they can rely on the
transaction, which makes this wait the latency of communication between shards.

## Blocks of child shards

Not only segments are confirmed this way. The beacon chain has the block headers of intermediate shards, and an
intermediate shard has those of its leaf shards. So a node of the parent chain runs a light client of all child shards,
without following them. It treats the included block headers similarly to segments: block headers of another fork
replace earlier ones with the same block numbers, and a block of a child shard is confirmed once it wasn't replaced for
long enough.

## Order in a super segment

A super segment starts with the beacon chain's own segments. The confirmed segments of shards follow in the order in
which the base block includes them: for each intermediate shard block, its own segments first, then the segments of its
leaf shards.

The position in the super segment gives a segment its global index (see [Global indices]). The global index says nothing
about the shard. So pieces carry the shard index and the local segment index, and the leaf of the segment in the super
segment commits to both. Everything else about global history is the same as with a single chain. Pieces are selected,
plotted and verified in the same way, whichever shard they came from.

[Global indices]: ../Archival_history/Global_history.md#global-indices
