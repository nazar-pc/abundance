While the protocol consensus is based on Subspace, but isn't the exact replica. This document attempts to document
important differences when compared to [Subspace specification] until independent complete specification exists.

[Subspace specification]: https://subspace.github.io/protocol-specs/docs/protocol_specifications

# Features removed/not included

## Substrate

The implementation is not tied to the Substrate framework.

## Decoupled execution

Execution is no longer decoupled.

## Votes

Votes are removed, increasing reward frequency can instead be achieved with increased number of shards.

## KZG

KZG is no longer used and was replaced with Merkle Tree.

## Consensus

Root plot public key hash concept for chain bootstrapping was removed. It should not be necessary with more frequent
solution range adjustment and better sync implementation.

# Features changed

## Solution

`Solution` data structure no longer includes reward address in it, reward claiming mechanism is different (not
implemented right now, details will be added later).

`Solution` doesn't have `public_key` or any other identifier of the farm. Seals are bound to solutions through
`SectorId` instead (see [Block seal](#block-seal)), so the data structure stays constant size whatever kind of keys seal
blocks. The root of the shard membership commitments tree, which verifiers recompute from the solution, identifies the
farm where something needs to, such as when the node asks its farmer for a seal.

`Solution` contains a shard membership commitment of the farm with its proof, which assigns the farm to a shard for
each shard rotation. Shard membership commitments are values of hash chains that a farm commits to once through the farm
commitments root, which `SectorId` of every sector of the farm is derived from, so a farm can't choose its shard after
plotting, and nobody else can predict its shard before it reveals the shard membership commitment of the rotation.

Farm commitments are bound to the chain: keys of seal keys are derived from the genesis root of the chain and the root
of the shard membership commitments tree of the farm, and the farm commitments root commits to the seal keys, while
`SectorId` in Subspace was derived from the farm's data alone. So sector IDs, proofs of space, replot points, shard
assignment and seal keys of a farm are all specific to one chain. With a genesis block that commits to external entropy
only known at launch, nobody can plot before the chain starts, so every farm starts plotting at the same time and the
space pledged at launch is zero rather than unknown, which the initial solution range can be chosen for.

## Block seal

Blocks are sealed with WOTS+C one-time signatures instead of Ed25519 signatures. A farm has a fixed set of seal keys,
which it uses in order, and commits to their public keys through the farm commitments root, together with its shard
membership commitments and the seal type, so the seal of a block is bound to its solution through `SectorId`. Verifiers
recover the commitment to the seal keys from the seal and the pre-seal hash instead of checking the seal against a
public key.

## Sector expiration

Sectors don't expire at a random history size anymore, they follow a replot schedule instead (see
`ab_core_primitives::replot_schedule`). History is divided into global periods whose length grows by a factor of 4, and
every sector index of a farm has one replot point per period, a history size at a pseudorandom position within the
period, uniform on a logarithmic scale, derived from the farm commitments root, the sector index, the period and the
entropy of the period (the root of the super segment in which history reaches the period). A sector is only valid if it
was plotted at the replot point of its index, or at history size 1, which is valid for every sector index until history
reaches the first replot point of the index above 1, plus the grace. Once history reaches the next replot point of the
index, the sector stays valid for a grace counted in beacon chain blocks, regardless of periods. Every index has a valid
sector at its latest replot point and usually at most one more, the one at the replot point before within the grace.
More than two are valid only if history crosses two or more replot points of the index within one grace window and the
points in between were plotted, which an honest farmer doesn't do: in late history that needs points at the very end of
one period and the very start of the next one, which is negligible, while in the earliest history periods are only a few
to a few hundred segments long, so history can cross replot points of an index in several consecutive periods within one
grace window, depending on how fast it grows, which consensus doesn't limit. So one farm commitments root can hold
sectors of many history sizes without exceeding the size of one farm, and every farm replots about half of its plot per
doubling of history, evenly over time.

## Chunks

Not being constrained to KZG's 254 bits (31 bytes in practice) scalars, chunk size is now uniformly 32 bytes everywhere.

## Dynamic issuance

Dynamic issuance is different (not implemented right now, details will be added later).

## Archiving

Since KZG is no longer used and a farmer still does erasure coding during plotting, archiver was modified to also do
erasure coding of records, so it can commit to erasure coded chunks too. This allows a farmer to generate proofs like
before even though technically record doesn't contain parity chunks. To aid efficient verification of pieces, source and
parity chunks are first committed to separately before combining into record root, with parity chunks root also
included in the piece alongside record root.

Segments are no longer an enum (it is unlikely to need to be changed and even if it does, segment items have a kind
that can support that). `ArchivedBlockProgress` is simplified to a single `u32` (where `0` means block is
complete), resulting in `SegmentHeader` being constant size. `SegmentHeader` was also updated to a data structure that
doesn't have padding bytes in memory, and its in-memory representation is what is being used to derive segment header
hash. Segments are no longer SCALE-encoded: each segment item is a kind byte followed by fixed size little-endian
integers, block items store header and body sizes followed by the header and the body rather than a single encoded
block, and the segment header is stored as it is in memory. As a result, the whole segment construction is now
predictable and deterministic, allowing for efficient piece retrieval, the implementation is simpler and without tricky
edge-cases around variable length encoding.

The genesis block of the beacon chain that is smaller than a segment is followed by zero padding until the end of the
segment rather than being extended with pseudorandom bytes. Padding contents don't matter: segment contents are masked
with proof of space hashes, which don't depend on them, so pseudorandom padding doesn't prevent plotting ahead of the
launch of the chain. Binding farm commitments to a genesis root that commits to entropy only known at launch does, see
[Solution](#solution).

## Erasure coding

Erasure coding is no longer based on BLS12-381 (related to KZG), instead [reed-solomon-simd] library is used. Not only
this improved performance substantially, this also reduced the need to constrain record chunks to 254 bits (31 bytes in
practice), increasing record size slightly and simplifying a lot of places in the code.

[reed-solomon-simd]: https://github.com/AndersTrier/reed-solomon-simd

Both pieces in a segment and chunks in a sector had source/parity interleaving, which for simplicity was removed. Now
all source pieces/chunks go first, followed by all parity pieces/chunks.

## Global challenge

Global challenge in Subspace was derived by hashing global randomness and slot, but global randomness itself was just a
hash of PoT output. This was changed to instead hash PoT with slot directly, saving one hash and otherwise unnecessary
randomness abstraction.

## Solution range adjustment

Solution range adjustment is more frequent, 300 blocks instead of 2016 (as in Bitcoin).

## PoT external entropy

External entropy of the proof of time chain is in the header of the genesis block as its proof of time, rather than
hashed together with the genesis root into the initial seed. So the proof of time chain starts from the genesis block
like from any other block, and the genesis root commits to the external entropy.

## PoT iterations adjustment

Number of PoT iterations is adjusted automatically when it is detected that slots are created too frequently on long
enough timescale (which isn't defined at the moment), in contrast to Subspace, where explicit transaction needs to be
submitted to enact such change.

## Terminology

After switching from KZG to Merkle Trees, commitments are renamed to roots, witnesses to proofs. Scalars are also called
record chunks now.

## Proof-of-space

While there are many valid proof-of-space constructions that will successfully validate by Subspace consensus, reference
implementation used one that corresponded to Chia reference implementation and contained all possible proofs. Turns out,
this is unnecessary for Subspace purposes. Because of this, implementation was optimized for performance on both CPU and
GPU at the cost of throwing away some proofs, while ensuring there is still enough of them left to fully encode sectors
during plotting.

In particular, new optimized implementation doesn't sort tables by `y` values, instead it only groups them by buckets,
while limiting the bucket size for performance reasons. Similarly, matches that were found are also truncated for
performance reasons. So as a result, some of the proofs that must exist will not be found.

Since the tables are no longer sorted, proof searching now does full scan of the buckets where matching `y` values are
potentially located, which while is a bit slower, is more than compensated by table creation performance improvements.

Proofs searching has changed to not converting challenge indices to big-endian numbers and moving them around, which
breaks compatibility with Subspace but improves performance due to better spatial locality.
