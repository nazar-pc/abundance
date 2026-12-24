# Sharding

In most blockchains every node processes every transaction. Adding nodes makes such a network more resilient, but not
faster: the whole network can only do what one node can do. The usual way to get more out of it is to require more
powerful machines, which leaves fewer people able to participate.

Abundance uses a stricter definition of a scalable blockchain: it can process more transactions as more participants
join. For that, participants must not all repeat the same work. Sharding splits the work between many chains, called
shards, and each participant follows only a few of them.

## What makes sharding hard

A shard has only a part of all participants, so attacking one shard takes less than attacking the whole network. An
attacker with a small share of all resources could move all of them into one shard and control it. So participants can't
be allowed to choose their shard.

Sharded blockchains that use Proof-of-Stake solve this with registration. Validators lock up tokens, the protocol keeps
a list of them and distributes them over shards. That gives up on permissionless participation, and the size of the list
limits how many participants the network can have.

Abundance assigns participants to shards at random without any registration. This is possible with
[Proof-of-Archival-Storage], because farmers make their investment up front. Filling a disk with encoded history takes a
lot of computation, and the encoding is tied to secret values the farmer committed to beforehand. These values and later
randomness from the chain decide the shard. A farmer who doesn't like the result has to encode everything again, and
gets another random shard. As far as we know, no other sharded blockchain assigns consensus participants without
registration.

[Proof-of-Archival-Storage]: Consensus.md#proof-of-archival-storage

The assignment has three properties:

- **Verifiable.** A block proves that the farm that produced it belongs to the shard.
- **Private.** Blocks say nothing about the shard of a farm until the farm produces a block itself. So an attacker can't
  learn from the chain which farms to disrupt to weaken a particular shard.
- **Temporary.** Farms move to other random shards at regular intervals. An attacker who gets lucky with one shard loses
  it again shortly after.

## The hierarchy

Shards form a tree with three levels:

```d2
...@src/prelude

beacon: "Beacon chain"
i1: "Intermediate shard"
i2: "Intermediate shard"
l1: "Leaf shard"
l2: "Leaf shard"
l3: "Leaf shard"
l4: "Leaf shard"

beacon -> i1
beacon -> i2
i1 -> l1
i1 -> l2
i2 -> l3
i2 -> l4
```

- **Leaf shards** process user transactions. All throughput comes from them.
- **Intermediate shards** collect the blocks of their leaf shards. They keep the beacon chain from having to follow
  every leaf shard.
- **The beacon chain** collects the blocks of intermediate shards. It keeps the time and the randomness for all shards,
  and it orders the history of individual shards into one global history.

Blocks of each level commit to the blocks of the level below with Merkle roots. So anything that happened on any shard
can be proven to someone who only knows the beacon chain. This lets shards use data from each other without following
each other.

There can be up to 1023 intermediate shards with up to 1023 leaf shards each, about a million in total. How many there
are depends on the size of the network: a shard is only as safe as the storage behind it, so more shards need more
storage.

## One network, not many chains

Shards are not independent blockchains that share a token or a bridge:

- **Every farm secures the whole hierarchy.** The same storage produces blocks on the beacon chain, on one intermediate
  shard and on one leaf shard. Splitting the network into shards doesn't split the security of the beacon chain.
- **All history is stored by all farmers.** Shards archive their own blocks, but farmers store pieces of the history of
  all shards. Once history is plotted, whether it survives doesn't depend on the farms assigned to the shard it came
  from.
- **Addresses are shared.** The address of a contract says which shard it was created on, and it is unique across all
  shards.

A side effect helps small farmers: on a leaf shard, a farm competes only with the farms of the same shard. With 100 leaf
shards it produces blocks on its leaf shard about 100 times as often as on the beacon chain. This makes pools less
useful, the more so the larger the network gets.

The [Sharding] chapter describes how all of this works.

[Sharding]: ../Consensus/Sharding.md
