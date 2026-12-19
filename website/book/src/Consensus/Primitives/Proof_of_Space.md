# Proof-of-Space

Proof-of-Space is a function that turns a 32-byte seed into a set of proofs. Generating the proofs takes tens of MiB of
memory and about 0.7 s on one core of a desktop CPU, as measured by the crate's benchmark. Checking any one of them
takes a few microseconds and no memory to speak of. Generating is about 100,000 times slower than checking.

Consensus uses it as a **masking function**. When a farm plots archived history, every stored chunk is combined with the
hash of a proof. The proof is derived from a seed unique to that record of that farm. So the plot is a replica nobody
else holds, and nobody can produce it on demand.

This page describes the function by itself: how its tables are built, how proofs are found and verified, and why
generating them costs far more than storing what they encode. It assumes [Hashing and Merkle trees]. [Plotting]
describes how the proofs are applied to records, and [Proving] how a proof ends up in a solution.

[Hashing and Merkle trees]: Hashing_and_Merkle_trees.md
[Plotting]: ../Farming/Plotting.md
[Proving]: ../Farming/Proving.md

> [!TIP]
> **From Chia**
>
> The tables, the matching function and the proof format are those of [Chia's Proof-of-Space], and masking archived
> history with its proofs comes from Subspace. Only Chia's first phase is used, building the tables, because tables are
> never stored. Subspace uses the same implementation. The only difference is which proof belongs to which s-bucket:
> Abundance uses the s-bucket index as the challenge directly, while Subspace converts its byte order first.

[Chia's Proof-of-Space]: https://www.chia.net/assets/proof_of_space.pdf

## The interface

From the outside, Proof-of-Space has two operations, provided by the [`ab-proof-of-space`] crate:

- **Create proofs:** given a seed ([`PosSeed`], 32 bytes), produce exactly \\(2^{15} \\) proofs, each for a distinct
  s-bucket, together with a map of which s-buckets have one ([`PosProofs`]).
- **Verify:** given a seed, an s-bucket and a proof ([`PosProof`], 160 bytes), return whether the proof is valid.

[`ab-proof-of-space`]: /rust-docs/ab_proof_of_space/index.html
[`PosSeed`]: /rust-docs/ab_core_primitives/pos/struct.PosSeed.html
[`PosProofs`]: /rust-docs/ab_proof_of_space/struct.PosProofs.html
[`PosProof`]: /rust-docs/ab_core_primitives/pos/struct.PosProof.html

An s-bucket is a 16-bit index ([`SBucket`]), so there are \\(2^{16} \\) of them. Records are erasure coded to match: an
extended record has one chunk per s-bucket (see [Erasure coding]), and the s-bucket of a proof is the position of the
chunk it masks. Half of the chunks are enough to recover a record, so a farm keeps \\(2^{15} \\) of them, one per
proof.

In consensus, the seed of a record is derived from its sector ID and its offset in the sector ([
`SectorId::derive_evaluation_seed()`]). So every record of every sector of every farm gets its own proofs.

[`SBucket`]: /rust-docs/ab_core_primitives/sectors/struct.SBucket.html
[Erasure coding]: Erasure_coding.md
[`SectorId::derive_evaluation_seed()`]: /rust-docs/ab_core_primitives/sectors/struct.SectorId.html

## Parameters

| Parameter   | Value                        | Meaning                                                   |
|-------------|------------------------------|-----------------------------------------------------------|
| `K`         | 20                           | Size parameter: the first table has \\( 2^K \\) entries   |
| `PARAM_EXT` | 6                            | Extra bits appended to every `y` to make collisions rarer |
| `PARAM_M`   | 64 (\\( 2^{PARAM\\_EXT} \\)) | Number of matching targets of every entry                 |
| `PARAM_B`   | 119                          | Matching function parameter                               |
| `PARAM_C`   | 127                          | Matching function parameter                               |
| `PARAM_BC`  | 15113 (`PARAM_B · PARAM_C`)  | Bucket size: the range of `y` values in one bucket        |

`K` is a constant of the protocol ([`PosProof::K`]), not a chain parameter. Changing it would change every proof and its
size. The other parameters are Chia's.

[`PosProof::K`]: /rust-docs/ab_core_primitives/pos/struct.PosProof.html

## Tables

Proofs come from seven tables \\(t_1, \dots, t_7 \\), each derived from the previous one. Every entry has a value `y`
of `K + PARAM_EXT` bits. Entries of \\(t_2, \dots, t_7 \\) also point to the two entries of the previous table they
were made from. Each table has about \\(2^K \\) entries.

### The first table

The first table has an entry for every `x` from 0 to \\(2^K - 1 \\). Its value is \\(y = f_1(x) \\):

1. Generate the keystream of the ChaCha8 stream cipher, keyed with the seed, with a zero nonce.
2. Take the `K` bits of the keystream that start at bit \\(x \cdot K \\).
3. Append the `PARAM_EXT` most significant bits of `x`.

So `y` has `K + PARAM_EXT` bits. The appended bits of `x` make collisions between `y` values rarer. Every `x` reads its
own slice of the keystream. So \\(f_1 \\) of a single `x` can be computed without the keystream before it, which is
what verification relies on.

### Buckets and matching

Each table after the first is built from pairs of matching entries of the previous table:

1. **Buckets.** The range of `y` values is split into consecutive buckets of `PARAM_BC` values each. Bucket 0 holds the
   entries with `y` from 0 to `PARAM_BC - 1`, bucket 1 those with the next `PARAM_BC` values, and so on. With entries
   sorted by `y`, every bucket is a run of consecutive entries.
2. **Sliding window.** Matches are only searched within a window of two adjacent buckets. The window slides over the
   table one bucket at a time: buckets 0 and 1, then buckets 1 and 2, and so on.
3. **Matching function.** For every entry of the left bucket, the matching function gives `PARAM_M` target values in
   the right bucket. Every right entry with one of those values matches. A left entry can match several right entries,
   or none.
4. **New entries.** Every match becomes an entry of the next table, as described below.

```d2
...@src/prelude

vars: {d2-config: {layout-engine: elk}}
direction: right

(* -> *)[*].style.border-radius: 40
*.width: 90
b*.width: 120
m*.width: 100
e*.width: 100

y16: "16"
y42: "42"
y131: "131"
y175: "175"
y208: "208"
y254: "254"
y290: "290"
y317: "317"
y362: "362"

b0: "bucket 0\n16, 42" {shape: cylinder}
b1: "bucket 1\n131, 175" {shape: cylinder}
b2: "bucket 2\n208, 254, 290" {shape: cylinder}
b3: "bucket 3\n317, 362" {shape: cylinder}

m01: "M(0, 1)" {shape: oval}
m12: "M(1, 2)" {shape: oval}
m23: "M(2, 3)" {shape: oval}

e1: "(16, 175)"
e2: "(131, 208)"
e3: "(175, 290)"
e4: "(254, 317)"
e5: "(290, 362)"

y16 -> b0
y42 -> b0
y131 -> b1
y175 -> b1
y208 -> b2
y254 -> b2
y290 -> b2
y317 -> b3
y362 -> b3
b0 -> m01
b1 -> m01
b1 -> m12
b2 -> m12
b2 -> m23
b3 -> m23
m01 -> e1
m12 -> e2
m12 -> e3
m23 -> e4
m23 -> e5
```

From left to right, the diagram shows the sorted `y` values of one table, the buckets they fall into, the matching
function `M` applied to every window of two adjacent buckets, and the matches found, which become entries of the next
table. The numbers are made up for illustration, with buckets of 100 values. Real buckets cover `PARAM_BC` = 15113
values and hold about 236 entries each, and a pair of buckets has about 236 matches on average. So every table has about
as many entries as the one before it.

The targets depend only on the position of the left entry within its bucket, \\(r = y \bmod PARAM\\_BC \\), and on
whether the left bucket's number is even or odd (`parity` is 0 or 1). With \\(B \\) for `PARAM_B` and \\(C \\) for
`PARAM_C`, the target number `m`, for `m` from 0 to `PARAM_M - 1`, is a position within the right bucket:

\\[ target_m = b_m \cdot C + c_m \\]

\\[ b_m = \left(\lfloor r / C \rfloor + m \right) \bmod B \\]

\\[ c_m = \left(r + (2m + parity)^2 \right) \bmod C \\]

A right entry matches if its own position within its bucket equals one of the targets. To find matches quickly, a table
builder notes for every position in the right bucket which entries have it. Equal `y` values are next to each other, so
the first entry and the number of entries are enough. Then it looks up the targets of every left entry there.

The shape of this function avoids short cycles in the graph of matches. Such cycles would let an attacker store fewer
entries and derive the rest. [Chia's Proof-of-Space] construction document explains this and the choice of `PARAM_B`
and `PARAM_C`.

### The following tables

Every match of two entries of table \\(t_{n-1} \\) becomes an entry of table \\(t_n \\). Besides `y`, entries carry
*metadata*. The metadata of a first-table entry is its `x`. For a match of a left entry with value \\(y_l \\) and
metadata \\(m_l \\) and a right entry with metadata \\(m_r \\):

1. Compute the BLAKE3 hash of the bit string \\(y_l \Vert m_l \Vert m_r \\).
2. The new `y` is the first `K + PARAM_EXT` bits of the hash.
3. The new metadata is \\(m_l \Vert m_r \\) for tables 2 and 3. From table 4 on, it is taken from the bits of the hash
   after `y`.
4. The new entry points to the positions of both matched entries in the previous table.

The size of metadata in each table is a multiple of `K`:

| Table         | 1 | 2  | 3  | 4  | 5  | 6  | 7 |
|---------------|---|----|----|----|----|----|---|
| Metadata bits | K | 2K | 4K | 4K | 3K | 2K | 0 |

In tables 2 and 3 the metadata is the concatenation of all `x` values below an entry. From table 4 on it is derived from
the hash, so every `y` depends on all `x` values below it. The extra bits make shortcuts that trade space for time more
expensive than building the tables honestly.

Because every entry after the first table points to two entries of the table before it, every entry of table 7 is the
root of a binary tree with 64 leaves in the first table. Which 64 `x` values those are is found by building the tables.
No way is known to tell from an `x` which entries of the last table it will end up under.

## Proofs

A proof is *for* an s-bucket if the first `K` bits of the `y` of its table-7 entry, read as a number, equal the
s-bucket index. The proof is the list of the 64 `x` values at the leaves of the tree under that entry, in tree order:
left before right at every level. Each `x` is written with `K` bits, and they are packed without padding:
\\(64 \cdot 20 \\) bits = 160 bytes. The first table doesn't need to be kept to find proofs, because the position of an
entry in it is its `x`.

```d2
...@src/prelude

vars: {d2-config: {layout-engine: elk}}
direction: right

(* -> *)[*].style.border-radius: 30
**.style.font-size: 20
g*.height: 65
t*.height: 65

g1: "table 1\n  x₁ … x₁₆  "
g2: "table 1\nx₁₇ … x₃₂"
g3: "table 1\nx₃₃ … x₄₈"
g4: "table 1\nx₄₉ … x₆₄"

t2_4: "tables 2 to 4" {
  style.stroke-dash: 4
  style.fill: transparent
  d1: "⋯" {style.stroke-width: 0; style.fill: transparent}
  d2: "⋯" {style.stroke-width: 0; style.fill: transparent}
  d3: "⋯" {style.stroke-width: 0; style.fill: transparent}
  d4: "⋯" {style.stroke-width: 0; style.fill: transparent}
}

t5a: "table 5\nentry"
t5b: "table 5\nentry"
t5c: "table 5\nentry"
t5d: "table 5\nentry"
t6a: "table 6\nentry"
t6b: "table 6\nentry"
t7: "table 7\nentry"

g1 -> t2_4.d1: {target-arrowhead.shape: none}
g2 -> t2_4.d2: {target-arrowhead.shape: none}
g3 -> t2_4.d3: {target-arrowhead.shape: none}
g4 -> t2_4.d4: {target-arrowhead.shape: none}
t2_4.d1 -> t5a -> t6a
t2_4.d2 -> t5b -> t6a -> t7
t2_4.d3 -> t5c -> t6b
t2_4.d4 -> t5d -> t6b -> t7
```

S-bucket indices are below \\(2^{16} \\) and `K` is 20, so only table-7 entries whose `y` starts with four zero bits
qualify, about one in 16. Table 7 has about \\(0.89 \cdot 2^K \\) entries (entries are lost from table to table, see
[below](#building-tables-efficiently)), so there are about 0.89 candidates per s-bucket on average. They fall on
s-buckets at random. About 41% of s-buckets get none, and about 59% get at least one, more than the half that is needed.

### Which proofs are used

Verification only checks that a proof is valid. Which of the valid proofs mask which chunks is a convention of the
farmer. Plotting, reading the plot back and proving must all find the same proofs, on CPU and on GPU:

- Of several candidates for one s-bucket, the first one found is used.
- Of all s-buckets with a candidate, only the first \\(2^{15} \\) in s-bucket order get a proof.
- Very rarely, fewer than \\(2^{15} \\) s-buckets have a candidate, roughly once in \\(2^{37} \\) to \\(2^{44} \\)
  seeds. Then the lowest s-buckets without a candidate get the placeholder proof, 160 zero bytes ([
  `PosProofs::PLACEHOLDER_PROOF`]). A chunk masked with it is stored and read back like any other. But the
  placeholder is not a valid proof, so that chunk can never be used in a solution.

So a record always keeps exactly one chunk per proof, \\(2^{15} \\) chunks.

[`PosProofs::PLACEHOLDER_PROOF`]: /rust-docs/ab_proof_of_space/struct.PosProofs.html

## Generating proofs step by step

The sections above describe what tables and proofs are. Put together, a straightforward implementation that creates
proofs looks like this. It builds whole tables in memory and is slow, but the proofs it finds are valid.

**Bit strings.** All values are bit strings read from the most significant bit. Byte strings are read byte by byte,
each byte from its most significant bit.

1. **Table 1.** Generate the first \\(K \cdot 2^K \\) bits of the ChaCha8 keystream for the seed, with a zero nonce. For
   every `x` from 0 to \\(2^K - 1 \\), `y` is the `K` bits starting at bit \\(x \cdot K \\), followed by the
   `PARAM_EXT` most significant bits of `x`. Store entries `(y, metadata = x)` and sort them by `y`.
2. **Tables 2 to 7.** For table `n`, go through the buckets of table `n - 1` in order, with a window of two adjacent
   buckets `i` and `i + 1`:
   1. For every entry of bucket `i`, compute its `PARAM_M` targets from its position within the bucket and the parity
      of `i` (see [Buckets and matching](#buckets-and-matching)).
   2. For every entry of bucket `i + 1` whose position within the bucket is one of those targets, compute a new entry:
      - Concatenate the left entry's `y` (`K + PARAM_EXT` bits), the left entry's metadata and the right entry's
        metadata. Pad with zero bits to whole bytes and hash with BLAKE3.
      - The new `y` is the first `K + PARAM_EXT` bits of the hash.
      - The new metadata is the concatenation of both metadata for tables 2 and 3. For tables 4 to 6, it is the next
        bits of the hash after `y`, as many as the table's metadata size. Table 7 has no metadata.
      - Store the new entry with the positions of the left and the right entry in table `n - 1`.
   3. When all windows are done, sort table `n` by `y`.
3. **A proof for an s-bucket.** Find an entry of table 7 whose `y`, shifted right by `PARAM_EXT` bits, equals the
   s-bucket index. Follow its two positions to table 6, the positions of those entries to table 5, and so on, always
   the left position before the right one. In table 1 this gives 64 `x` values. Write each with `K` bits, one after
   another, into the 160-byte proof.
4. **All proofs of a seed.** Do step 3 for every s-bucket in order, until \\(2^{15} \\) of them have a proof. If there
   are fewer, mark the lowest s-buckets without one with the placeholder proof.

Such an implementation finds valid proofs, but not always the same ones as the reference farmer. Where an s-bucket has
several candidates, which one is first depends on the order of entries within buckets, and the reference farmer also
drops entries beyond fixed bounds. Plots are only read by the farmer that created them, so this only matters for reading
plots created by other software. [Building tables efficiently](#building-tables-efficiently) lists the rules that
determine the exact proofs.

## Verification

Verifying a proof rebuilds its tree from the leaves up, without building any tables:

1. Split the 160 bytes into 64 `x` values of `K` bits and compute \\(f_1 \\) of each.
2. Take the 64 entries in consecutive pairs. The two entries of every pair must be in adjacent buckets and satisfy the
   matching function. Compute the entry of the next table from each pair.
3. Repeat for the following tables: 32 + 16 + 8 + 4 + 2 + 1 = 63 matches in total, until one `y` remains.
4. The proof is valid if the first `K` bits of that `y` equal the s-bucket index.

Any mismatch at any level makes the proof invalid. The adjacency check matters. Without it, a proof made of the same `x`
repeated 64 times would pass whenever its targets line up, and such proofs can be found without building any tables.

Verification never computes the quality string that Chia derives from a proof. Consensus uses the BLAKE3 hash of the
proof instead ([`PosProof::hash()`]). A solution carries the plain chunk, and the verifier XORs it with the proof's hash
to obtain the masked chunk (see [Block verification]).

[`PosProof::hash()`]: /rust-docs/ab_core_primitives/pos/struct.PosProof.html
[Block verification]: ../Blocks/Block_verification.md

## Why generating costs more than storing

Proof-of-Space only works as a masking function if keeping the masked data is much cheaper than producing it again when
needed. That is the case here:

- **Storing** a record costs its 1 MiB of masked chunks. Answering a challenge from it means reading a 32-byte chunk at
  the challenged s-bucket.
- **Producing** the masked chunk without the plot means producing the proof for that s-bucket. That means building the
  tables for that record's seed: \\(2^K \\) values of \\(f_1 \\), six rounds of matching and hashing of about
  \\(2^K \\) entries each, and tens of MiB of memory for the positions kept to trace proofs back.

No shortcut is known that finds the proof for one s-bucket at a fraction of that cost. Which 64 values sit under a
table-7 entry, and which s-bucket it lands in, is only known once all matches below it have been found. Trading memory
for time in the other direction gains nothing either. Storing tables instead of masked data doesn't help, because the
tables are much larger than the record. [Beyond Hellman's Time-Memory Trade-Offs with Applications to Proofs of Space]
analyses the general limits of such trade-offs for constructions of this kind. Chia's construction builds on it.

[Beyond Hellman's Time-Memory Trade-Offs with Applications to Proofs of Space]: https://eprint.iacr.org/2017/893

Each record has its own seed, so the cost applies per record. Consider a farm that wanted to answer audits without its
plot. It would need to build tables for every record it claims to store, within `block_authoring_delay` slots (currently
4). An honest farm, once it has plotted, builds tables only for the record of a winning chunk. Together
with the requirement that plotted data is real archived history, this asymmetry makes a plot a proof that storage is
used. Chia's plots prove that too, but what they store is useless. Here plots store the history of the blockchain,
including transactions with data uploaded by users, so the storage that secures consensus also keeps that data
available. [Auditing] and [Security] build the argument on top of it.

[Auditing]: ../Farming/Auditing.md
[Security]: ../Putting_it_together/Security.md

## Building tables efficiently

The description above follows Chia: every table is sorted by `y`, and all matches are kept. The implementation finds
proofs that are equally valid with much less work, and the same way on CPU and GPU:

- **Unsorted buckets.** Entries are assigned to buckets by dividing `y` by `PARAM_BC`, and kept within a bucket in the
  order of their position in the table. There is no sorting step.
- **Bounded buckets and matches.** A bucket keeps at most 272 entries, and a pair of buckets produces at most 288
  matches. Anything beyond is dropped. Both bounds are well above the averages of about 236. Every data structure has a
  size known in advance, so memory is allocated up front, which also suits GPUs. Each bound drops only a small share
  of entries per table, but the losses compound, which is part of why table 7 has about \\(0.89 \cdot 2^K \\) entries.
- **Only what proofs need.** Once the next table is built, the `y` values and metadata of a table are dropped and only
  the positions are kept. The last table isn't stored either: as its entries are computed, only the first candidate
  for each s-bucket is recorded.
- **Deterministic order.** Which entries are dropped and which candidate is first depend on the order of entries, so
  every implementation produces the same order. The parallel CPU code splits work into chunks of a fixed size,
  independent of the number of threads. The GPU code sorts each bucket by position after writing it.

The farmer can create proofs on GPUs through Vulkan or Metal ([`ab-proof-of-space-gpu`]), with shaders written in Rust.
They produce the same proofs as the CPU code, bit for bit, so a sector plotted on a GPU can be read and proven on a
machine with only a CPU.

[`ab-proof-of-space-gpu`]: /rust-docs/ab_proof_of_space_gpu/index.html
