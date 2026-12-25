# Consensus overview

Abundance uses Proof-of-Archival-Storage. The right to produce a block is won with disk space. That disk space is filled
with the archived history of the blockchain itself rather than with random data. [How/Consensus] explains why.

This page gives the mental model of the whole protocol in one place: who takes part, what happens in every slot, how
blocks become history, and how history becomes the storage that wins the next blocks. Every step links to the page that
describes it in full.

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

## Terms

A few terms are used on all pages:

- **Chain and shard:** every chain is a shard. The beacon chain is the shard with index 0.
- **Block number:** the height of a block in its chain. The genesis block has block number 0.
- **Best block:** the block a node treats as the tip of its chain and builds on.
- **Confirmed:** a block that can't be replaced anymore, because it is at least `block_confirmation_depth` blocks below
  the best block. All chains that can still be extended contain the same confirmed blocks.
- **Parameters** have the same names as in the code, such as `block_authoring_delay`. Values are labelled "planned"
  where development chains use a different one, and "currently" where they may still change.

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
3. **Audit.** The farmer checks each of its sectors against the challenge. The challenge selects a small part of each
   sector, and the farmer looks there for a chunk that is close enough to the challenge, within the solution range. The
   solution range is adjusted every `retarget_interval` blocks. The target is a block in about `slot_probability` of
   slots, planned to be 1 in 12, so a block about every 12 s. See [Auditing].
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
7. **Confirmation.** When block `n` is added on top of the chain, block `n - block_confirmation_depth` is confirmed,
   planned to be 200 blocks below. See [Confirmation].
8. **Archiving.** Confirmed blocks are appended to the archived history and cut into recorded history segments of 128
   MiB. Each is erasure coded into an archived history segment of 256 pieces of a little over 1 MiB. The roots of new
   segments are included in the body of the next block. See [Segments] and [Pieces].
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

Blocks also carry time forward. Each block includes checkpoints of the Proof-of-Time chain, so a node can check the
chain without computing it. Every `entropy_injection_interval` blocks, entropy from an earlier block is mixed into the
chain, so that nobody can compute it far in advance. See [Proof-of-Time in blocks].

[Proof-of-Time in blocks]: Blocks/Proof_of_Time_in_blocks.md

Each part of the loop prevents a different shortcut:

- Plots are encoded with a [Proof-of-Space] keyed by the sector and the position of the record in it. Answering a
  challenge from data that isn't on disk means recomputing that encoding in every slot.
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

## With shards

This page describes the beacon chain. Below it are intermediate shards, and below those are leaf shards, which process
user transactions. The same farms produce blocks on all three levels with the same plots. In each shard rotation, a farm
is assigned to a random leaf shard, and with it to the intermediate shard above. Nobody registers anywhere, and anyone
can verify the assignment. [How/Sharding] explains why the design looks like this, and the [Sharding] chapter how it
works.

[How/Sharding]: ../How/Sharding.md
[Sharding]: Sharding.md

<!-- TODO: link execution of transactions in blocks, rewards and networking once they are specified -->

## Reading guide

Each chapter builds on the ones before it. [Primitives] can also be skimmed, and read when a later page links to it. The
description of the single-chain protocol is complete before [Sharding]. [Parameters] and [Glossary] are for looking
things up.

[Primitives]: Primitives.md
[Parameters]: Parameters.md
[Glossary]: Glossary.md
