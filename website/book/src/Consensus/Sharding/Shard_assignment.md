# Shard assignment

Space has to be spread over shards at random. If farms could choose their shard, an attacker with a small share of all
space could put all of it into one shard and control that shard. This page describes how farms are assigned to shards.
The assignment is permissionless: there is no registration and no list of farms anywhere. Each farm computes its own
shard, and anyone can check it when the farm produces a block.

A farm is assigned to a leaf shard. The parent of the leaf shard is its intermediate shard. Assigning both at once means
that a node follows only two chains per farm in addition to the beacon chain, and the two belong together. The beacon
chain is open to all farms.

## How the shard is derived

The leaf shard of a farm follows from three values:

- **Farm commitments root:** the root that the farm fixed before plotting. It is an input to the sector ID of every
  sector of the farm (see [Farm commitments]).
- **Shard membership commitment:** a secret value that the farm reveals in its solutions. There is one for each
  rotation, and the farm commitments root commits to all of them.
- **Shard membership entropy:** the same value for all farms in a rotation, the Proof-of-Time output of the slot of an
  earlier beacon chain block.

[Farm commitments]: ../Farming/Farm_commitments.md

They are combined in a keyed BLAKE3 hash with the farm commitments root as the key
([`NumShards::derive_shard_index()`]):

```text
hash = keyed_hash(
    farm_commitments_root,
    shard_membership_commitment ‖ shard_membership_entropy
)
position = hash % leaf_shards
```

The hash is taken as a 256-bit little-endian integer, and `leaf_shards` is the total number of leaf shards. The position
is an index into the list of all leaf shards, sorted by the number of the intermediate shard first and by the number of
the leaf shard below it second:

```text
intermediate_shard = position / leaf_shards_per_intermediate_shard + 1
leaf_shard = position % leaf_shards_per_intermediate_shard + 1
shard_index = leaf_shard · 1024 + intermediate_shard
```

Every leaf shard is equally likely.

[`NumShards::derive_shard_index()`]: /rust-docs/ab_core_primitives/shard/struct.NumShards.html#method.derive_shard_index

Each input is needed:

- Without the commitment, anyone could compute the shard of a farm as soon as they know its root, and the first block of
  a farm gives that away.
- Without the entropy, a farm would know all its future shards before it plots. It could try many roots and plot with
  one that ends up in the right shard at the right time.
- Without the root as the key, two farms with the same shard membership commitments would always be in the same shard.
  An attacker could give all its farms the same ones and move them around together.

## Rotations

All farms are assigned again in every shard rotation. Rotations are counted in beacon chain blocks. Each one after
rotation 0 lasts `shard_rotation_interval` blocks, planned to be 360, about 72 minutes. The entropy for rotation
`shard_rotation_index` comes from beacon chain block `shard_rotation_index · shard_rotation_interval`, and the rotation
starts `shard_rotation_delay` blocks after it. For rotation 3, with the planned delay of 200 blocks:

```d2
...@src/prelude

grid-rows: 1
grid-gap: 60

source: "Block 1080\nprovides the entropy"
start: "Block 1280\nrotation 3 starts"
next_source: "Block 1440\nprovides the entropy\nof rotation 4"
end: "Block 1640\nrotation 4 starts"

source -> start -> next_source -> end
```

Two things happen during the delay. The block that provides the entropy is confirmed, so all chains that can still be
extended agree on the assignments. And nodes of farms have time to join the shards of the next rotation.

Rotation 0 has no such delay. Its entropy comes from the genesis block, and it lasts until rotation 1 starts,
`shard_rotation_interval + shard_rotation_delay` blocks.

Blocks of all chains use the same rotation. A shard block uses the one that applies to the beacon chain block right
after the block it references (see [The beacon chain reference]).

[The beacon chain reference]: Shard_blocks.md#the-beacon-chain-reference

Frequent rotations limit how long an unlucky assignment lasts: if an attacker gets too much of a shard by chance, that
ends with the rotation. But every rotation makes nodes join other shards, and an interval has to be long compared to the
time that takes.

## Why a farm can't choose its shard

The farm commitments root fixes the shard membership commitments of all rotations, and it is a part of every sector ID
(see [The farm commitments root]). So a farm that wants another shard has to plot again from the beginning, and it gets
a random shard in every rotation again.

An attacker can create many identities without plotting them, and look for one that will be in the right shard. This
only works for a rotation whose entropy is already known, and from the next rotation on the shard of that farm is random
like any other. With the planned values, the entropy becomes known 560 blocks before the rotation ends, less than two
hours. In that time, the attacker has to plot the selected farms. For a majority in the leaf shard, they have to make up
the difference between the attacker's space and the space of honest farms there. With 35 PiB in a leaf shard, 70% of it
honest (see [How much space has to be honest]), that is about \\( 0.7 \cdot 35 - 0.3 \cdot 35 = 14 \\) PiB, and the next
rotation needs as much again.

[The farm commitments root]: ../Farming/Farm_commitments.md#the-farm-commitments-root
[How much space has to be honest]: ../Putting_it_together/Security.md#how-much-space-has-to-be-honest

In rotation 0, there is no time limit. Its entropy is known before the first farm is plotted, so every farm can select
its shard for rotation 0. From rotation 1 on, assignments are random.

## What others learn

The first block of a farm in a rotation shows everyone which shard the farm is in until the rotation ends. It also shows
where the farm was in earlier rotations, but not where it will be in the next one (see
[Which value a rotation reveals]). So the chain doesn't tell an attacker which farms will be in a shard, and which ones
to take offline to weaken it.

[Which value a rotation reveals]: ../Farming/Farm_commitments.md#which-value-a-rotation-reveals

## Following the shard

A farm can only produce blocks on chains that its node follows. The farmer gives its node the values it needs to derive
the shard, the seed of the shard membership commitments and the root of the seal key commitments of each farm (see
[The farmer and its node]). As soon as the node has the block that provides the entropy, it computes the shard of each
farm in the next rotation. It has `shard_rotation_delay` blocks to join the leaf shard and its intermediate shard, about
40 minutes with the planned values. It follows the shards of the current rotation until that rotation ends, so with the
planned values it follows both during 200 of every 360 blocks.

[The farmer and its node]: ../Farming.md#the-farmer-and-its-node

Each farm is assigned on its own, so the number of shards that a node follows grows with the number of its farms. So a
farmer runs a second farm only when the first one can't get any larger.

## How the shard is checked

A verifier derives the leaf shard of the farm for every block. The solution reveals the shard membership commitment, the
farm commitments root is recomputed from the solution and the seal (see [How verifiers get the roots]), and the entropy
comes from the beacon chain. The result is compared as a part of the solution check:

- on a leaf shard block, it must be the shard of the block;
- on an intermediate shard block, its parent must be the shard of the block;
- on a beacon chain block, any shard is accepted.

[How verifiers get the roots]: ../Farming/Farm_commitments.md#how-verifiers-get-the-roots
