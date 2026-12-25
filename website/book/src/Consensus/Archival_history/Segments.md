# Segments

Archiving turns the confirmed blocks of a chain into a sequence of recorded history segments of a fixed size. On this
page, "segment" means a recorded history segment. This page describes when blocks are archived, how they are written
into a segment, how consecutive segments are linked, and which block includes a new segment. [Pieces] describes how a
segment becomes an archived history segment of pieces.

[Pieces]: Pieces.md

## Archiving confirmed blocks

A node's archiver appends the blocks of a chain to the archived history of that chain, one block at a time, in order of
block number. A block is archived once it is confirmed. When a block with block number `n` is imported, block
`n - block_confirmation_depth` is confirmed, and the archiver adds it to archived history. Importing block `n` doesn't
complete until the archiver has processed that block. If the block completes a segment, the segment is
therefore known before any block on top of block `n` is built or verified. This matters because such a block must
include the new segment, as described in [Including new segments in blocks].

[Including new segments in blocks]: #including-new-segments-in-blocks

The genesis block is archived right away, without waiting for confirmation. On the beacon chain it is followed by
padding up to the end of the first segment, which completes that segment. Farms therefore have history to plot from
the start (see [Genesis and bootstrap]).

[Genesis and bootstrap]: ../Putting_it_together/Genesis_and_bootstrap.md

The archiver never undoes its work. Segment roots end up in blocks and super segments, and farms plot pieces derived
from them. If archived history could change, those roots and plots would become invalid. Confirmation guarantees that
it doesn't. A confirmed block can't be replaced, so every chain that can still be extended contains every archived
block. Each block to archive is a child of the last archived block, and archived history is append-only.

## Segment items

A recorded history segment holds 128 MiB of data ([`RecordedHistorySegment::SIZE`]), which is 128 records of 1 MiB. The
size is the same for every segment, so every segment yields the same number of pieces. A piece index therefore
determines the segment of the piece and its position in it (see [Global history]). Block boundaries don't line up with
segment boundaries. So a block can start in one segment and continue in the next.

[Global history]: Global_history.md
[`RecordedHistorySegment::SIZE`]: /rust-docs/ab_core_primitives/segments/struct.RecordedHistorySegment.html

The contents of a segment are a sequence of items. Each item starts with a byte that gives its kind. Sizes are 32-bit
little-endian integers. There are five kinds:

| Kind | Item                  | Contents                                                                   |
|------|-----------------------|----------------------------------------------------------------------------|
| 0    | Padding               | Zero bytes until the end of the segment                                    |
| 1    | Block                 | Header size, body size, header, body                                       |
| 2    | Block start           | Header size, body size, the first bytes of the block until the segment end |
| 3    | Block continuation    | Number of bytes, then that many of the next bytes of the block             |
| 4    | Parent segment header | The header of the previous segment                                         |

The bytes of a block are its header followed by its body, both copied unchanged. Their sizes are recorded separately, so
a reader can split a block into header and body without parsing it. Items don't record block numbers. A reader derives
them from the parent segment header, as described below. The exact layout is in the [`ab-archiving`] crate
documentation.

[`ab-archiving`]: /rust-docs/ab_archiving/index.html

The archiver keeps one segment open and writes each block into it:

1. If the open segment can hold a block item with the whole block, write one.
2. Otherwise, write a block start item with as many bytes of the block as fit, and complete the segment. Write the rest
   of the block into the following segments, one block continuation item per segment. Each holds as many of the
   remaining bytes as fit, and each segment it fills is completed.
3. Whenever the space left in the open segment is too small for a block item with at least one byte of a block,
   complete the segment.

Completing a segment fills the rest of it with zero bytes. A zero byte where the next item would start is the kind of a
padding item, so this filler reads as a padding item. Every segment except the first starts with a parent segment
header item, which holds the header of the segment completed before it.

As a result, a block start always holds at least one byte of its block, but never the whole block. A segment holds at
most one block start, at its end. It holds at most one block continuation, right after the parent segment header.

Two consecutive segments look like this:

```d2
...@src/prelude

grid-rows: 2
grid-columns: 5
horizontal-gap: 0
vertical-gap: 20

label_i: "Segment i" {style.stroke-width: 0; style.fill: transparent}
parent_i: "Parent header i − 1"
b41: "Block 41"
b42: "Block 42"
start: "Block start 43"
label_next: "Segment i + 1" {style.stroke-width: 0; style.fill: transparent}
parent_next: "Parent header i"
cont: "Block continuation 43"
b44: "Block 44"
more: "…"
```

History contains blocks, and blocks contain transactions. So users can store data in history with ordinary
transactions, and retrieve it later from the Distributed Storage Network (see [Retrieval and storage]). For that, the
archiver maps objects inside blocks, such as data in a transaction, to where each of them starts in archived history:
the position of a piece in its segment and an offset in the record of that piece ([`GlobalObject`]). Once a super
segment gives the segment its global index, the position becomes a piece index. These mappings are what turns archived
history into storage that users can retrieve data from.

[Retrieval and storage]: Retrieval_and_storage.md
[`GlobalObject`]: /rust-docs/ab_archiving/objects/struct.GlobalObject.html

## Segment headers

Each complete segment has a [`SegmentHeader`] with four fields:

- the index of the segment in its chain, a [`LocalSegmentIndex`], starting from 0;
- the segment root, described in [Pieces];
- the hash of the header of the previous segment, all zeros for the first segment;
- the last archived block: the number of the last block that has bytes in the segment, and how many bytes of its header
  followed by its body were archived so far if the block continues in the next segment.

[`SegmentHeader`]: /rust-docs/ab_core_primitives/segments/struct.SegmentHeader.html
[`LocalSegmentIndex`]: /rust-docs/ab_core_primitives/segments/struct.LocalSegmentIndex.html

Each segment header carries the hash of the one before it, so segment headers form a hash chain. A trusted segment
header pins every segment header before it.

The parent segment header item at the start of every segment except the first holds the whole header of the previous
segment. This has two effects:

- **The segment root commits to all earlier history.** The segment root commits to every byte of the segment, including
  the previous segment header. That segment header contains the previous segment root, which in turn commits to the
  segment header before it, and so on back to the first segment.
- **A segment can be decoded on its own.** The parent segment header tells a reader the index of the segment: one more
  than the parent's. Its last archived block gives the number of the first block that starts in the segment, and
  whether the segment begins with the continuation of a block. [`Reconstructor`] uses this to recover blocks from the
  pieces of consecutive segments, and checks that each segment follows the previous one.

[`Reconstructor`]: /rust-docs/ab_archiving/reconstructor/struct.Reconstructor.html

A segment header and its last archived block are all the state the archiver needs. To continue from them, the archiver
starts the next segment with that segment header and writes the rest of the last archived block, if any. Archiving then
goes on with the next block. No earlier blocks are needed.

## Including new segments in blocks

Every new segment is included in the body of a block of its chain. The body holds the local segment index of the first
new segment and the roots of all new segments in order ([`OwnSegments`]). The body root in the block header commits to
them.

[`OwnSegments`]: /rust-docs/ab_core_primitives/block/body/struct.OwnSegments.html

Take a segment whose last archived block is `n`. Block `n` is archived when block `n + block_confirmation_depth` is
imported, so that is when the segment is completed. The next block, `n + block_confirmation_depth + 1`, must include
it. A large block can complete several segments. All of them have `n` as their last archived block and are included
together in that block. Every node derives the same segments from its own archived history. Verification rejects a
block that includes different segments, including a block that includes segments when there are none to include or
leaves out segments it must include.

The genesis segment of the beacon chain is the exception. It is included in block 1. The beacon chain block that
includes new segments of the beacon chain also immediately adds their roots to a new super segment (see
[Global history]). Segments of other shards take a longer way into the global history.

## From segments to pieces

When a segment is complete, its bytes are split into records. [Pieces] describes how the records are erasure coded,
how the segment root commits to them, and how each record becomes a piece.

> [!TIP]
> **From Subspace**
>
> The five kinds of segment items, the parent segment header at the start of each segment and archiving at confirmation
> depth come from Subspace. Abundance writes items with fixed-size integers instead of SCALE encoding and keeps the
> sizes of the block header and body apart.

> [!TIP]
> **With shards**
>
> Every shard archives its own history into segments numbered by its own [`LocalSegmentIndex`] and includes them in its
> own blocks. Only the beacon chain completes its first segment right after the genesis block. The segment roots of
> other shards reach the beacon chain through the shard hierarchy (see [Sharded history]).

[Sharded history]: ../Sharding/Sharded_history.md
