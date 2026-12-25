# Farming

Farming turns disk space into blocks. A farmer fills its disks with encoded pieces of archived history. In every slot,
it checks whether any of that storage wins the slot. When it does, the farmer proves that it stores the winning data,
and the block built with that proof is sealed by the farm.

This chapter describes what a farm is, how it fills its disks, how it checks them in every slot and how it turns a win
into a solution. It assumes [Slots] and [Archival history].

[Slots]: Slots.md
[Archival history]: Archival_history.md

> [!TIP]
> **From Subspace**
>
> Plotting, auditing and proving come from Subspace. Abundance binds every sector to the commitments of its farm,
> seals blocks with one-time keys instead of a farmer's signing key, and replaces random sector expiration with a
> deterministic replot schedule.

## Farms

A farmer manages one or more farms. A farm is an identity together with the storage that belongs to it. The identity
is a secret that only the farmer knows. The rest of the farm is derived from it: the shard membership commitments that
decide its shard, the seal keys that seal its blocks and the farm commitments that bind both together. All of these are
fixed before the farm plots anything.

A farm keeps its data in plots on disk. A plot is divided into sectors of the same size. Each sector has room for
`max_pieces_in_sector` encoded pieces of archived history, planned to be 1000, so a full sector takes about 1 GiB. A
sector has a sector index within its farm. The sector index is 16 bits, so a farm has at most \\(2^{16} \\) sectors,
about 64 TiB. A farmer with more space than that runs more farms. With less space, there is little reason to. Every farm
is assigned to a shard on its own, so with more farms the farmer's node has to follow more shards at the same time (see
[Shard assignment]).

[Shard assignment]: Sharding/Shard_assignment.md

Each sector has a sector ID, derived from the farm commitments root, the sector index and the history size the sector
was plotted at. Everything about the contents of a sector follows from its sector ID: which pieces it
holds and how they are encoded. So a sector belongs to exactly one farm and can't be reused by another.

## Plotting, auditing and proving

Farming consists of three activities with very different costs:

- **Plotting** fills a sector. The sector ID selects the pieces of history the sector holds. Each record is erasure
  coded and masked with [Proof-of-Space] proofs seeded by the sector ID and the position of the record. This is the
  up-front investment and by far the most expensive of the three activities. A sector is plotted once and plotted
  again only when the [replot schedule] requires a newer version of it. See [Plotting].
- **Auditing** happens in every slot, for every sector. The global challenge of the slot and the sector ID select one
  small part of the sector, one s-bucket. The farm reads it and checks whether one of its chunks is close enough to the
  challenge, within the solution range. That is one small read and one hash per chunk in it, so a farm audits all of
  its sectors within a slot. See [Auditing].
- **Proving** happens only when an audit finds a winning chunk. The farm generates the Proof-of-Space proofs of the
  record again, recovers the record and creates a solution. It proves that the chunk belongs to a piece of archived
  history and that the farm encoded it in a sector plotted for this farm. This is relatively expensive, but still far
  cheaper than plotting: it processes one record, not a whole sector. The farm has `block_authoring_delay` slots for it,
  and most farms are expected to need less than one. See [Proving].

[Proof-of-Space]: Primitives/Proof_of_Space.md
[replot schedule]: Farming/Replot_schedule.md
[Plotting]: Farming/Plotting.md
[Auditing]: Farming/Auditing.md
[Proving]: Farming/Proving.md

When the node builds a block with a solution, the farm seals the block with one of its one-time seal keys (see
[Farm identity and seal keys]).

[Farm identity and seal keys]: Farming/Farm_identity_and_seal_keys.md

```d2
...@src/prelude

grid-columns: 2

plot: "Plotting once, then on the replot schedule"
audit: "Auditing every slot, every sector"
seal: "Sealing for each block"
prove: "Proving only after a win"

plot -> audit: "sectors"
audit -> prove: "winning chunk"
prove -> seal: "solution in a block"
```

The costs are split this way on purpose. The expensive encoding happens before the farm knows any challenge. A farm that
didn't store its sectors would have to redo that encoding after each challenge, within the authoring delay. Auditing is
cheap, so the advantage of a farm comes from the amount of space it has plotted, not from how fast it computes.

## Why the storage is useful

What farms store is not random data. Every sector holds pieces of archived history, and anyone can check each piece
against super segment roots. Sectors select pieces from the whole history and are plotted again over time, so every
piece ends up in many plots. A farm can recover the pieces in its plot, so the plots of all farms keep history
available after nodes drop old blocks (see [Retrieval and storage]). The disk space that secures consensus is the same
space that keeps the history of the chain.

[Retrieval and storage]: Archival_history/Retrieval_and_storage.md

## The farmer and its node

A farmer learns about the chain only from its node. In every slot, the node gives it the global challenge, the solution
range, the history size and the shard rotation index, which determines the shard membership commitment a solution
reveals (see [Farm commitments]). The node also provides super segment headers and the pieces of new segments, which the
farmer needs for plotting. The farmer sends its solutions back. When the node builds a block with one of them, it sends
the pre-seal hash of the block together with the shard membership commitments root that identifies the farm, and the
farmer seals it.

[Farm commitments]: Farming/Farm_commitments.md

The farmer trusts its node by design. It doesn't check what its node tells it, and it seals whatever pre-seal hash its
node sends. Block import verifies every block anyway, including the blocks a node builds itself. Every seal uses a new
seal key, so a node that asks for many seals can't make its farmer reuse a key.

> [!TIP]
> **With shards**
>
> The farmer also gives its node the shard membership commitments seed and the seal key commitments root of each farm.
> With them the node can compute which leaf shard a farm will be assigned to and follow that shard in time. The seed is
> secret, because it predicts the future assignments of the farm. So the farmer also trusts its node with the privacy
> of its assignments. See [Shard assignment].

## Terms

The pages of this chapter use these terms:

- **Farm:** an identity together with its plots and seal keys ([Farm identity and seal keys]). A farm is assigned to a
  leaf shard as a whole: all its sectors are on the same shard, whatever their history sizes. [Farming on many chains]
  explains why the size of a farm is limited.
- **Plot:** the disk space of a farm, divided into sectors ([Plotting]).
- **Sector:** up to `max_pieces_in_sector` pieces of archived history, encoded for one farm at one history size
  ([Plotting]).
- **Sector index:** the position of a sector in its farm ([Plotting]).
- **Sector ID:** the hash that everything about a sector is derived from ([Plotting]).
- **Farm commitments:** the shard membership commitments and seal key commitments of a farm. Their root is part of
  every sector ID of the farm ([Farm commitments]).
- **Seal keys:** the \\(2^{20} \\) one-time WOTS+C keys of a farm. Each of them seals at most one pre-seal hash
  ([Farm identity and seal keys]).
- **Solution range:** how close an audited chunk must be to the challenge to win. It is adjusted so that blocks are
  produced in about `slot_probability` of slots ([Auditing]).
- **Solution:** what proving produces. It proves that the farm stores a winning chunk of archived history in one of its
  sectors, and the block that carries it is sealed by that farm ([Proving]).

[Farming on many chains]: Sharding/Farming_on_many_chains.md
