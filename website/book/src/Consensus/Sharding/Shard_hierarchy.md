# Shard hierarchy

Every shard has a [`ShardIndex`], a number of 20 bits. The index identifies the shard and also its place in the
hierarchy, so the parent of a shard follows from its index alone. Block headers, pieces and addresses all carry a shard
index, and none of them need a separate table of shards to make sense of it.

[`ShardIndex`]: /rust-docs/ab_core_primitives/shard/struct.ShardIndex.html

## Three levels

- **The beacon chain** has index 0. There is exactly one.
- **Intermediate shards** have the beacon chain as their parent. There can be up to 1023 of them.
- **Leaf shards** have an intermediate shard as their parent. Each intermediate shard can have up to 1023 of them.

The number of levels is fixed. The middle level exists because of the size of block headers. A leaf shard block header
is about 2.6 KB, mostly because of the solution and the seal. A chain that includes the block headers of its child
shards can only have so many children. With one level of shards, the beacon chain would need the block headers of all of
them. With two levels, it has those of intermediate shards only, and each intermediate shard has those of its own leaf
shards.

## Shard indices

The lowest 10 bits of an index are the number of the intermediate shard, from 1 to 1023. The upper 10 bits are the
number of the leaf shard below it, from 1 to 1023, or 0 for the intermediate shard itself:

| Shard                                     | Upper 10 bits | Lower 10 bits | Shard index             |
|-------------------------------------------|---------------|---------------|-------------------------|
| Beacon chain                              | 0             | 0             | 0                       |
| Intermediate shard 1                      | 0             | 1             | 1                       |
| Intermediate shard 2                      | 0             | 2             | 2                       |
| First leaf shard of intermediate shard 1  | 1             | 1             | \\( 1024 + 1 = 1025 \\) |
| Second leaf shard of intermediate shard 1 | 2             | 1             | \\( 2048 + 1 = 2049 \\) |
| First leaf shard of intermediate shard 2  | 1             | 2             | \\( 1024 + 2 = 1026 \\) |

The parent of a leaf shard is the shard whose index is the lower 10 bits of its index. The indices of existing shards
stay the same when shards are added, whether the new ones are intermediate shards or leaf shards.

### Phantom shards

An index with upper bits set and lower 10 bits of zero would be a leaf shard directly below the beacon chain. No block
can exist with such an index. But the index is a valid number, and an address can start with it, so these indices have a
name: phantom shards.

No wallet will ever have an address on a phantom shard, just like on the beacon chain and on intermediate shards. So
contracts can use these addresses for values with a special meaning of their own.

## Addresses

An [`Address`] of a contract has 128 bits. The first 20 of them are the index of the shard on which the address was
allocated, and the other 108 bits are a number that the shard gives out. So shards allocate addresses without asking
each other, and two shards never allocate the same one.

The two parts are written in opposite directions. The first bit of the address is the least significant bit of the shard
index, and the last bit is the least significant bit of the number within the shard. Both numbers are small for a long
time, so their zeros meet in the middle. The text form leaves them out, which keeps addresses short.

[`Address`]: /rust-docs/ab_core_primitives/address/struct.Address.html

## The number of shards

[`NumShards`] has two numbers: how many intermediate shards there are, and how many leaf shards each of them has. It is
the same number of leaf shards for every intermediate shard. Intermediate shards are numbered from 1 without gaps, and
so are the leaf shards of each of them. So these two numbers define the whole hierarchy.

[`NumShards`]: /rust-docs/ab_core_primitives/shard/struct.NumShards.html

Every beacon chain block header carries `NumShards` (see [Parts of beacon chain headers]). The solution ranges of shards
and the assignment of farms depend on it, so everyone who verifies a block has to use the same value. A beacon chain
block whose header has another value than its parent is rejected.

[Parts of beacon chain headers]: ../Blocks.md#parts-of-beacon-chain-headers

The number of shards doesn't follow plotted space automatically. It only ever increases, by a decision of the community.
An increase spreads the same space over more shards, so each shard gets less, and a shard with too little space is easy
to attack. [How much space has to be honest] derives how much space a leaf shard needs. With about 35 PiB for each, 1
EiB of plotted space is enough for \\( 1024 / 35 \approx 29 \\) leaf shards.

[How much space has to be honest]: ../Putting_it_together/Security.md#how-much-space-has-to-be-honest

<!-- TODO: describe how an increase of the number of shards gets into beacon chain headers, and how new shards start,
     once it is decided -->
