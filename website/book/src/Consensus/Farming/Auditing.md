# Auditing

In every slot, a farm checks its sectors for a chunk that is close enough to the slot's challenge. This check is the
audit. It reads a small part of every sector and finds the chunks that qualify, the candidates. It doesn't create
anything that others can verify. [Proving] turns a candidate into a solution, and [Block verification] checks that
solution.

This page describes what goes into an audit, the audit of one sector step by step, how the solution range sets the
chance of winning, and why an audit is cheap enough to run for every sector in every slot. It assumes [Slots] and
[Plotting].

[Proving]: Proving.md
[Block verification]: ../Blocks/Block_verification.md
[Slots]: ../Slots.md
[Plotting]: Plotting.md

> [!TIP]
> **From Subspace**
>
> Auditing works as in Subspace: the same sector slot challenge, choice of s-bucket, keyed hash and window around the
> global challenge. Abundance has no votes, so there is no second, wider solution range for votes.

## Inputs

An audit of one sector has three inputs:

- **The global challenge** of the slot. It is the BLAKE3 hash of the slot's Proof-of-Time output and the slot number
  (see [Slots]). Nobody knows it before the Proof-of-Time output of the slot is computed.
- **The solution range**, a 64-bit number. It is the width of the window around the global challenge that a chunk must
  fall into. A wider range means more candidates. [The solution range] below describes how it is chosen.
- **The sector ID** of the sector. It is fixed when the sector is plotted, and it differs for every farm, every sector
  index and every history size the sector is plotted at (see [Plotting]).

[The solution range]: #the-solution-range

## Auditing a sector

A plotted sector stores the encoded chunks of its records grouped by s-bucket. An encoded chunk is a chunk of the
extended record, masked with the hash of the Proof-of-Space proof for its s-bucket (see [Plotting] and
[Proof-of-Space]). Each record keeps \\(2^{15} \\) of its \\(2^{16} \\) chunks, so a record has a chunk in some
s-buckets and not in others.

[Proof-of-Space]: ../Primitives/Proof_of_Space.md

The audit of one sector works like this:

1. **Sector slot challenge.** XOR the 32 bytes of the sector ID with the 32 bytes of the global challenge
   ([`SectorId::derive_sector_slot_challenge()`]).
2. **S-bucket.** Read the first two bytes of the sector slot challenge as a little-endian 16-bit number. This is the
   index of the audited s-bucket ([`SectorSlotChallenge::s_bucket_audit_index()`]). Two bytes are enough because there
   are \\(2^{16} \\) s-buckets, and every s-bucket is equally likely to be chosen.
3. **Read.** Read all encoded chunks that the sector stores in that s-bucket, one from every record that has a chunk
   there.
4. **Audit value.** For each chunk, compute the BLAKE3 keyed hash of its 32 bytes, with the sector slot challenge as the
   key. This is the audit hash. Read its first 8 bytes as a little-endian 64-bit number, the audit value.
5. **Solution distance.** Read the first 8 bytes of the global challenge the same way. The solution distance is the
   difference between this number and the audit value, measured in the shorter direction around the circle of 64-bit
   numbers: the smaller of the two wrapping differences ([`SolutionDistance::calculate()`]).
6. **Candidates.** A chunk is a candidate if its solution distance is at most half the solution range, rounded down
   ([`SolutionDistance::is_within()`]). So the window is centered on the global challenge, with half of the solution
   range on each side.

[`SectorId::derive_sector_slot_challenge()`]: /rust-docs/ab_core_primitives/sectors/struct.SectorId.html#method.derive_sector_slot_challenge
[`SectorSlotChallenge::s_bucket_audit_index()`]: /rust-docs/ab_core_primitives/sectors/struct.SectorSlotChallenge.html#method.s_bucket_audit_index
[`SolutionDistance::calculate()`]: /rust-docs/ab_core_primitives/solutions/struct.SolutionDistance.html#method.calculate
[`SolutionDistance::is_within()`]: /rust-docs/ab_core_primitives/solutions/struct.SolutionDistance.html#method.is_within

```d2
...@src/prelude

grid-columns: 2

challenge: "Sector ID and global challenge"
sector_slot_challenge: "Sector slot challenge"
s_bucket: "S-bucket index"
chunks: "Encoded chunks of the s-bucket"
candidates: "Candidates"
distance: "Solution distance"
audit_value: "Audit value of each chunk"
audit_hash: "Audit hash of each chunk"

challenge -> sector_slot_challenge: "XOR"
sector_slot_challenge -> s_bucket: "first 2 bytes"
s_bucket -> chunks: "read"
chunks -> audit_hash: "keyed hash"
audit_hash -> audit_value: "first 8 bytes"
audit_value -> distance
distance -> candidates: "within range"
```

The smaller the solution distance, the higher the quality of the candidate. A sector can have no candidates in a slot,
or several. The position of a candidate in its s-bucket identifies its record, and with it the piece offset that proving
needs.

The audit hash is keyed with the sector slot challenge. So it is new in every slot and in every sector, and it can't be
known before the global challenge is, even though the stored chunks stay the same until the sector is replotted.

Verification repeats steps 1, 2 and 4 to 6 for the chunk of a solution, without access to the plot. The solution
carries the chunk unmasked, together with the Proof-of-Space proof that masks it, so the verifier can compute the
encoded chunk (see [Proving]).

A candidate is not a solution yet. An audit reads only the stored chunks. It doesn't check that the record has a valid
proof for the s-bucket, which proving finds out.

## The solution range

The solution range sets how often blocks are produced. The target is a block in about `slot_probability` of slots,
currently 1 in 10. So a block is produced about every 10 s.

Consider all pieces plotted by all farms, `pieces` of them. In one slot, one s-bucket of each sector is audited. A
record has [`Record::NUM_CHUNKS`] (\\(2^{15} \\)) chunks in [`Record::NUM_S_BUCKETS`] (\\(2^{16} \\)) s-buckets. So on
average a fraction `Record::NUM_CHUNKS / Record::NUM_S_BUCKETS`, half of the records of a sector, have a chunk in the
audited s-bucket. Each of those chunks is a candidate with a probability of about `solution_range / u64::MAX`. Setting
the expected number of candidates in a slot to `slot_probability` gives the solution range for a given amount of
plotted space:

`solution_range = u64::MAX · slot_probability / pieces · Record::NUM_S_BUCKETS / Record::NUM_CHUNKS`

[`Record::NUM_CHUNKS`]: /rust-docs/ab_core_primitives/pieces/struct.Record.html#associatedconstant.NUM_CHUNKS
[`Record::NUM_S_BUCKETS`]: /rust-docs/ab_core_primitives/pieces/struct.Record.html#associatedconstant.NUM_S_BUCKETS

[`SolutionRange::from_pieces()`] computes this, and [`SolutionRange::to_pieces()`] computes the inverse: how much space
a solution range corresponds to. The range is inversely proportional to the space. When the plotted space doubles,
the range halves, and the rate of blocks stays the same.

[`SolutionRange::from_pieces()`]: /rust-docs/ab_core_primitives/solutions/struct.SolutionRange.html#method.from_pieces
[`SolutionRange::to_pieces()`]: /rust-docs/ab_core_primitives/solutions/struct.SolutionRange.html#method.to_pieces

The chain doesn't measure plotted space directly. It measures how many slots its blocks actually took and corrects the
solution range, and the solution range in turn tells how much space is plotted. Every `retarget_interval` blocks
(currently 180), the beacon chain block header carries the next solution range, which applies from the next block on. It
is the current range multiplied by the number of slots the last `retarget_interval` blocks took, divided by the number
they were expected to take ([`SolutionRange::derive_next()`]). Slower blocks widen the range, and faster blocks narrow
it. The change is limited to a factor of 4 in either direction, which bounds how far one interval can move the range.
The genesis block sets the initial solution range (see [Genesis and bootstrap]).

[`SolutionRange::derive_next()`]: /rust-docs/ab_core_primitives/solutions/struct.SolutionRange.html#method.derive_next
[Genesis and bootstrap]: ../Putting_it_together/Genesis_and_bootstrap.md

<!-- TODO: describe the cost of storage once it is implemented. The chain knows the supply of space from the solution
range and the demand from the size of global history, so it knows how much space is spare and can price it without
manual intervention. Subspace divides the spare space, after the minimum replication factor, by the total number of
tokens in circulation, as if all tokens bought all spare space. That is what a byte of data uploaded in a transaction
costs. Abundance is expected to do something similar. -->

The range can change from one block to the next. A solution must be within the range of the block that carries it, so
a farm audits with the range that applies to the next block.

> [!TIP]
> **With shards**
>
> The solution range above is that of the beacon chain. A shard has only part of all space assigned to it, so an
> intermediate shard multiplies the range by the number of intermediate shards, and a leaf shard by the total number of
> leaf shards ([`SolutionRange::to_leaf_shard()`]). A farm audits once, with the widest range, that of its leaf shard,
> and a candidate close enough to the challenge also qualifies for the intermediate shard above and for the beacon
> chain (see [Farming on many chains]).

[`SolutionRange::to_leaf_shard()`]: /rust-docs/ab_core_primitives/solutions/struct.SolutionRange.html#method.to_leaf_shard
[Farming on many chains]: ../Sharding/Farming_on_many_chains.md

## Why an audit is cheap

A farm audits every sector in every slot, so an audit has to cost far less than a slot. It does:

- **One s-bucket per sector.** An audit reads one s-bucket of each sector and nothing else. A sector with
  `max_pieces_in_sector` records (currently 1000, about 1 GiB) has on average 500 chunks in an s-bucket. That is about
  16 KB. A plot of 1 TiB has about 1000 such sectors, so an audit reads about 16 MB from it.
- **One read per sector.** Plotting stores the chunks of an s-bucket next to each other (see [Plotting]). So each
  sector is one contiguous read. The reads of different sectors don't depend on each other, so they run in parallel.
- **One hash per chunk.** A chunk fits into a single BLAKE3 block, so its audit hash takes one compression. That is
  about 500,000 compressions per slot for 1 TiB.
- **No Proof-of-Space.** An audit uses the stored, encoded chunks as they are. Only proving builds Proof-of-Space
  tables, and only for the record of a candidate.

Audits need fast random reads: one small read per sector, for every sector in every slot, within a fraction of a slot.
A plot of 1 TiB needs about 1000 such reads per slot. Hard disks manage only a few hundred random reads per second, too
few for any meaningful number of sectors, so plots have to be on SSDs.

The audit is cheap only for a farm that keeps its plot. The audited s-bucket depends on the global challenge, so it
changes from slot to slot and can't be known in advance. Over many slots, every s-bucket of every sector is audited. A
farm that keeps only part of a sector loses the chances of the rest.

A farm that didn't store a sector would have to produce the encoded chunks of the audited s-bucket after the global
challenge is known. Each of them is masked with a proof for its own record's seed. Which records have a chunk in the
s-bucket is also known only once their proofs exist. So it would need all pieces of the sector and the Proof-of-Space
tables of every record, instead of one small read (see [Why generating costs more than storing]).

[Why generating costs more than storing]: ../Primitives/Proof_of_Space.md#why-generating-costs-more-than-storing

## Which sectors are audited

A farm may audit all of its sectors, but only solutions from sectors that are valid under the [Replot schedule] are
accepted. So the reference farmer audits every sector and drops candidates from sectors that aren't valid at the
history size of the block, which the node sends with each slot.

[Replot schedule]: Replot_schedule.md

## Time budget

A candidate is useful only if it becomes a solution in time. A block for slot `s` is built once Proof-of-Time reaches
slot `s + block_authoring_delay` (currently 4). So the farm has `block_authoring_delay` slots to audit and prove (see
[Slots] and [Block production and sealing]). The audit takes a small part of that time. Most of it is left for proving,
which builds the Proof-of-Space tables of one record (see [Proving]).

[Block production and sealing]: ../Blocks/Block_production_and_sealing.md

## Implementation notes

The module [`ab_farmer_components::auditing`] implements the audit. [`audit_plot_sync()`] audits all sectors of a plot
in parallel and sorts the candidates of each sector by solution distance. [`audit_sector_sync()`] audits a single
sector. Both find the audited s-bucket in the sector from the sector metadata, which records how many chunks each
s-bucket holds (see [Plotting]). Verification computes the solution distance with the same function as the audit.

[`ab_farmer_components::auditing`]: /rust-docs/ab_farmer_components/auditing/index.html
[`audit_plot_sync()`]: /rust-docs/ab_farmer_components/auditing/fn.audit_plot_sync.html
[`audit_sector_sync()`]: /rust-docs/ab_farmer_components/auditing/fn.audit_sector_sync.html
