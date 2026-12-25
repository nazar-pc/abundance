# Segments

Archiving turns the confirmed blocks of a chain into a sequence of recorded history segments of a fixed size. On this
page, "segment" means a recorded history segment. This page describes when blocks are archived, how they are written
into a segment, how consecutive segments are linked, and which block includes a new segment. [Pieces] describes how a
segment becomes an archived history segment of pieces.

[Pieces]: Pieces.md

## Archiving confirmed blocks

The archiver of a node appends confirmed blocks to the archived history of their chain, in order of block number.
Importing block `n` confirms block `n - block_confirmation_depth`, and the archiver processes that confirmed block as
part of the import. So if it completes a segment, the segment is known before any block on top of block `n` is built or
verified. This matters because such a block must include the new segment (see [Including new segments in blocks]).

[Including new segments in blocks]: #including-new-segments-in-blocks

The genesis block is archived right away. On the beacon chain, it also completes the first segment (see
[The genesis segment]).

[The genesis segment]: ../Blocks/Genesis_and_bootstrap.md#the-genesis-segment

The archiver never undoes its work: blocks include the segment roots, and farms plot pieces derived from the segments.
This is safe because a confirmed block can't be replaced (see [Confirmation]).

[Confirmation]: ../Blocks/Confirmation.md

## Segment items

A recorded history segment holds 128 MiB of data ([`RecordedHistorySegment::SIZE`]). The size is the same for every
segment, so that the position of any piece can be computed from its index (see [Global history]). Blocks don't line up
with segments, so a block can start in one segment and continue in the next.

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

1. If the whole block fits into the open segment, write a block item.
2. Otherwise, fill the segment with a block start item, complete it and open the next one. Write the rest of the block
   there as a block continuation item. If the rest doesn't fit either, fill and complete that segment too, and continue
   in the next one.
3. After every item, if the space left is too small for a block item with at least one byte of a block, complete the
   segment.

Completing a segment fills the rest of it with zero bytes. Zero is also the kind of a padding item, so they read as
padding. Every segment except the first starts with a parent segment header item, which holds the header of the segment
completed before it.

As a result, a segment has at most one block continuation, right after the parent segment header, and at most one block
start, at its end.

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

The archiver also maps objects inside blocks, such as data in a transaction, to where they start in archived history:
the position of a piece in its segment and an offset in the record of that piece ([`GlobalObject`]). Once a super
segment gives the segment its global index, the position becomes a piece index. This is how users find data that they
stored with a transaction (see [Retrieval and storage]).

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
  segment header before it, and so on.
- **A segment can be decoded on its own.** The parent segment header tells a reader the index of the segment: one more
  than the parent's. Its last archived block gives the number of the first block that starts in the segment, and
  whether the segment begins with the continuation of a block. [`Reconstructor`] uses this to recover blocks from the
  pieces of consecutive segments, and checks that each segment follows the previous one.

[`Reconstructor`]: /rust-docs/ab_archiving/reconstructor/struct.Reconstructor.html

The last segment header and its last archived block are all the archiver needs to continue, for example after a restart.

## Including new segments in blocks

Every new segment is included in the body of a block of its chain. The body holds the local segment index of the first
new segment and the roots of all new segments in order ([`OwnSegments`]). The body root in the block header commits to
them.

[`OwnSegments`]: /rust-docs/ab_core_primitives/block/body/struct.OwnSegments.html

Take a segment whose last archived block is `n`. Block `n` is archived when block `n + block_confirmation_depth` is
imported, so the next block, `n + block_confirmation_depth + 1`, must include the segment. A large block can complete
several segments, which are then included together. Every node derives the same segments from its own archived history,
and a block must include exactly those, or none if there are none.

The genesis segment of the beacon chain is the exception. It is included in block 1. The beacon chain block that
includes new segments of the beacon chain also immediately adds their roots to a new super segment (see
[Global history]). Segments of other shards take a longer way into the global history.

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
