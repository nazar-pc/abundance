# Shard hierarchy

Every shard has a [`ShardIndex`], a number of 20 bits. The index identifies the shard and also its place in the
hierarchy, so the parent of a shard follows from its index alone. Block headers, pieces and addresses all carry a shard
index, and none of them need a separate table of shards to make sense of it.

[`ShardIndex`]: /rust-docs/ab_core_primitives/shard/struct.ShardIndex.html

## Three levels

- **The beacon chain** has index 0. There is exactly one.
- **Intermediate shards** have the beacon chain as their parent. There can be up to 1023 of them.
- **Leaf shards** have an intermediate shard as their parent. Each intermediate shard can have up to 1023 of them.

The number of levels is fixed. The middle level exists because a parent includes the block headers of its children,
about 2.6 KB each, mostly solution and seal. Without it, the beacon chain would need the block headers of all leaf
shards. With it, each chain only has those of its own children.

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

An index with upper bits set and lower 10 bits of zero would be a leaf shard directly below the beacon chain, which
can't exist. These indices are called phantom shards. They have no blocks, so no address is ever allocated there, and
contracts can use addresses that start with such an index for values with a special meaning of their own.

## Addresses

An [`Address`] of a contract has 128 bits. The first 20 of them are the index of the shard on which the address was
allocated, and the other 108 bits are a number that the shard gives out. So shards allocate addresses without asking
each other, and two shards never allocate the same one. Wallets only have addresses on leaf shards, because only leaf
shards have transactions.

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
and the assignment of farms depend on it, so everyone who verifies a block has to use the same value.

[Parts of beacon chain headers]: ../Blocks.md#parts-of-beacon-chain-headers

The number of shards doesn't follow plotted space automatically. It only ever increases, by a decision of the community.
An increase spreads the same space over more shards, so each shard gets less, and a shard with too little space is easy
to attack. [How much space a leaf shard needs] derives how much space a leaf shard needs. With about 35 PiB for each, 1
EiB of plotted space is enough for \\( 1024 / 35 \approx 29 \\) leaf shards.

[How much space a leaf shard needs]: ../Security.md#how-much-space-a-leaf-shard-needs

<!-- TODO: describe how an increase of the number of shards gets into beacon chain headers, once it is decided -->

## The first block of a shard

Every node computes block 0 of a shard itself, from the shard index and the beacon chain block that created the shard.
Like the genesis block of the beacon chain, no farm produces it and it isn't verified like other blocks. The beacon
chain genesis block creates the shards that exist from the start.

Block 0 consists of:

- The slot, the Proof-of-Time outputs and the timestamp are the ones of the beacon chain block that created the shard.
- This beacon chain block is also the one it references (see [The beacon chain reference]).
- The rest is like in the [genesis block]: a placeholder solution, a seal of zero bytes, an empty body and no parent.

So block 0 is different for every shard, and block 1 follows the same rules as any other block. Block 1 can't reference
an older beacon chain block than block 0 does, so it has to wait until the block that created the shard is deep enough
to be referenced.

[The beacon chain reference]: Shard_blocks.md#the-beacon-chain-reference
[genesis block]: ../Blocks/Genesis_and_bootstrap.md#the-genesis-block

<!-- TODO: describe which beacon chain block creates a shard that is added later, once it is decided, and the initial
     state once it is specified -->
