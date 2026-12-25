# Erasure coding

Archived history must stay recoverable even when much of it is missing. Pieces are spread over many farms, and a farm
keeps only half of each extended record it plots. Abundance therefore extends data with an erasure code at a rate of
1:2. It computes as many parity units as there are source units. Any half of the total recovers all of them.

This page describes the code and at which levels consensus uses it.

> [!TIP]
> **From Subspace**
>
> Extending segments and records 1:2 comes from Subspace. Its code works over the BLS12-381 scalar field to match its
> KZG commitments, which limits chunks to 31 bytes in practice, and it interleaves source and parity. Abundance uses a
> binary-field code with 32-byte chunks and puts source before parity.

## The code

The code is a systematic Reed-Solomon code over the binary field \\(GF(2^{16}) \\). It is implemented by the
[reed-solomon-simd] library, which is based on the [Leopard-RS] algorithm, and wrapped by the [`ab-erasure-coding`]
crate.

- **Systematic.** The source units are kept unchanged, and the same number of parity units are computed from them. When
  the source data is present, it can be read directly. Decoding is needed only when something is missing.
- **Reed-Solomon.** At every element position, the field elements of the source units are treated as the values of a
  polynomial at as many points of the field. The polynomial has degree less than the number of source units. The
  parity units hold the values of the same polynomial at as many other points. Any that many values determine such a
  polynomial. This is why any half of the units recovers the rest, in any mix of source and parity.
- **Binary field.** Every 16-bit string is a field element. Units are therefore plain bytes, with no constraint on their
  contents and no padding inside them. All units must have the same, even number of bytes (two per field element).
  32-byte chunks and 1 MiB records satisfy this. Which two bytes of a unit form an element is the library's own layout.
- **Fast.** Addition in the field is XOR. The encoder and decoder use an additive fast Fourier transform over the field.
  It takes `O(n log n)` operations rather than the `O(n^2)` of naive Reed-Solomon encoding, where `n` is the number of
  source units (`NUM_SHARDS` in the crate). SIMD implementations are selected at runtime.

The field has \\(2^{16} \\) elements, so it offers at most \\(2^{16} \\) evaluation points. A 1:2 code over it can
therefore have at most \\(2^{15} \\) source units. Record-level coding (below) uses exactly that maximum.

The crate calls each unit a "shard", following the erasure coding literature. This is unrelated to the shards of the
blockchain. This page says "unit". In consensus the units are always records or chunks.

[reed-solomon-simd]: https://github.com/AndersTrier/reed-solomon-simd
[Leopard-RS]: https://github.com/catid/leopard
[`ab-erasure-coding`]: /rust-docs/ab_erasure_coding/index.html

### Operations

[`ErasureCoding`] offers three operations. Each works on a fixed number of units of a fixed size, both known at compile
time:

- **Extend:** compute the parity units from the source units.
- **Recover source:** given which source and parity units are present, fill in the missing source units. Parity units
  are inputs only. This is what reading data back needs.
- **Recover all:** fill in missing source and parity units.

Recovery fails if fewer than half of the units are present in total.

[`ErasureCoding`]: /rust-docs/ab_erasure_coding/struct.ErasureCoding.html

### What the code does not do

Erasure coding provides availability, not integrity. A decoder can't tell a corrupted or forged unit from a correct one.
Given one, it returns wrong data. Integrity comes from Merkle roots. Every unit that consensus codes is a leaf of a tree
whose root is known, either directly or through a record root. A piece received from someone else is checked against
its proofs before it is used (see [Retrieval and storage]).

[Retrieval and storage]: ../Archival_history/Retrieval_and_storage.md

The other side of this is determinism. Segment roots commit to parity data, and every node must derive the same segment
roots. Farmers must also reproduce the parity chunks the archiver committed to. Parity must therefore be bit-identical
everywhere, so any change to the encoding changes consensus.

The encoding is defined by the field, \\(GF(2^{16}) \\) with the defining polynomial `0x1002D`, the library's Cantor
basis, and its mapping of bytes to field elements. Tests of [`ab-erasure-coding`] pin the parity produced for the unit
counts and sizes used in consensus, so that a change of the encoding can't go unnoticed.

## Source first, then parity

At both levels where consensus uses the code, the extended data is laid out as all source units followed by all parity
units, with no interleaving. The first half of an extended segment is the segment itself. The first half of an extended
record is the record itself. Reading archived data therefore needs only the source half, sliced as plain bytes. Parity
is touched only when a source unit is missing.

## Two levels

Consensus applies the code at two levels, with different unit sizes:

| Level   | Source units                                   | Parity units          | Unit size                        | Unit name |
|---------|------------------------------------------------|-----------------------|----------------------------------|-----------|
| Segment | 128 records ([`NUM_RAW_RECORDS`])              | 128 records           | 1 MiB ([`Record::SIZE`])         | Record    |
| Record  | \\( 2^{15} \\) chunks ([`Record::NUM_CHUNKS`]) | \\( 2^{15} \\) chunks | 32 bytes ([`RecordChunk::SIZE`]) | Chunk     |

[`NUM_RAW_RECORDS`]: /rust-docs/ab_core_primitives/segments/struct.RecordedHistorySegment.html
[`Record::SIZE`]: /rust-docs/ab_core_primitives/pieces/struct.Record.html
[`Record::NUM_CHUNKS`]: /rust-docs/ab_core_primitives/pieces/struct.Record.html
[`RecordChunk::SIZE`]: /rust-docs/ab_core_primitives/pieces/struct.RecordChunk.html

**The segment level** protects history against loss. Each of the 256 records becomes the body of one piece, and any 128
pieces of a segment recover all of them. Farmers use this when a piece they need to plot can't be fetched
([`PiecesReconstructor`]). [`Reconstructor`] uses it to recover the blocks of a segment.

**The record level** serves plotting and proving. [Proof-of-Space] assigns a proof to half of the \\(2^{16} \\)
positions of an extended record, the s-buckets. A farm keeps the chunks at these positions, masked with the hashes of
the proofs, and drops the others. Any half recovers the record, so the farm can always rebuild it.

Solutions can prove any chunk of an extended record, parity chunks included, so parity chunks have to be committed to as
well. [Pieces] describes how records are extended and committed to at both levels, and [Plotting] and [Proving] how
farms use them. Chunks are 32 bytes, the size of a BLAKE3 hash, so each chunk is a Merkle leaf as it is.

[`PiecesReconstructor`]: /rust-docs/ab_archiving/piece_reconstructor/struct.PiecesReconstructor.html
[`Reconstructor`]: /rust-docs/ab_archiving/reconstructor/struct.Reconstructor.html
[Proof-of-Space]: Proof_of_Space.md
[Pieces]: ../Archival_history/Pieces.md
[Plotting]: ../Farming/Plotting.md
[Proving]: ../Farming/Proving.md
