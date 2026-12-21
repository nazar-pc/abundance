# Plotting

Plotting turns pieces of archived history into a sector. Each record of a sector is masked with [Proof-of-Space]
proofs that are unique to the sector and to the record's position in it. The result is a replica of history that only
its farm holds, and that can't be produced again quickly. A plot is divided into sectors, and auditing and proving work
on one sector at a time (see [Auditing] and [Proving]).

This page assumes [Farm commitments], [Pieces], [Erasure coding] and [Proof-of-Space].

[Proof-of-Space]: ../Primitives/Proof_of_Space.md
[Auditing]: Auditing.md
[Proving]: Proving.md
[Farm commitments]: Farm_commitments.md
[Pieces]: ../Archival_history/Pieces.md
[Erasure coding]: ../Primitives/Erasure_coding.md

> [!TIP]
> **From Subspace**
>
> Sectors, s-buckets, piece selection from the sector ID with a share of recent history, and masking with Proof-of-Space
> come from Subspace. Abundance puts the farm commitments root into the sector ID to bind sectors to the farm's one-time
> seal keys. It keeps exactly \\(2^{15} \\) masked chunks per record instead of adding unmasked ones, and replaces
> random sector expiration with the [replot schedule].

[replot schedule]: Replot_schedule.md

## Sector identity

A sector is identified by two values of its own and one of its farm:

- **Sector index** ([`SectorIndex`]): a 16-bit number that tells the sectors of a farm apart. So a farm has at most
  \\(2^{16} \\) sectors.
- **History size** ([`HistorySize`]): the size of global history that the sector's pieces are selected from. It must be
  a history size that the [replot schedule] allows for the sector index.
- **Farm commitments root**: the root that commits to the farm's shard membership commitments and seal keys (see
  [Farm commitments]).

[`SectorIndex`]: /rust-docs/ab_core_primitives/sectors/struct.SectorIndex.html
[`HistorySize`]: /rust-docs/ab_core_primitives/segments/struct.HistorySize.html

The sector ID ([`SectorId`]) is a BLAKE3 keyed hash of them, with the fixed key `hash("sector-id")`:

`sector_id = keyed_hash(sector_id_key, sector_index ‖ history_size ‖ farm_commitments_root)`

The sector index takes 2 bytes and the history size 8 bytes, both little-endian, and the farm commitments root 32
bytes. The 42 bytes fit into one BLAKE3 block, so the hash costs a single compression.

[`SectorId`]: /rust-docs/ab_core_primitives/sectors/struct.SectorId.html

Everything about a sector follows from its sector ID: which pieces it holds, the Proof-of-Space seed of each record,
and the challenge the sector is audited with in each slot. Each input has a reason to be there:

- The sector index gives every sector of a farm a different ID.
- The history size makes each replot of a sector index a different sector, with other pieces and other seeds.
- The farm commitments root binds the sector to the farm's seal keys and shard membership commitments. Verifiers
  rebuild the root from the solution and the seal of the block, so a seal made with keys of another farm gives a
  different sector ID, and the solution fails. Seal keys depend on the genesis root, so the same root also binds the
  plot to one chain, and nothing can be plotted before the genesis block exists (see [Farm commitments]).

## Piece selection

A sector has room for `max_pieces_in_sector` pieces, currently 1000, at piece offsets 0, 1, 2 and so on. A farm may
plot fewer pieces per sector, but the piece at each offset is the same either way. A solution is rejected if its piece
offset is not below `max_pieces_in_sector`.

<!-- TODO: say where max_pieces_in_sector comes from once it is part of chain state -->

The piece at each offset is derived from the sector ID ([`SectorId::derive_piece_index()`]). `input_hash` is the BLAKE3
hash of the sector ID followed by the piece offset (2 bytes, little-endian), read as a 256-bit little-endian integer.
Most offsets select a piece uniformly from the whole history of the sector, with `history_size_in_pieces` being
`history_size` · 256:

`piece_index = input_hash mod history_size_in_pieces`

[`SectorId::derive_piece_index()`]: /rust-docs/ab_core_primitives/sectors/struct.SectorId.html#method.derive_piece_index

With uniform selection alone, a new segment would get the same small share of each sector as any old segment, and only
in sectors plotted after it was archived. The replot schedule replots fewer sectors per new segment as history grows, so
new history would stay in few plots for a long time. So a fifth of every sector comes from recent history instead: the
newest `recent_segments` segments (currently 5) of the sector's history, `recent_segments_in_pieces` pieces. Each new
segment then ends up in many plots soon after it is archived.

`piece_index = history_size_in_pieces - recent_segments_in_pieces + (input_hash mod recent_segments_in_pieces)`

Recent history is used for odd piece offsets below twice `recent_history_fraction` of `max_pieces_in_sector`. With
`recent_history_fraction` currently 1/5, that is offsets 1, 3, 5 up to 399, so 200 of 1000 pieces. They are at the front
of the sector, so that the rule doesn't depend on how many pieces a farm plots per sector. The rule applies only once
the sector's history size is larger than `recent_segments` divided by `recent_history_fraction`, currently 25 segments.
Below that, uniform selection already gives the newest segments at least that share.

<!-- TODO: update if recent_segments starts counting super segments or comes from chain state -->

The derivation can select the same piece for more than one offset. Each copy is then encoded with the seed of its own
offset, like any other record.

[Retrieval and storage] describes where a farm obtains the pieces of a sector and how it checks them. Every sector needs
pieces of the newest segments of its history, so a sector can only be plotted once those pieces are available.

[Retrieval and storage]: ../Archival_history/Retrieval_and_storage.md

## Encoding a sector step by step

In its simple reference form, plotting a sector takes these steps. Given the farm commitments root of the farm, a sector
index, a history size the replot schedule allows for it, and the number of pieces to plot:

1. Compute the sector ID.
2. For every piece offset, derive the piece index, obtain the piece and check it.
3. For every piece offset, encode the record of its piece:
    1. Extend the \\(2^{15} \\) chunks of the record to \\(2^{16} \\) chunks with erasure coding, source chunks
       first. The position of each chunk in the extended record is its s-bucket (see [Erasure coding]).
    2. Compute the Proof-of-Space seed of the record: the BLAKE3 hash of the sector ID followed by the piece offset
       ([`SectorId::derive_evaluation_seed()`]). This is the same hash that selects the piece.
    3. Create the proofs for the seed. There are \\(2^{15} \\) of them, each for a different s-bucket (see
       [Which proofs are used]).
    4. Go through the s-buckets in increasing order. For each s-bucket with a proof, the encoded chunk is the chunk at
       that s-bucket XOR the BLAKE3 hash of the proof. Drop the chunks of s-buckets without a proof.
    5. Record which s-buckets have a proof, in a bitfield of \\(2^{16} \\) bits.
    6. Keep the piece header and a checksum of the piece.
4. Write the sector: the bitfields of all records, then the encoded chunks grouped by s-bucket, then the piece headers
   with their checksums, and a checksum over all of it.
5. Keep the sector metadata: the sector index, the history size and the number of encoded chunks in each s-bucket.

[`SectorId::derive_evaluation_seed()`]: /rust-docs/ab_core_primitives/sectors/struct.SectorId.html
[Which proofs are used]: ../Primitives/Proof_of_Space.md#which-proofs-are-used

So a record keeps half of its extended record. Which half depends on the seed, so it differs from record to record. Any
half recovers the whole record, parity chunks included. Very rarely, a record has too few proof candidates. Then some
s-buckets get the placeholder proof, which counts as a proof here (see [Which proofs are used]).

XOR is its own inverse, so a solution can carry the plain chunk, and a verifier recomputes the encoded chunk from it and
the proof (see [Proving]).

The piece header is kept for two reasons. Proving copies its segment root, record proof and segment proof into the
solution (see [Proving]). Recovering a piece has to return the whole piece, header included. The checksum lets
recovery detect a piece that was corrupted on disk.

Only part of this is consensus. Verifiers derive the sector ID, the piece index and the seed themselves, and recompute
the encoded chunk from the plain chunk and the proof. Everything else is the farm's own business: the layout on disk,
the bitfields, the metadata, the checksums and which of the valid proofs mask which chunks. Only the farm that created a
sector ever reads it.

## Sector layout

The farm writes the encoded chunks of a sector grouped by s-bucket, not by record. All chunks at s-bucket 0 come first,
those of all records that have one there, in the order of piece offsets. Then come the chunks at s-bucket 1, and so on.
For a sector of four records it looks like this:

```d2
...@src/prelude

grid-columns: 1
grid-gap: 0

map: "Sector contents map: which s-buckets hold a chunk of each record"
s0: "s-bucket 0: chunks of records 0, 1 and 3"
s1: "s-bucket 1: chunks of records 1 and 2"
s2: "s-bucket 2: chunks of records 0, 2 and 3"
dots: "…"
last: "s-bucket 2¹⁶ − 1: usually empty"
headers: "Piece headers and piece checksums"
checksum: "Sector checksum"
```

The order matters for auditing. In every slot, an audit challenges one s-bucket of the sector and checks the encoded
chunks of all records at that s-bucket (see [Auditing]). With this layout they are next to each other, so an audit is a
single read of at most one chunk per record, under 32 KiB for 1000 records. A layout by record would need one small
read per record instead. Audits happen in every slot for every sector, while whole records are only recovered to
provide a piece or to prove.

S-buckets differ in size. A record has a proof candidate in about 59% of s-buckets, and only the first \\(2^{15} \\) in
s-bucket order get a proof (see [Which proofs are used]). So most s-buckets hold chunks of about 59% of the records. The
proofs of a record run out at about s-bucket 55,700 on average, somewhat earlier or later in each record. Around there
s-buckets get emptier, and the last ones are almost always empty. The sector metadata stores the size of every s-bucket,
so the offset of any s-bucket is the sum of the sizes before it.

The bitfields of all records form the sector contents map ([`SectorContentsMap`]), 8 KiB per record. The sector
metadata ([`SectorMetadata`]) is stored outside the sector, together with its own checksum.

[`SectorContentsMap`]: /rust-docs/ab_farmer_components/sector/struct.SectorContentsMap.html
[`SectorMetadata`]: /rust-docs/ab_farmer_components/sector/struct.SectorMetadata.html

A sector takes a little more than 1 MiB per record: the record itself, its bitfield and its piece header with a
checksum. With 1000 pieces that is a little over 1000 MiB.

## Recovering a piece

A farm recovers a piece from a sector to provide it to others (see [Retrieval and storage]). To recover the piece at a
given piece offset ([`read_piece()`]):

1. Create the Proof-of-Space proofs for the seed of that offset again.
2. Check that the record's bitfield matches the s-buckets with a proof. If it doesn't, the sector wasn't plotted with
   this sector ID, and its chunks can't be unmasked.
3. For every s-bucket where the record has a chunk, find the chunk. Its location is the offset of the s-bucket plus the
   number of records before this one that have a chunk at that s-bucket.
4. Read each chunk and XOR it with the hash of the proof for its s-bucket.
5. Recover the source chunks of the record with erasure coding.
6. Put the record together with its piece header and compare the checksum of the piece.

[`read_piece()`]: /rust-docs/ab_farmer_components/reading/fn.read_piece.html

Proving reads a record the same way up to step 4. Then it recovers all \\(2^{16} \\) chunks and builds the tree over
the extended record (see [Proving]).

## Why plotting is expensive

A sector needs the Proof-of-Space tables of up to 1000 seeds, one per record, and a farm has to obtain all of its pieces
first, about 1000 MiB. Keeping the result costs only disk space: an audit reads one s-bucket of each sector, and only a
winning record needs its tables again. [Why generating costs more than storing] explains why this asymmetry makes a plot
a proof of storage. A replot costs as much as the first plot, because the new history size gives a new sector ID (see
[replot schedule]).

[Why generating costs more than storing]: ../Primitives/Proof_of_Space.md#why-generating-costs-more-than-storing

## The implementation

The reference farmer ([`ab-farmer-components`]) follows the steps above, with a few optimizations:

- **Records in parallel.** Records are independent, so several of them are encoded at once, each by its own table
  generator. Table generation takes most of the time. It can also run on GPUs ([`ab-proof-of-space-gpu`], see
  [Building tables efficiently]).
- **Obtaining and encoding overlap.** Obtaining the pieces of the next sector and encoding the current one are separate
  stages, so neither waits for the other.
- **Encoding in place.** The encoded chunks of a record overwrite the record in memory, in s-bucket order. Only the
  parity chunks need a buffer of their own, reused for every record.
- **Direct I/O.** The whole sector is assembled in memory, aligned to pages, so that it can be written to disk with
  direct I/O, bypassing the page cache.

[`ab-farmer-components`]: /rust-docs/ab_farmer_components/index.html
[`ab-proof-of-space-gpu`]: /rust-docs/ab_proof_of_space_gpu/index.html
[Building tables efficiently]: ../Primitives/Proof_of_Space.md#building-tables-efficiently

> [!TIP]
> **With shards**
>
> Global history contains the segments of all shards, so a sector holds pieces of all shards. A farm plots before it
> learns its shard, and its sectors don't depend on the shard it is assigned to (see [Farming on many chains]).

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md
