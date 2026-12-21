# Archival history

A farm wins blocks by proving that it stores pieces of the blockchain's own history. Such a proof only means something
if everyone agrees on what that history is, down to the byte, and on how any part of it is found and checked. Archival
history is that agreed form of the chain. It has three properties:

- **Canonical.** Only confirmed blocks are archived, with the genesis block as the only exception, archived right away.
  All chains that can still be extended contain the same genesis block and the same confirmed blocks. So there is a
  single archived history, and it is append-only.
- **Deterministic.** Archiving depends only on the blocks. Every node cuts the same blocks into the same segments and
  computes the same roots. Blocks include these roots, and a block that includes different ones is invalid.
- **Piece-addressable.** History is cut into pieces of equal size. Each piece has an index in the global history and
  proofs against a super segment root. Plotting selects pieces by their index. Anyone with the super segment headers
  can check a single piece without the rest of history.

This chapter describes how blocks become such history:

```d2
...@src/prelude

direction: right

blocks: "Confirmed\nblocks" {
  grid-columns: 1
  b1: "Block n"
  b2: "Block n + 1"
  b3: "…"
}
recorded: "Recorded\nhistory segment" {
  grid-columns: 1
  source: "128 source\nrecords"
}
archived: "Archived\nhistory segment" {
  grid-columns: 1
  source: "128 source\npieces"
  parity: "128 parity\npieces"
}

blocks -> recorded: "archive"
recorded -> archived: "erasure code"
```

Confirmed blocks are appended to recorded history segments of a fixed size. Each recorded history segment is split into
records, and erasure coding adds as many parity records. Each record, together with its proofs, becomes a piece of the
archived history segment. A segment root commits to all records of the segment.

Segment roots enter the global history through super segments. A beacon chain block creates a super segment from the
roots of newly confirmed segments, which gives each of these segments and their pieces a place in the global history.

Super segments also make history cheap to verify. A super segment header takes less than 100 bytes, and its root commits
to every segment in the super segment, each with 128 MiB of recorded history. With the super segment headers alone, any
piece of the history can be checked. There is one super segment header per super segment, so even light clients can
store all of them while the global history grows to a planetary scale.

## Terms

The pages of this chapter use these terms:

- **Block:** a header and a body. Once a block is confirmed, its header and body are copied into recorded history
  segments unchanged ([Segments]).
- **Recorded history segment:** 128 MiB of the append-only log of confirmed blocks. It holds consecutive blocks, and a
  block can continue from one segment into the next ([`RecordedHistorySegment`], [Segments]).
- **Archived history segment:** the 256 pieces made from a recorded history segment, each a record with its proofs
  ([`ArchivedHistorySegment`], [Pieces]). With the proofs, it takes more than 256 MiB.
- **Segment:** a recorded history segment and the archived history segment made from it share their index, header and
  root. "Segment" alone refers to both where the difference doesn't matter.
- **Record:** 1 MiB of data. A recorded history segment consists of 128 source records, and erasure coding adds 128
  parity records ([Pieces]).
- **Chunk:** 32 bytes, the size of a hash. A record has \\(2^{15} \\) chunks. Plotting extends each record with as
  many parity chunks, and a solution proves one chunk of the extended record ([Pieces]).
- **Piece:** a record together with a header that carries its proofs. Each archived history segment contains 256
  pieces. Pieces are what farms plot ([Pieces]).
- **Segment root:** the root of a Merkle tree over the 256 records of a segment. It is in the segment header, and a
  block includes it in its body ([Pieces], [Segments]).
- **Super segment:** a tree over the segment roots that one beacon chain block adds to the global history. Its root is
  in the header of that block. Super segments give every segment a global index ([Global history]).
- **History size:** the number of segments in the global history at some point of the chain. A sector's pieces are
  selected from history of a given size, and the [replot schedule] is measured in it ([Global history]).

[`RecordedHistorySegment`]: /rust-docs/ab_core_primitives/segments/struct.RecordedHistorySegment.html
[`ArchivedHistorySegment`]: /rust-docs/ab_core_primitives/segments/struct.ArchivedHistorySegment.html
[Segments]: Archival_history/Segments.md
[Pieces]: Archival_history/Pieces.md
[Global history]: Archival_history/Global_history.md
[replot schedule]: Farming/Replot_schedule.md

Nodes and farmers don't keep all of history. [Retrieval and storage] describes who stores which parts and how any piece
is found and checked.

[Retrieval and storage]: Archival_history/Retrieval_and_storage.md

> [!TIP]
> **From Subspace**
>
> Archived history, its segments and its pieces come from Subspace. Abundance commits to them with BLAKE3 Merkle trees
> instead of KZG, and adds super segments to order the history of all shards in one global history.

> [!TIP]
> **With shards**
>
> Every shard archives its own blocks into segments of its own. The segment roots of all shards end up in super
> segments, so all shards share one global history. Segments of intermediate and leaf shards are added to a super
> segment only once the beacon chain has confirmed them (see [Sharded history]).

[Sharded history]: Sharding/Sharded_history.md
