# Retrieval and storage

Archived history only grows, and nobody has to keep all of it. Nodes keep the segment headers and super segment headers
that describe history, and the recent blocks they still need. Farmers keep history itself, encoded in their plots. Any
piece can be found by its piece index. Anyone who has the super segment headers can check it, so whoever provides a
piece doesn't have to be trusted.

This page describes who stores what, how a piece is checked, and how missing pieces and blocks are recovered. It
assumes [Pieces] and [Global history].

[Pieces]: Pieces.md
[Global history]: Global_history.md

## Who stores what

### Nodes

A node keeps every segment header of each chain it follows and every super segment header of the beacon chain. Each of
these headers takes less than 100 bytes, while a recorded history segment holds 128 MiB. Solutions and pieces are
checked against super segment roots, and the archiver continues from the last segment header (see [Segments]).

[Segments]: Segments.md

Of the blocks themselves, a node keeps only recent ones:

- The blocks that consensus rules look back to, for example the block headers of the last `retarget_interval` blocks.
- The blocks from the end of the last complete segment on. The archiver needs them to continue the segment that isn't
  complete yet, for example after a restart.
- The blocks of a few recent complete segments. The pieces of a segment are complete only once a super segment
  contains it (see [Pieces]). A node derives the pieces of these segments from their blocks. Right after a segment is
  archived, nodes are the only source of its pieces.

Older blocks are dropped. So apart from segment headers and super segment headers, the storage a node needs doesn't grow
with history. How many recent segments a node keeps blocks for is a setting of the node (`retained_segments` in
[`ClientDatabaseOptions`]), not a consensus rule.

[`ClientDatabaseOptions`]: /rust-docs/ab_client_database/struct.ClientDatabaseOptions.html

### Farmers

A farm keeps history in its plots. Each sector is filled with pieces that its sector ID selects pseudorandomly from the
whole history, part of them from recent history (see [Plotting]). Sectors are replotted on the [replot schedule]. Each
time, the sector selects its pieces from the history of that time.

[Plotting]: ../Farming/Plotting.md
[replot schedule]: ../Farming/Replot_schedule.md

A plot doesn't store pieces as they are. To recover one, the farm has to generate the Proof-of-Space proofs of its
record again, unmask the chunks and decode them (see [Recovering a piece]). This costs far more than reading a stored
piece. So a farmer can also keep a piece cache: pieces stored as they are, small compared to its plots. That is what
makes serving pieces to others sustainable, so that farmers have no reason to modify their software to stop serving
them.

[Recovering a piece]: ../Farming/Plotting.md#recovering-a-piece

A farmer caches the pieces whose piece indices are closest to its network identity, by XOR distance. After a new super
segment, it adds the new pieces that belong in its cache. Its node provides those of the shards it follows, and the DSN
all others. Pieces need time to spread this way, so farmers wait before they replot (see [replot schedule]).

<!-- TODO: describe how farmers find each other's pieces once networking is decided -->

## The Distributed Storage Network

The plots and piece caches of all farms form the Distributed Storage Network (DSN). Nodes contribute the pieces of the
newest segments.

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

A piece is requested by its piece index, a position in the global history. Whoever receives it checks it against super
segment headers, which a farmer gets from its node. A piece that passes is the piece at the requested index, not some
other valid piece of history (see [Verifying a piece]).

[Verifying a piece]: Pieces.md#verifying-a-piece

A farmer checks every piece it receives from other farms. It doesn't check pieces from its own node, which it trusts by
design (see [The farmer and its node]). A piece that fails the checks is discarded.

[The farmer and its node]: ../Farming.md#the-farmer-and-its-node

## Recovering a missing piece

A piece that no one provides is recovered from other pieces of its segment. Any 128 of the 256 pieces of an archived
history segment recover all of them, in any mix of source and parity pieces. In its simple reference form, recovery
takes these steps:

1. Obtain pieces of the same segment until 128 are present. Check each of them.
2. Recover the records of all 256 pieces from the records of these 128 pieces.
3. For each recovered record, extend its chunks with parity chunks. Compute its parity chunks root, then its record
   root. For pieces that were present, take both from the piece.
4. Build the tree over the 256 record roots. The record proof of each piece is the proof of its record root in this
   tree.
5. Copy the shard index, local segment index, segment root and segment proof from any of the 128 pieces. They are the
   same in every piece of a segment.

The checks in step 1 matter, because erasure coding can't tell a wrong record from a correct one (see
[What the code does not do]). With correct inputs, the result is exactly what the archiver computed.

[What the code does not do]: ../Primitives/Erasure_coding.md#what-the-code-does-not-do

[`PiecesReconstructor`] implements these steps. Farmers use it when a piece they need for plotting can't be obtained.

[`PiecesReconstructor`]: /rust-docs/ab_archiving/piece_reconstructor/struct.PiecesReconstructor.html

## Recovering blocks

Archived history also gives back the blocks. Confirmed blocks are copied into segments unchanged (see [Segments]), and
the source records of a segment are the bytes of its recorded history segment. To recover the blocks of a segment:

1. Obtain any 128 pieces of the segment and check them. If they aren't the 128 source pieces, recover the records of the
   missing source pieces with erasure coding.
2. Read the segment items in order. In every segment except the first, the parent segment header at its start gives the
   index of the segment and the number of the first block that starts in it.
3. Complete a block that continues past the end of the segment with the block continuations at the start of the
   following segments.

Segments are processed in consecutive order, and processing can start at any segment. A block that started before the
first processed segment is skipped. [`Reconstructor`] implements these steps.

[`Reconstructor`]: /rust-docs/ab_archiving/reconstructor/struct.Reconstructor.html

Anyone can recover blocks this way, including old blocks that no node keeps anymore.

<!-- TODO: describe how nodes use recovered blocks once sync is decided -->

> [!TIP]
> **With shards**
>
> A node keeps the segment headers and recent blocks of each shard it follows, and the super segment headers of the
> beacon chain. The pieces of all shards are found and checked in the same way.

<!-- TODO: describe providing pieces of intermediate and leaf shards once shard block production exists -->
