# Pieces

A complete recorded history segment is turned into an archived history segment of 256 pieces. Each piece holds one
record of 1 MiB and a header with the proofs that place the record in the global history. Pieces are what farms plot,
and what anyone can retrieve and check one at a time.

This page describes how the archiver turns the bytes of a recorded history segment into records, which roots it computes
over them, what a piece contains, and how a piece is verified. It assumes [Segments], [Hashing and Merkle trees] and
[Erasure coding].

[Segments]: Segments.md
[Hashing and Merkle trees]: ../Primitives/Hashing_and_Merkle_trees.md
[Erasure coding]: ../Primitives/Erasure_coding.md

> [!TIP]
> **From Subspace**
>
> Records, segment-level erasure coding and pieces come from Subspace. Subspace commits to records with KZG, which lets
> farmers prove parity chunks that were never committed to directly. Abundance uses BLAKE3 Merkle trees, so the
> archiver also erasure codes every record to commit to its parity chunks, and pieces carry logarithmic Merkle proofs
> that end in a super segment root.

## Records and chunks

A record is \\(2^{15} \\) chunks of 32 bytes, 1 MiB in total ([`Record`]). A chunk is the smallest unit that
consensus proves: a solution proves one chunk of one record.

[`Record`]: /rust-docs/ab_core_primitives/pieces/struct.Record.html

A recorded history segment holds 128 MiB, which is 128 records ([`RecordedHistorySegment::NUM_RAW_RECORDS`]). Once a
segment is complete, the archiver cuts its bytes into records in order. Record 0 holds the first MiB of the segment,
record 1 the second, and so on up to record 127. These are the source records.

[`RecordedHistorySegment::NUM_RAW_RECORDS`]: /rust-docs/ab_core_primitives/segments/struct.RecordedHistorySegment.html

## From a segment to roots

The archiver erasure codes a complete recorded history segment at two levels and computes a root at each level. In its
simple reference form, the archiver does the following for each of them:

1. Cut the recorded history segment into 128 source records, as above.
2. **Segment-level coding.** Extend the 128 source records with 128 parity records. The records are laid out source
   first: positions 0 to 127 hold the source records, and positions 128 to 255 hold the parity records.
3. **Record-level coding.** For each of the 256 records, source and parity alike, extend its \\(2^{15} \\) chunks
   with \\(2^{15} \\) parity chunks.
4. For each record, compute the **source chunks root**, the root of the tree over its \\(2^{15} \\) source chunks, and
   the **parity chunks root**, the root of the tree over its \\(2^{15} \\) parity chunks.
5. For each record, compute the **record root**, the root of the two-leaf tree over its source chunks root and its
   parity chunks root.
6. Compute the **segment root**, the root of the tree over the 256 record roots, in order of their positions.
7. Keep the parity chunks root of each record for the piece headers, and drop the parity chunks themselves.

The segment root goes into the segment header (see [Segments]). [Erasure coding] describes the code that both levels
use.

It helps to picture the chunks of a segment as the leaves of the tree under its segment root. The top level of the tree
separates the 128 source records from the 128 parity records. In every record, the record root separates its
\\(2^{15} \\) source chunks from its \\(2^{15} \\) parity chunks. That gives four groups of chunks:

```d2
...@src/prelude

segment: "256 records × 2¹⁶ chunks" {
  grid-columns: 4
  grid-gap: 0
  style.stroke-width: 0
  style.fill: transparent

  source_source: "128 source records,\n2¹⁵ source chunks\n(in pieces)"
  source_parity: "128 source records,\n2¹⁵ parity chunks\n(root only)" {style.stroke-dash: 4}
  parity_source: "128 parity records,\n2¹⁵ source chunks\n(in pieces)"
  parity_parity: "128 parity records,\n2¹⁵ parity chunks\n(root only)" {style.stroke-dash: 4}
}
```

The archiver starts with the source chunks of the source records, the bytes of the recorded history segment.
Segment-level coding adds the parity records, and record-level coding adds the parity chunks of every record. The
segment root commits to all \\(2^{24} \\) chunks. Pieces carry the source chunks of all 256 records, and the root of
the parity chunks of each record.

The two levels serve different purposes:

- **Segment-level coding** protects history against loss. Any 128 of the 256 pieces of an archived history segment
  recover all of them (see [Retrieval and storage]).
- **Record-level coding** serves plotting and proving. S-buckets are 16-bit, so an extended record has one chunk for
  each of the \\(2^{16} \\) s-buckets. A solution may prove any of them, parity chunks included.

[Retrieval and storage]: Retrieval_and_storage.md

The archiver does record-level coding only so that the record root commits to the parity chunks, which solutions can
prove. It keeps nothing but their root, and pieces carry it as described below. Farmers redo the same coding when they
plot a record (see [Plotting]).

[Plotting]: ../Farming/Plotting.md

All these trees use the same key. So the segment root is also the root of one tree over all \\(2^{24} \\) chunks of
the segment, and proofs compose across the levels (see [Composability]).

[Composability]: ../Primitives/Hashing_and_Merkle_trees.md#composability

## What a piece contains

A piece is a header followed by a record ([`Piece`], [`PieceHeader`]). The record of the piece at position `i` of a
segment is record `i` of that segment. So the first 128 pieces hold the bytes of the recorded history segment as they
are, and reading history needs no decoding while those pieces are available.

The piece header proves two things: that the record is part of its segment, and that the segment is part of its super
segment. For the first, it carries the parity chunks root of the record and the proof of the record root in the
segment. For the second, it carries the segment root, the shard index and local segment index of the segment, and the
proof of the segment in its super segment. The exact layout is in the rustdoc of [`PieceHeader`].

[`Piece`]: /rust-docs/ab_core_primitives/pieces/struct.Piece.html
[`PieceHeader`]: /rust-docs/ab_core_primitives/pieces/struct.PieceHeader.html

The piece header takes less than 0.1% of the piece. Every field has a fixed size, so a piece is a fixed number of
bytes with no lengths or encoding inside. Any sequence of bytes of that size reads as a piece. Whether it is a correct
piece is decided only by checking its proofs.

The record proof always has 8 nodes, one per level of the tree over 256 record roots. The segment proof is a proof in
an unbalanced tree, so its length depends on the super segment. The field has room for the proof in the largest super
segment, of \\(2^{20} - 1 \\) segments ([`SuperSegmentRoot::MAX_SEGMENTS`]). A shorter proof is followed by zero
nodes, as described in [Fixed-size proofs].

[`SuperSegmentRoot::MAX_SEGMENTS`]: /rust-docs/ab_core_primitives/segments/struct.SuperSegmentRoot.html
[Fixed-size proofs]: ../Primitives/Hashing_and_Merkle_trees.md#fixed-size-proofs

The parity chunks root could be recomputed from the record, by erasure coding it again. Carrying it in the piece header
lets a verifier check a piece by hashing its record, without running erasure coding. The source chunks root is not
carried, because hashing the record is part of checking it anyway.

### When a piece is complete

The segment proof depends on the other segments in the same super segment. That super segment is created by the beacon
chain block that includes the segment, and this block is built only after the segment is complete (see [Segments] and
[Global history]). So when a segment is complete, everything in its pieces except the segment proof is known. At that
point archiving yields only the segment header.

[Global history]: Global_history.md

A piece is complete once the super segment containing its segment exists. From then on, the pieces of the segment can be
derived from its blocks with all piece header fields filled in ([`SegmentDeriver`]). This repeats the archiving of that
one segment, starting from its parent segment header. Archiving is deterministic, so the records and roots are the same
as the ones the archiver committed to.

[`SegmentDeriver`]: /rust-docs/ab_archiving/archiver/struct.SegmentDeriver.html

The genesis segment is the simplest case. Its super segment contains only that segment, so the segment proof in its
pieces is empty and the field holds only zeros.

<!-- TODO: describe when pieces of non-beacon shards are derived once shard block production exists -->

## Verifying a piece

A piece is verified as the piece at a given piece index ([`InnerPiece::is_valid()`]). The verifier knows the index,
because it asked for that piece or selected it for plotting. It also needs the header of the super segment that
contains the segment of the piece. Nodes keep all super segment headers, and their roots are in beacon chain headers
(see [Global history]).

[`InnerPiece::is_valid()`]: /rust-docs/ab_core_primitives/pieces/struct.InnerPiece.html#method.is_valid

The checks form a chain from the record up to the super segment root:

```d2
...@src/prelude

direction: down

piece: Piece {
  shard_index: "Shard index"
  local_segment_index: "Local segment index"
  parity_chunks_root: "Parity chunks root"

  record: "Record"
}

piece_index: "Piece index"

source_root: "Source chunks root"
record_root: "Record root"
segment_root: "Segment root (as in the block header)"
leaf: "Super segment leaf"
super_segment_root: "Super segment root (beacon chain header)"

piece.record -> source_root: "tree root"
source_root -> record_root
piece.parity_chunks_root -> record_root
record_root -> segment_root: "record proof"
segment_root -> leaf
piece.shard_index -> leaf
piece.local_segment_index -> leaf
piece_index -> leaf: "position in the\nsuper segment"
leaf -> super_segment_root: "segment proof"
```

Step by step:

1. Split the piece index into the global segment index and the position in the segment. An archived history segment has
   256 pieces, so the segment index is the piece index divided by 256, and the position is the remainder.
2. Find the position of the segment in the super segment from its segment index and the super segment header. If the
   super segment doesn't contain the segment, the piece is invalid.
3. Compute the source chunks root from the record.
4. Compute the record root from the source chunks root and the parity chunks root in the piece header.
5. Check the record proof of the record root at its position in the segment against the segment root in the piece
   header.
6. Check the segment proof of the segment root against the super segment root, at the position of the segment in the
   super segment. The super segment leaf is built from the segment root, the shard index and the local segment index
   in the piece header, and the position of the segment. [Global history] describes the leaf and the tree.

The piece is valid if both proofs check out. The cost is one tree over the \\(2^{15} \\) chunks of the record, plus
about one hash per proof node.

A solution relies on the same chain, one level deeper. It carries a single chunk with its proof in the record, 16 nodes
in the tree over all \\(2^{16} \\) chunks of the extended record. Instead of the record, it carries the record root.
It also carries the same record proof, segment root and segment proof as a piece (see [Proving]). So every chunk of a
plot can be checked against a super segment root: chunk to record, record to segment, segment to super segment.

[Proving]: ../Farming/Proving.md

### Piece indices that are not carried

A piece doesn't carry its piece index, its segment index, its position in the segment, the index of its super segment or
the position of its segment in that super segment. All of them follow from the piece index that the verifier already
knows and from the super segment headers that the verifier has access to. A field that can be derived would have to be
checked against the derivation anyway. Leaving it out removes a check that every verifier would have to remember and a
value that the sender could get wrong. The positions enter the proof checks, so a piece is accepted only as the piece at
its own index.

The shard index and local segment index are carried because they can't be derived from the piece index. On a single
chain, the shard index is always 0, the beacon chain, and the local segment index equals the global segment index.

> [!TIP]
> **With shards**
>
> Every shard turns its segments into pieces in the same format. The shard index and local
> segment index in the piece header identify a segment within its own shard, and the piece index is global, assigned
> through super segments (see [Sharded history]).

[Sharded history]: ../Sharding/Sharded_history.md
