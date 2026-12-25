# Consensus overview

Abundance uses Proof-of-Archival-Storage. The right to produce a block is won with disk space. That disk space is filled
with the archived history of the blockchain itself rather than with random data. [How/Consensus] explains why.

This page gives the mental model of the whole protocol in one place. It covers who takes part, what happens in every
slot, how blocks become history, and how history becomes the storage that wins the next blocks. Every step links to the
chapter that describes it in full.

[How/Consensus]: ../How/Consensus.md

## Roles

Three roles take part in consensus. They are logical units, not necessarily separate programs. A node and a farmer can
run in the same process, a farmer can be split into several processes in a cluster, and a timekeeper can run inside a
node.

**Farmer.** A farmer manages one or more farms. A farm has an identity and consists of one or more plots on disk. A plot
is divided into sectors, and each sector is filled with pieces of archived history (plotting). When a new slot arrives,
the farmer checks its sectors against the slot's challenge (auditing). When one of them qualifies, the farmer creates a
solution that proves it stores the piece (proving). If the node then builds a block with that solution, the farmer
seals the block with a one-time signature.

**Node.** A node verifies and imports blocks. It builds blocks with solutions its farmers send. It archives confirmed
blocks into segments. It stores the chain together with the segment and super segment headers that farmers and
verifiers need. The node is also the farmer's only source of information about the chain. The farmer trusts its node
by design and signs what the node asks it to sign without checking it (see [Farming]).

[Farming]: Farming.md

**Timekeeper.** A timekeeper runs the Proof-of-Time chain. This is a sequential computation that can't be
parallelized, and its outputs mark slots. Verifying Proof-of-Time doesn't need a timekeeper. Every node checks it using
the checkpoints that blocks carry.

## The consensus loop

The protocol is one loop that turns time and storage into blocks, and blocks back into storage:

```d2
...@src/prelude

direction: down

*.*.width: 150
*.*.height: 50

farmer: Farmer {
  near: top-right
  plot: "Plot pieces\ninto sectors" {top: 0; left: 20}
  audit: "Audit sectors" {top: 0; left: 210}
  prove: "Prove" {top: 0; left: 400}
  seal: "Seal the\npre-seal hash" {top: 0; left: 590}
}

node: Node {
  near: center-right
  super_segment: "Commit segments\nin a super segment" {top: 0; left: 20}
  challenge: "Derive the\nglobal challenge" {top: 0; left: 210}
  build: "Build a block\nfor slot S" {top: 0; left: 400}
  import: "Verify and\nimport" {top: 0; left: 590}
  archive: "Archive into\nsegments" {top: 80; left: 20}
  confirm: "Confirm an\nearlier block" {top: 80; left: 590}
}

timekeeper: Timekeeper {
  near: bottom-right
  pot: "Proof-of-Time\noutput of slot S"
}

timekeeper.pot -> node.challenge
node.challenge -> farmer.audit: "challenge"
farmer.audit -> farmer.prove
farmer.prove -> node.build: "solution"
node.build -> farmer.seal: "pre-seal hash"
farmer.seal -> node.import: "seal"
node.import -> node.confirm
node.confirm -> node.archive
node.archive -> node.super_segment
node.super_segment -> farmer.plot: "new history"
farmer.plot -> farmer.audit
```

Step by step:

1. **Slot.** Time is divided into slots of one second each. The timekeeper produces one Proof-of-Time output per slot.
   See [Slots] and [Proof-of-Time].
2. **Challenge.** The node derives the global challenge of the slot from its Proof-of-Time output and slot number. It
   sends the challenge to its farmers together with the current solution range. Nobody can know the challenge before
   the Proof-of-Time output of that slot is computed.
3. **Audit.** The farmer checks each of its sectors against the challenge. Each sector reads a small, challenge-chosen
   part of its plot. It looks for a chunk that is close enough to the challenge, within the solution range. The solution
   range is adjusted every `retarget_interval` blocks. The target is a block in about `slot_probability` of slots,
   planned to be 1 in 12, so a block about every 12 s. See [Auditing].
4. **Proving.** For a qualifying chunk, the farmer creates a solution. It contains a Proof-of-Space for the encoded
   record the chunk is in. It also contains proofs that the chunk belongs to a record of a segment of archived history.
   See [Proving].
5. **Block production and sealing.** The farmer has `block_authoring_delay` slots (currently 4) to answer. Call the
   slot of the challenge `S`. When Proof-of-Time reaches slot `S + block_authoring_delay`, the node builds a block for
   slot `S` on top of its best block. The block carries the Proof-of-Time output of slot `S` and the "future"
   Proof-of-Time output of slot `S + block_authoring_delay`. The node sends the hash of the header without the seal (the
   pre-seal hash) to the farmer. The farmer signs it with one of its farm's one-time seal keys. See
   [Block production and sealing].
6. **Verification and import.** Every block is verified before it is imported, including one the node built itself.
   Verification covers Proof-of-Time and its checkpoints, consensus parameters, the solution, the seal and the body.
   Import also recomputes the state root and checks it. See [Block verification].
7. **Confirmation.** When a block with block number `n` is added on top of the chain, block
   `n - block_confirmation_depth` is confirmed. With the planned value, that is 200 blocks below. See [Confirmation].
8. **Archiving.** Confirmed blocks are appended to the archived history and cut into recorded history segments of 128
   MiB. Each is erasure coded into an archived history segment of 256 pieces of a little over 1 MiB. The roots of new
   segments are included in the body of a later block. A segment whose last archived block is `n` appears in block
   `n + block_confirmation_depth + 1`. The genesis segment appears in block 1. See [Segments] and [Pieces].
9. **Super segments.** In the block that includes new segment roots, the beacon chain combines segment roots into a
   super segment. The super segment root is in the header of that block. A super segment gives every segment in it a
   global index. It also gives every piece a proof against the super segment root. See [Global history].
10. **Plotting, and back to the start.** Farmers plot pieces of the new history into their sectors on a deterministic
    [replot schedule]. Those sectors are audited in later slots. See [Plotting].

[Slots]: Slots.md
[Proof-of-Time]: Primitives/Proof_of_Time.md
[Auditing]: Farming/Auditing.md
[Proving]: Farming/Proving.md
[Block production and sealing]: Blocks/Block_production_and_sealing.md
[Block verification]: Blocks/Block_verification.md
[Confirmation]: Blocks/Confirmation.md
[Segments]: Archival_history/Segments.md
[Pieces]: Archival_history/Pieces.md
[Global history]: Archival_history/Global_history.md
[replot schedule]: Farming/Replot_schedule.md
[Plotting]: Farming/Plotting.md

<!-- TODO: describe how execution changes the state root once execution of transactions in blocks is specified -->

Blocks also carry time forward. Each block includes Proof-of-Time checkpoints, from the slot after the parent's future
slot up to and including its own future slot. Verifying them is many times faster than computing them, even on a single
CPU core. The checkpoints split a slot into independent parts, so the CPU can work on all of them at once with
pipelined AES instructions, and multiple cores can share the work too. A node can also continue the Proof-of-Time chain
from its best block. Every `entropy_injection_interval` blocks, entropy is injected into the Proof-of-Time chain. It is
derived from an earlier block's Proof-of-Time output and solution. This way the Proof-of-Time chain can't be computed
far in advance. See [Proof-of-Time in blocks].

[Proof-of-Time in blocks]: Blocks/Proof_of_Time_in_blocks.md

Each part of the loop prevents a different shortcut:

- Plots are encoded with a [Proof-of-Space] keyed by the sector and the position of the record in it. Answering a
  challenge from data that isn't on disk means recomputing that encoding within the authoring delay.
- Plotted data is archived history, which anyone can check against super segment roots. This makes the storage useful
  beyond consensus: the same pieces that win blocks are what keeps the history available, and anyone can retrieve them
  through the Distributed Storage Network (DSN).
- Proof-of-Time makes slots a sequential computation. More storage gives a farmer more chances per slot, but no way to
  try more slots.

[Proof-of-Space]: Primitives/Proof_of_Space.md

> [!TIP]
> **From Subspace**
>
> The loop of archiving, plotting, auditing and proving comes from Subspace, and so does the Proof-of-Time chain.
> Abundance commits to history with BLAKE3 Merkle trees instead of KZG. It seals blocks with hash-based one-time
> signatures instead of a farmer's signing key. It replaces random sector expiration with a deterministic replot
> schedule, and it adds sharding.

## Definitions used throughout

A few terms are used in every chapter before the chapter that explains them in full:

- **Block number:** the height of a block in its chain, nothing else. The genesis block has block number 0. A position
  relative to the best block is a `block_offset`. A position among forks at the same block number is a `fork_offset`.
- **Best block:** the block a node currently builds on and treats as the tip of its chain. The block built on top of it
  is the *next best block*.
- **`block_confirmation_depth`:** the depth at which a block is confirmed. When a block with block number `n` is built,
  block `n - block_confirmation_depth` is confirmed. So the largest possible reorg is `block_confirmation_depth - 1`
  blocks.
- **Confirmed:** a block that can't be replaced anymore. Blocks competing with a confirmed block are rejected. So all
  chains that can still be extended agree on every block up to the confirmed one. Such a block can be referred to by its
  block number alone. Confirmed blocks are what gets archived. Abundance says "confirmed", never "final" or
  "finalized".
- **Confirmed by the beacon chain:** an intermediate or leaf shard confirms its own blocks at
  `block_confirmation_depth`, from its own point of view. The beacon chain accepts them only after an additional
  `shard_confirmation_depth` beacon chain blocks. Until then it can still reject a fork of that shard. A node whose
  confirmed blocks end up on a fork that the beacon chain rejected can't continue on that chain. Its client for that
  chain has to be wiped and started again.

## What a block looks like

There are three kinds of blocks: beacon chain blocks, intermediate shard blocks and leaf shard blocks. They share most
of their structure. A simplified picture is below. The exact layouts are in the rustdoc of [`BeaconChainHeader`],
[`IntermediateShardHeader`], [`LeafShardHeader`] and the corresponding bodies.

| Part                 | Beacon chain                                                       | Intermediate shard              | Leaf shard                 |
|----------------------|--------------------------------------------------------------------|---------------------------------|----------------------------|
| Header prefix        | yes                                                                | yes                             | yes                        |
| Header result        | yes                                                                | yes                             | yes                        |
| Consensus info       | yes                                                                | yes                             | yes                        |
| Beacon chain info    |                                                                    | yes                             | yes                        |
| Child blocks root    | Intermediate shard blocks root                                     | Leaf shard blocks root          |                            |
| Consensus parameters | yes                                                                |                                 |                            |
| Seal                 | yes                                                                | yes                             | yes                        |
| Body                 | Own segments, intermediate shard blocks, Proof-of-Time checkpoints | Own segments, leaf shard blocks | Own segments, transactions |

[`BeaconChainHeader`]: /rust-docs/ab_core_primitives/block/header/struct.BeaconChainHeader.html
[`IntermediateShardHeader`]: /rust-docs/ab_core_primitives/block/header/struct.IntermediateShardHeader.html
[`LeafShardHeader`]: /rust-docs/ab_core_primitives/block/header/struct.LeafShardHeader.html

The parts contain the following:

- **Header prefix:** block number, shard index, timestamp, parent block root, and the Merkle Mountain Range root of
  ancestors.
- **Header result:** body root and state root.
- **Consensus info:** slot, Proof-of-Time output, future Proof-of-Time output, and the [solution].
- **Beacon chain info:** the number and root of the beacon chain block that a shard block references. Shard blocks take
  their time and consensus parameters from the beacon chain through it.
- **Child blocks root:** the root of the roots of the child shard blocks a block includes.
- **Consensus parameters:** solution range, slot iterations and number of shards, with optional changes and the super
  segment root.
- **Seal:** one-time WOTS+C signature of the pre-seal hash, with a proof of the seal key.

[solution]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html

The optional consensus parameters are present only in some beacon chain blocks:

- the next solution range, in a block at a retarget;
- a pending Proof-of-Time parameters change, from an entropy injection block until the slot iterations of a block
  include it;
- the super segment root, in a block that creates a super segment.

Blocks are identified by their block root. It is a Merkle root over the hashes of the header parts, so one part can be
proven with a short proof.

The header carries no public key. The seal is checked through the farm's commitments instead. They are an input to the
identity of the sector the solution came from. So a seal that doesn't belong to that farm makes the solution invalid
(see [Farm identity and seal keys] and [Farm commitments]). [Blocks] describes the structure in detail.

[Farm identity and seal keys]: Farming/Farm_identity_and_seal_keys.md
[Farm commitments]: Farming/Farm_commitments.md
[Blocks]: Blocks.md

<!-- TODO: link execution of transactions in blocks, rewards and networking once they are specified -->

## With shards

The design is a hierarchy of three levels of chains. The beacon chain is on top. Intermediate shards are below it, and
leaf shards are below those (see [How/Sharding]).

[How/Sharding]: ../How/Sharding.md

In each shard rotation a farm is assigned to one leaf shard at random. The leaf shard determines the intermediate shard
above it. There is only one beacon chain, so every farm can produce blocks there too. A farm doesn't register anywhere
or ask to be placed in a shard. Its leaf shard follows from its own shard membership commitments and entropy from
Proof-of-Time, and anyone can verify it. As far as we know, no other sharded design lets consensus participants join
shard chains this way, without permission. It is possible because of plotting: a farm makes its investment in storage up
front, before it farms and before it learns which shard it will be assigned to.

Shard blocks reference beacon chain blocks. Only beacon chain headers carry consensus parameters. Shards archive their
own history into local segments, and the roots of those segments go up to the beacon chain. The beacon chain accepts
them after an additional `shard_confirmation_depth` blocks. It then orders them globally in super segments. The
[Sharding] chapter describes all of this in detail.

[Sharding]: Sharding.md

## Reading guide

This part of the book is ordered so that each chapter only depends on the ones before it:

- **[Primitives]**: [Hashing and Merkle trees], [Erasure coding], [Proof-of-Space], [Proof-of-Time] and
  [One-time signatures], each described on its own. Later pages say how each is used. Skim them, or read them when a
  later page links to them.
- **[Slots]**: the Proof-of-Time chain, slots, challenges and the timekeeper.
- **[Archival history]**: how confirmed blocks become [Segments] and [Pieces], how super segments form
  [Global history], and [Retrieval and storage] of pieces.
- **[Farming]**: [Farm identity and seal keys], [Farm commitments], [Plotting], the [Replot schedule], [Auditing] and
  [Proving].
- **[Blocks]**: block structure, [Proof-of-Time in blocks], [Block production and sealing], [Block verification] and
  [Confirmation].
- **[Putting it together]**: where derived values come from, [Genesis and bootstrap], and [Security].
- **[Sharding]**: the [Shard hierarchy], [Shard blocks], [Shard assignment], [Farming on many chains] and
  [Sharded history], on top of the single-chain chapters.
- **[Parameters]** and **[Glossary]**: reference, to look things up as needed.

A reader who only wants the single-chain protocol can stop after "Putting it together". The Sharding chapter needs the
single-chain chapters and [How/Sharding].

[Primitives]: Primitives.md
[Hashing and Merkle trees]: Primitives/Hashing_and_Merkle_trees.md
[Erasure coding]: Primitives/Erasure_coding.md
[One-time signatures]: Primitives/One_time_signatures.md
[Archival history]: Archival_history.md
[Retrieval and storage]: Archival_history/Retrieval_and_storage.md
[Replot schedule]: Farming/Replot_schedule.md
[Putting it together]: Putting_it_together.md
[Genesis and bootstrap]: Putting_it_together/Genesis_and_bootstrap.md
[Security]: Putting_it_together/Security.md
[Shard hierarchy]: Sharding/Shard_hierarchy.md
[Shard blocks]: Sharding/Shard_blocks.md
[Shard assignment]: Sharding/Shard_assignment.md
[Farming on many chains]: Sharding/Farming_on_many_chains.md
[Sharded history]: Sharding/Sharded_history.md
[Parameters]: Parameters.md
[Glossary]: Glossary.md

## Terminology

The pages of this part use the names from the code and a few fixed terms:

- "Beacon chain", "intermediate shard" and "leaf shard" for the three levels. "Chain" covers all of them, and so does
  "shard": the beacon chain is the shard with index 0.
- "Farm" for an identity with its plots and seal keys. A farmer can manage several farms.
- "Confirmed" for blocks at `block_confirmation_depth`, never "final".
- "Block number" for height only, and `block_offset` and `fork_offset` as defined above.
- "Root" and "proof" for Merkle trees, not "commitment" and "witness". "Commitment" is reserved for farm commitments:
  the shard membership and seal key commitments of a farm.
- Parameters and other values by their names in the code, such as `block_authoring_delay` or `shard_rotation_interval`.
  Values are given only where they help, labelled "planned" where development chains use a different one, and
  "currently" where they may still change. All of them are in [Parameters].
