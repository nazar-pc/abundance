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

Confirmed blocks are appended to recorded history segments of a fixed size ([Segments]). Each recorded history segment
is split into records, and erasure coding adds as many parity records. Each record, together with its proofs, becomes a
piece of the archived history segment ([Pieces]). A segment root commits to all records of the segment. "Segment" alone
refers to both the recorded and the archived history segment, which share an index, a header and a root.

[Segments]: Archival_history/Segments.md
[Pieces]: Archival_history/Pieces.md

Segment roots enter the global history through super segments ([Global history]). A beacon chain block creates a super
segment from the roots of newly confirmed segments, which gives each of these segments and their pieces a place in the
global history.

[Global history]: Archival_history/Global_history.md

Super segments also make history cheap to verify. A super segment header takes less than 100 bytes, and its root commits
to every segment in the super segment, each with 128 MiB of recorded history. With the super segment headers alone, any
piece of the history can be checked. There is one super segment header per super segment, so even light clients can
store all of them while the global history grows to a planetary scale.

Nodes and farmers don't keep all of history. [Retrieval and storage] describes who stores which parts and how any piece
is found and checked.

[Retrieval and storage]: Archival_history/Retrieval_and_storage.md

> [!TIP]
> **With shards**
>
> Every shard archives its own blocks into segments of its own. The segment roots of all shards end up in super
> segments, so all shards share one global history (see [Sharded history]).

[Sharded history]: Sharding/Sharded_history.md
