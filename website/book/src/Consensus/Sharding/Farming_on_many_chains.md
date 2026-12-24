# Farming on many chains

A farm produces blocks on three chains with the same plot: on the beacon chain, on its intermediate shard and on its
leaf shard. If each chain needed its own plots, splitting the network into shards would split its space, and leave the
beacon chain with a small part of it.

This page describes how one solution is used on several chains, why the size of a farm is limited, and what shards mean
for seal keys. It builds on [Auditing] and [Shard assignment].

[Auditing]: ../Farming/Auditing.md
[Shard assignment]: Shard_assignment.md

## One audit for three chains

All chains use the slots and challenges of the same Proof-of-Time chain. A farm audits its sectors once per slot, and
the solution distance of a chunk is the same number for every chain. Only the solution range is different:

```text
intermediate_shard_range = solution_range · intermediate_shards
leaf_shard_range = solution_range · leaf_shards
```

`solution_range` is the solution range of the beacon chain. It is set for all plotted space, so that about
`slot_probability` of slots have a solution (see [The solution range]). `leaf_shards` is the total number of leaf
shards. On average, each of them has one part in `leaf_shards` of all space, and a range that is wider by the same
factor makes up for it. The same goes for intermediate shards. So every chain has about the same number of blocks, one
every 12 s with the planned values.

[The solution range]: ../Farming/Auditing.md#the-solution-range

The ranges are nested. A chunk within the range of the beacon chain is also within the range of the intermediate shard,
and that one is within the range of the leaf shard. So a farm audits with the widest range, that of leaf shards. With 10
intermediate shards and 10 leaf shards below each, a farm finds solutions for its leaf shard 100 times as often as for
the beacon chain. One in 10 of them is also valid on the intermediate shard, and one in 100 on all three chains.

A solution that is valid on several chains gives a block on each of them, all for the same slot. These are different
blocks with different pre-seal hashes, so the farm seals each of them with another seal key. None of them depends on the
others, and each is accepted or replaced on its own chain.

## Shards have no solution range of their own

The solution range of the beacon chain follows plotted space, because it is adjusted every `retarget_interval` blocks.
Intermediate and leaf shards don't adjust anything. A shard with more space than average has faster blocks, and one with
less space has slower blocks.

An adjustment wouldn't help. With 290 full farms per leaf shard, as many as it needs to be safe (see
[How much space has to be honest]), the space of a leaf shard typically differs from the average by
\\( 1 / \sqrt{290} \approx 0.06 \\), about 6%. A shard can only measure its space by the pace of its blocks, and blocks
come at random. After 180 blocks, half a rotation, the measurement is off by \\( 1 / \sqrt{180} \approx 0.07 \\), about
7%, which is more than the difference it should correct. In the next rotation the farms of the shard are others, so the
differences even out over time.

A single range also keeps shards simple to verify. Everything needed to check a solution on a shard comes from the
beacon chain.

[How much space has to be honest]: ../Putting_it_together/Security.md#how-much-space-has-to-be-honest

## Why the size of a farm is limited

All sectors of a farm are assigned to a shard together. So the size of a farm is the amount of space that moves between
shards at once. If it had no limit, an attacker could put all its space into a single farm. This farm would be far
larger than the space of all other farms in a shard, and it would control whichever shard it is assigned to.

Two rules limit it:

- A sector index has 16 bits, so a farm has at most \\( 2^{16} \\) sectors with different indices. With the planned
  `max_pieces_in_sector` of 1000, that is about 64 TiB, or up to about 123 TiB if a farm stores as many chunks per
  record as it can (see [Choosing among proofs]).
- For each sector index, only one history size is valid at a time (see [Replot schedule]). Without this rule, a farm
  could plot the same index at many history sizes. Each of them would be another sector, and all of them would be on the
  same shard.

Everything else that goes into a sector ID also decides the shard, through the farm commitments root. So there is no way
to get more sectors on the same shard.

[Replot schedule]: ../Farming/Replot_schedule.md
[Choosing among proofs]: ../Putting_it_together/Security.md#choosing-among-proofs

The limit is a compromise. The amount of space a leaf shard needs to be safe is proportional to the size of the largest
farms: more and smaller farms make shards more alike. So smaller farms would allow more shards for the same space. But a
node follows the shards of all its farms. With a limit of 16 TiB, a farmer with 64 TiB would have four farms, and the
node would follow up to four leaf shards and four intermediate shards instead of one of each. During more than half of
each rotation it is up to twice as many, because the node joins the shards of the next rotation in advance (see
[Following the shard]).

[Following the shard]: Shard_assignment.md#following-the-shard

## Seal keys

A farm has \\( 2^{20} \\) seal keys, and each block uses one of them (see [Farm identity and seal keys]). With many leaf
shards, a farm produces almost all of its blocks on its leaf shard. How many depends on its part of the space there.
With a block every 12 s, a shard has 7200 blocks a day:

```text
leaf_shard_blocks_per_day = 7200 · farm_space / space_per_leaf_shard
```

A farm of 64 TiB on leaf shards with 35 PiB each produces about 13 of them, and its seal keys last for more than 200
years. They run out faster while the network is small. With 1 PiB per leaf shard, the same farm produces 450 blocks a
day, and its keys last for about six years. If that is the whole network with a single leaf shard, the solution ranges
of all three chains are equal. Then every solution takes three keys, and they last for about two years.

[Farm identity and seal keys]: ../Farming/Farm_identity_and_seal_keys.md
