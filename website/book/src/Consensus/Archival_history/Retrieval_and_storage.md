# Retrieval and storage

Archived history only grows, and nobody has to keep all of it. Nodes keep the segment headers and super segment headers
that describe history, and the recent blocks they still need. Farmers keep history itself, encoded in their plots. Any
piece can be found by its piece index. Anyone who has the super segment headers can check it, so whoever provides a
piece doesn't have to be trusted.

This page describes who stores what, how a piece is checked, and how missing pieces and blocks are recovered. It
assumes [Pieces] and [Global history].

[Pieces]: Pieces.md
[Global history]: Global_history.md

> [!TIP]
> **From Subspace**
>
> In Subspace, history is also kept in the plots and piece caches of farmers, and nodes keep all segment headers.
> Abundance checks pieces with Merkle proofs against super segment roots instead of KZG proofs against segment
> commitments. Recovering a piece therefore recomputes Merkle roots and proofs.

## Who stores what

| Role   | Keeps                                 | Needed for                                                         |
|--------|---------------------------------------|--------------------------------------------------------------------|
| Node   | All segment and super segment headers | Verifying blocks, solutions and pieces; continuing archiving       |
| Node   | Recent blocks                         | Consensus rules; archiving; deriving pieces of the newest segments |
| Farmer | Plots                                 | Farming; the long-term copy of history                             |
| Farmer | Piece cache                           | Providing pieces without recovering them from plots                |

### Nodes

A node keeps every segment header of each chain it follows and every super segment header of the beacon chain. Each of
these headers takes less than 100 bytes, while a recorded history segment holds 128 MiB. Nodes use them all the time.
Solutions and pieces are checked against super segment roots. Block verification takes the history size from super
segment headers. The archiver continues from the last segment header (see [Segments]).

[Segments]: Segments.md

Of the blocks themselves, a node keeps only recent ones:

- The blocks that consensus rules look back to, for example the block headers of the last `retarget_interval` blocks.
- The blocks from the end of the last complete segment on. The archiver needs them to continue the segment that isn't
  complete yet, for example after a restart.
- The blocks of a few recent complete segments. The pieces of a segment are complete only once a super segment
  contains it (see [Pieces]). A node derives the pieces of these segments from their blocks. Right after a segment is
  archived, nodes are the only source of its pieces.

Older blocks are dropped. So apart from segment headers and super segment headers, the storage a node needs doesn't
grow with history. It has an upper bound that follows from protocol parameters and the node's settings. How many recent
segments a node keeps blocks for is such a setting (`retained_segments` in [`ClientDatabaseOptions`]), not a consensus
rule. The bound is what lets a node use a fixed amount of disk space: all of it is allocated upfront and doesn't grow
while the node runs.

[`ClientDatabaseOptions`]: /rust-docs/ab_client_database/struct.ClientDatabaseOptions.html

### Farmers

A farm keeps history in its plots. Each sector is filled with pieces that its sector ID selects pseudorandomly from the
whole history, part of them from recent history (see [Plotting]). Sectors are replotted on the [replot schedule]. Each
time, the sector selects its pieces from the history of that time.

[Plotting]: ../Farming/Plotting.md
[replot schedule]: ../Farming/Replot_schedule.md

A plot doesn't store pieces as they are. For each record, it keeps half of the chunks of the extended record, masked
with hashes of [Proof-of-Space] proofs. It also keeps the piece header of each piece. To recover a piece, the farm
generates the Proof-of-Space proofs of the record again and unmasks the chunks. Then it recovers the source chunks with
erasure coding (see [Erasure coding]). This costs far more than reading a stored piece.

[Proof-of-Space]: ../Primitives/Proof_of_Space.md
[Erasure coding]: ../Primitives/Erasure_coding.md

A farmer can therefore also keep a piece cache: pieces stored as they are, not encoded. The cache is small compared to
plots, and serving a piece from it costs no more than reading it from disk. That is what makes serving pieces to
others sustainable for farmers, so that they have no reason to modify their software to stop serving them.

Which pieces a farmer caches follows from its network identity: it keeps the pieces whose piece indices are closest to
it, by XOR distance. When its node reports a new super segment, the farmer gets the pieces of the new segments that its
cache should hold from its node. With shards, a node only has the segments of the shards it follows. The farmer
retrieves every other piece its cache should hold once from the DSN. Pieces need time to spread this way, which is why
farmers start replotting with a delay after new history appears.

<!-- TODO: describe how farmers find each other's pieces once networking is decided -->

## The Distributed Storage Network

The plots and piece caches of all farms form the Distributed Storage Network (DSN). Nodes contribute the pieces of the
newest segments. Beyond those segments, history exists only in plots and piece caches, because nodes drop old blocks.

The DSN is also what makes data stored in history retrievable. Users store data with ordinary transactions, and
object mappings tell where each object starts in archived history (see [Segments]). Anyone can then retrieve the pieces
that contain it from the DSN and check them like any other piece.

Plotting is what keeps history available. A new sector needs pieces from anywhere in history, and every farm plots
sectors again and again. So each piece ends up in many plots. The expected number of copies grows with the space plotted
across the network relative to the size of history. A farm that plots a sector gets the pieces it needs from piece
caches and plots, its own or those of other farms. Pieces of the newest segments also come from nodes. A piece that
nobody provides is recovered as described below.

<!-- TODO: describe the minimum replication factor once it is part of the protocol: a protocol-wide safety parameter for
     the survival of history on top of erasure coding of pieces. Any upload lowers the replication factor, so it is one
     of the parameters that define the storage cost of new data, and it can never go below 1 -->

<!-- TODO: describe how pieces are requested and served once networking and sync are decided -->

## Checking a piece

A piece is requested by its piece index, a position in the global history. To check it, the receiver needs the header
of the super segment that contains its segment. Nodes keep all super segment headers, and a farmer gets them from its
node. [Pieces] describes the checks. The proofs are checked at the positions that follow from the requested piece
index, so a piece that passes is the piece at that index, not some other valid piece of history.

A farmer checks every piece it receives from other farms. It doesn't check pieces from its own node, which it trusts by
design (see [Overview]). A piece that fails the checks is discarded.

[Overview]: ../Overview.md

## Recovering a missing piece

A piece that no one provides is recovered from other pieces of its segment. Any 128 of the 256 pieces of an archived
history segment recover all of them, in any mix of source and parity pieces (see [Erasure coding]). In its simple
reference form, recovery takes these steps:

1. Obtain pieces of the same segment until 128 are present. Check each of them.
2. Recover the records of all 256 pieces from the records of these 128 pieces.
3. For each recovered record, extend its chunks with parity chunks. Compute its parity chunks root, then its record
   root. For pieces that were present, take both from the piece.
4. Build the tree over the 256 record roots. The record proof of each piece is the proof of its record root in this
   tree.
5. Copy the shard index, local segment index, segment root and segment proof from any of the 128 pieces. They are the
   same in every piece of a segment.

The checks in step 1 matter. Erasure coding can't tell a wrong record from a correct one (see
[What the code does not do]). With correct inputs, erasure coding and the roots are deterministic. So the recovered
pieces are the pieces of the segment as the archiver defined them, and the tree in step 4 has the segment root as its
root.

[What the code does not do]: ../Primitives/Erasure_coding.md#what-the-code-does-not-do

[`PiecesReconstructor`] implements these steps. Farmers use it when a piece they need for plotting can't be obtained.

[`PiecesReconstructor`]: /rust-docs/ab_archiving/piece_reconstructor/struct.PiecesReconstructor.html

## Recovering blocks

Archived history also gives back the blocks. Confirmed blocks are copied into segments unchanged (see [Segments]), and
the source records of a segment are the bytes of its recorded history segment. To recover the blocks of a segment:

1. Obtain any 128 pieces of the segment and check them.
2. Recover the 128 source records. If all source pieces are present, there is nothing to decode. Parity records are
   only inputs here.
3. Read the segment items in order. In every segment except the first, the parent segment header at its start gives
   the index of the segment and the number of the first block that starts in it.
4. Complete a block that continues past the end of the segment with the block continuations at the start of the
   following segments.

Segments are processed in consecutive order, and processing can start at any segment. A block that started before the
first processed segment is skipped. [`Reconstructor`] implements these steps.

[`Reconstructor`]: /rust-docs/ab_archiving/reconstructor/struct.Reconstructor.html

The pieces were checked against super segment roots, and the segment root commits to every byte of the segment. So the
recovered blocks are the confirmed blocks that the archiver archived. Anyone can recover blocks this way, including
old blocks that no node keeps anymore.

<!-- TODO: describe how nodes use recovered blocks once sync is decided -->

> [!TIP]
> **With shards**
>
> Every shard archives its own segments. A node keeps the segment headers and recent blocks of each shard it follows,
> and the super segment headers of the beacon chain. Pieces of all shards share the global piece index and are checked
> against the same super segment headers. So a piece is found and checked the same way whichever shard archived it
> (see [Sharded history]).

[Sharded history]: ../Sharding/Sharded_history.md

<!-- TODO: describe providing pieces of intermediate and leaf shards once shard block production exists -->
