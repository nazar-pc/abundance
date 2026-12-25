# Global history

Farms plot pieces selected by their index in one global history, and solutions are verified against it. Beacon chain
blocks build this history by combining new segments into super segments. A super segment gives each of its segments, and
through it every piece, a global index. Its root goes into a beacon chain block header, and pieces are proven against
that root.

This page assumes [Segments] and [Pieces]. It describes a single chain, the beacon chain, where the global index of a
segment equals its local index.

[Segments]: Segments.md
[Pieces]: Pieces.md

## Super segments

A beacon chain block that includes new segments in its body also creates a super segment over them. Most blocks include
no new segments, and they create no super segment. Block 1 creates the first super segment, with the genesis segment as
its only segment. [Segments] describes which block includes which segments.

A super segment is an unbalanced Merkle tree with one leaf per segment, in the order in which the body includes them.
Each leaf is the BLAKE3 hash of four values ([`ShardSegmentRootWithPosition`]):

- the index of the shard that archived the segment, which is 0 for the beacon chain;
- the position of the segment in the super segment, starting from 0;
- the local segment index of the segment;
- the segment root.

[`ShardSegmentRootWithPosition`]: /rust-docs/ab_core_primitives/segments/struct.ShardSegmentRootWithPosition.html

The root of this tree is the super segment root. The tree hashes its inner nodes with a key of its own, and it commits
to its number of leaves (see [Committing to the number of leaves]).

[Committing to the number of leaves]: ../Primitives/Hashing_and_Merkle_trees.md#committing-to-the-number-of-leaves

The super segment root goes into the header of the block that creates the super segment, as one of the optional
consensus parameters. It is the only part of a super segment that a block carries. Every node derives the super segment
itself, and rejects a block whose root differs, is missing or shouldn't be there (see [Block verification]).

[Block verification]: ../Blocks/Block_verification.md

## Super segment headers

Every super segment has a [`SuperSegmentHeader`] with these fields:

- `index`: the [`SuperSegmentIndex`], 0 for the super segment of block 1 and one more for each following one;
- `root`: the super segment root;
- `prev_super_segment_header_hash`: the hash of the previous super segment header, all zeros for the first one;
- `max_segment_index`: the global index of the last segment in the super segment;
- `num_segments`: the number of segments in the super segment;
- `target_beacon_chain_block_number`: the number of the beacon chain block that creates the super segment and carries
  its root.

[`SuperSegmentHeader`]: /rust-docs/ab_core_primitives/segments/struct.SuperSegmentHeader.html
[`SuperSegmentIndex`]: /rust-docs/ab_core_primitives/segments/struct.SuperSegmentIndex.html

Like segment headers, super segment headers form a hash chain, so a trusted one pins every one before it.

The first few super segments of a chain could look like this:

```d2
...@src/prelude

direction: left

ss0: "Super segment 0,\nroot in block 1" {
  grid-columns: 1
  header: "max_segment_index: 0\nnum_segments: 1"
  s0: "Segment 0\npieces 0–255"
}

ss1: "Super segment 1,\nroot in block n" {
  grid-columns: 1
  header: "max_segment_index: 2\nnum_segments: 2"
  s1: "Segment 1\npieces 256–511"
  s2: "Segment 2\npieces 512–767"
}

ss2: "Super segment 2,\nroot in block m" {
  grid-columns: 1
  header: "max_segment_index: 3\nnum_segments: 1"
  s3: "Segment 3\npieces 768–1023"
}

ss1 -> ss0: "previous\nheader\nhash"
ss2 -> ss1: "previous\nheader\nhash"
```

## Global indices

The segments of a super segment get consecutive global indices, of type [`SegmentIndex`]. The genesis segment has global
index 0. Each later super segment continues where the previous one ended. Its `max_segment_index` is the previous super
segment header's `max_segment_index` plus its own `num_segments`. So a super segment covers the global indices from
`max_segment_index - num_segments + 1` to `max_segment_index`, and the segment at position `p` has global index
`max_segment_index - num_segments + 1 + p`.

[`SegmentIndex`]: /rust-docs/ab_core_primitives/segments/struct.SegmentIndex.html

Pieces are numbered in one sequence across all of history. Each archived history segment contains 256 pieces. The piece
at position `piece_position` (0 to 255) in the segment with global index `segment_index` has the [`PieceIndex`]
`segment_index * 256 + piece_position`. So a piece index alone determines both the segment and the position of the piece
in it.

[`PieceIndex`]: /rust-docs/ab_core_primitives/pieces/struct.PieceIndex.html

Super segments cover consecutive ranges of global indices. So the header of the super segment that contains a segment
can be found with a binary search over `max_segment_index`, and the position of the segment in it follows from the
formula above. This is how a verifier finds the place of a piece from nothing but its piece index (see
[Verifying a piece]).

[Verifying a piece]: Pieces.md#verifying-a-piece

## History size

[`HistorySize`] is the number of segments in global history, counting the genesis segment. History size 1 is the
genesis segment alone. History size `h` covers the global indices 0 to `h - 1`, which is `h * 256` pieces. A super
segment header gives the history size up to and including that super segment: its `max_segment_index + 1`.

[`HistorySize`]: /rust-docs/ab_core_primitives/segments/struct.HistorySize.html

Sectors and solutions refer to history by its size. A sector is plotted at some history size and selects its pieces
from the history of that size (see [Plotting]). A solution states the history size of its sector.

[Plotting]: ../Farming/Plotting.md

Verification of a block takes the current history size from the super segments that blocks before it created on its
chain. It is `max_segment_index + 1` of the latest of them. A super segment that the block itself creates doesn't count,
so new history can be used in solutions from the next block on. Block 1 is the exception, because no block before it
created a super segment. It uses history size 1: the genesis segment, which is in the super segment it creates.

A solution whose history size is larger than the current history size is rejected. The piece of the solution is checked
against the super segment that contains its segment, as described above.

## The same super segment on every node

The new segments of a block contain only confirmed blocks, which are the same on every chain that can still be extended
(see [Segments]). So all blocks with the same block number create the same super segment, on every fork and on every
node. A node can therefore store a super segment as soon as it imports the block that creates it, without waiting for
confirmation, and super segment headers form one sequence shared by all forks.

## Limit on segments

A super segment holds at most [`SuperSegmentRoot::MAX_SEGMENTS`] = \\(2^{20} - 1 \\) segments. The limit is one
less than \\(2^{20} \\), so that the number of segments fits into 20 bits. A proof in a tree of that size has at most
20 nodes, which is the room the segment proof in a piece has.

[`SuperSegmentRoot::MAX_SEGMENTS`]: /rust-docs/ab_core_primitives/segments/struct.SuperSegmentRoot.html

A block body includes at most 255 own segments of the beacon chain. On a single chain, a super segment therefore stays
far below the limit.

<!-- TODO: describe what happens when shard segments exceed the limit of one super segment once it is decided -->

> [!TIP]
> **With shards**
>
> A super segment also contains the segments of intermediate and leaf shards that the beacon chain has confirmed. They
> come after the beacon chain's own segments, so global indices no longer match local ones. The leaves commit to the
> shard index and local segment index that a piece carries, so pieces are checked in the same way (see
> [Sharded history]).

[Sharded history]: ../Sharding/Sharded_history.md
