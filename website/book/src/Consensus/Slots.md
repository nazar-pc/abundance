# Slots

Slots are not measured with clocks. The protocol counts Proof-of-Time outputs instead. One evaluation of the
[Proof-of-Time] function is one slot. The output of each slot is the seed of the next one, so the slots form a single
chain of sequential computation. Slot 1000 can only be computed after the 999 slots that precede it.

[Proof-of-Time]: Primitives/Proof_of_Time.md

This page describes that chain by itself: how it starts, how slots are numbered, who computes it and how a node keeps
its view of it. [Proof-of-Time in blocks] describes how blocks carry the chain and inject entropy into it.

[Proof-of-Time in blocks]: Blocks/Proof_of_Time_in_blocks.md

> [!TIP]
> **From Subspace**
>
> Slots, external entropy at genesis and the role of timekeepers come from Subspace. Abundance puts the external
> entropy into the genesis block as its Proof-of-Time output, so the chain starts from the genesis block like from any
> other block. It also derives the global challenge directly from the Proof-of-Time output and the slot number, without
> the intermediate "global randomness" value of Subspace.

## The Proof-of-Time chain

The chain is defined by the output of slot 0 and a number of iterations per slot, `slot_iterations`. Computing it works
like this:

1. Start with slot number 0 and its output, which the genesis block carries (see [The genesis block]).
2. The seed of the next slot is the output of this slot, taken as it is. Both are 16 bytes.
3. Increase the slot number by one.
4. Evaluate Proof-of-Time on the seed with `slot_iterations` iterations. This gives eight checkpoints. The last one is
   the output of the slot. Go to step 2.

[The genesis block]: #the-genesis-block

```d2
...@src/prelude

direction: right

entropy: "external entropy"
s0: "slot 0 output\n(genesis block)"
s1: "slot 1 output"
s2: "slot 2 output"
dots: "…" {style.stroke-width: 0; style.fill: transparent}

entropy -> s0: "hash"
s0 -> s1 -> s2 -> dots
```

Each arrow that ends at a slot output is one Proof-of-Time evaluation of `slot_iterations` iterations.

Step 2 has one exception. Every `entropy_injection_interval` blocks, a block schedules entropy to be mixed into the
chain at a later slot. The entropy is derived from an earlier block, including its solution. The slot is a fixed number
of slots after the slot of the block that schedules it. At that slot the seed is the BLAKE3 hash of the entropy and the
previous output, truncated to 16 bytes.

Without injection, the whole chain would follow from the output of slot 0. A timekeeper with a faster CPU than everyone
else would then get further ahead the longer the chain runs. With injection, the chain depends on blocks. Nobody knows
at which slot the entropy enters before the block that schedules it exists. So nobody can compute the chain past that
slot in advance. [Proof-of-Time in blocks] describes the schedule.

The output of a slot can't be known before the slot is computed. That makes it a source of randomness. The output and
the slot number are hashed into the slot's global challenge: the BLAKE3 hash of the output followed by the slot number
as 8 little-endian bytes ([`derive_global_challenge()`]). Farms audit their sectors against it (see [Auditing]).

[`derive_global_challenge()`]: /rust-docs/ab_core_primitives/pot/struct.PotOutput.html#method.derive_global_challenge
[Auditing]: Farming/Auditing.md

## Slot numbers

Slot numbers ([`SlotNumber`]) are 64-bit integers that count Proof-of-Time evaluations. The genesis block has slot 0.
Its output is not evaluated, it comes from external entropy. The first evaluation, from the output of slot 0, is slot 1.
Slot `s + 1` is always computed from the output of slot `s`.

[`SlotNumber`]: /rust-docs/ab_core_primitives/pot/struct.SlotNumber.html

Every block claims one slot, and its slot must be higher than its parent's. Most slots have no block: the solution
range is set so that a block is produced in about `slot_probability` of slots. A block for slot `s` also carries the
output of slot `s + block_authoring_delay`, its future slot. So it can be produced only once the chain has reached that
slot. This gives every farm `block_authoring_delay` slots to create its solution. A farm that proves faster gains
nothing over one that finishes within that time (see [Block production and sealing]).

[Block production and sealing]: Blocks/Block_production_and_sealing.md

## Slot iterations

A slot is meant to take one second. `slot_iterations` is chosen so that it takes about that long on the fastest CPUs
available (see [Proof-of-Time] for the planned value). The protocol does not check this against any clock. A timekeeper
on a slower CPU takes longer for each slot. Wall-clock time enters consensus only through block timestamps, described
below.

`slot_iterations` is a consensus parameter. Its value at genesis is in the genesis block. Every beacon chain block
header carries the value that applies to the slot after its parent's slot ([`BlockHeaderFixedConsensusParameters`]). A
new value can take effect only at a slot where entropy is injected. The block that schedules the injection also
carries the number of iterations from that slot on ([`PotParametersChange`]).

[`BlockHeaderFixedConsensusParameters`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderFixedConsensusParameters.html
[`PotParametersChange`]: /rust-docs/ab_core_primitives/pot/struct.PotParametersChange.html

<!-- TODO: describe how `slot_iterations` increases once the mechanism is decided, only an increase is planned -->

## The genesis block

The genesis block carries the output of slot 0 in its header. It is both its Proof-of-Time output and its future
Proof-of-Time output, because the future slot of the genesis block is its own slot. The output is the first 16 bytes of
the BLAKE3 hash of the external entropy ([`PotOutput::from_external_entropy()`]). From there, the chain continues from
the genesis block like from any other block: the seed of slot 1 is the output of slot 0.

[`PotOutput::from_external_entropy()`]: /rust-docs/ab_core_primitives/pot/struct.PotOutput.html#method.from_external_entropy

External entropy is a value that nobody can know until shortly before launch, the same for every node. Subspace launches
used the hash of a Bitcoin block at an agreed height, and the same is planned here. The software and the rest of the
chain specification are known days or weeks before launch. Entropy from blocks is first injected only after a number of
blocks exist, because the entropy comes from an earlier block. Without external entropy, the first slots would follow
from values known long in advance. Someone could compute them ahead of everyone else and see their challenges early.
With it, nobody can start computing the chain before the entropy exists.

The genesis header contains the output, so the genesis block root commits to the external entropy. Farm commitments
are bound to the genesis root (see [Farm commitments]). So nothing can be plotted for the chain before the entropy is
known either. Every farm starts plotting at launch, from zero plotted space, which is what the initial solution range
is chosen for (see [Genesis and bootstrap]).

[Farm commitments]: Farming/Farm_commitments.md
[Genesis and bootstrap]: Putting_it_together/Genesis_and_bootstrap.md

Every node must use the same external entropy. A different value gives a different genesis block, and so a different
chain.

## Timekeepers

A timekeeper computes the chain: it evaluates one slot after another, without pause. Each step depends on the previous
one, so it needs one CPU core with the highest possible clock frequency, dedicated to this work.

The output depends only on the seed and `slot_iterations`. Nothing secret is involved, and nothing is signed. Two
timekeepers that start from the same seed compute exactly the same outputs. So timekeepers don't compete with each
other, and a proof is equally valid whoever computed it. A timekeeper with a faster CPU sees outputs earlier than
others. [Security] analyzes how much that matters.

[Security]: Putting_it_together/Security.md

Many timekeepers are expected on the network. Only the fastest of them determines how soon outputs are known. Slower
ones are still useful as backups: without slots the protocol stalls, so the chain must keep going if the fastest
timekeepers stop.

Other nodes don't need to compute the chain. They check checkpoints instead, which takes a fraction of the time (see
[Proof-of-Time]). Checkpoints a node has checked are as good as ones it computed: the node can move its view of the
chain forward with them. Beacon chain blocks carry the checkpoints of all slots up to their future slot. So a node that
imports blocks can always check the chain up to the future slot of its best block.

## Following the best block

A node keeps a local Proof-of-Time state: the inputs of the next slot it expects. These are the slot number,
`slot_iterations` and the seed. A timekeeper proves from this state. A checked output for the expected slot moves it
forward.

Forks can schedule injections at different slots, so their chains can differ after an injection slot. The local state
therefore follows the node's best block. Each block carries the output of its future slot. When the best block changes,
the state is re-anchored to this output and to any parameter change the block schedules. If the node followed a
different chain, it switches to the block's chain, and proofs for the old chain are no longer used.
[Proof-of-Time in blocks] describes this in detail.

When a node starts, it initializes the state from its best block. On a new chain that is the genesis block, and the
next slot is slot 1, whose seed is the output of slot 0.

### Proof-of-Time reorgs

The local state can be on a different chain than the one the best block carries. The best block may have changed to a
fork with a different injection slot. Or the node may have been behind the rest of the network, after a restart for
example. Blocks decide which chain a node follows: only a new best block moves the local state to a different chain.
Any other output, such as one from the node's own timekeeper, moves the state forward only if it is for exactly the
next slot the state expects.

A timekeeper that finds out it is on the wrong chain loses the slot it is computing. To keep that loss small, it starts
proving on the new chain right away, before the outputs that lead to it are checked, and keeps proving the current
chain at the same time. Once the check succeeds, the new chain becomes the active one, and the old one is dropped. If
the check fails, the work on the new chain is discarded. This needs at least two proving engines running at the same
time. Being slower than the rest of the network can't be fixed this way: such a timekeeper falls behind again.

<!-- TODO: describe how timekeepers learn about other chains once networking is decided, optimistic reorgs are planned
     but not implemented yet -->

## Block timestamps

Every block header has a timestamp: Unix time in milliseconds ([`BlockTimestamp`]). Two rules apply:

- The timestamp must be greater than the parent block's timestamp.
- The timestamp must not be more than `max_block_timestamp_drift` (currently 30 s) ahead of the local clock of the node
  that verifies the block.

[`BlockTimestamp`]: /rust-docs/ab_core_primitives/block/struct.BlockTimestamp.html

Nothing else is checked. The timestamp is not compared with the slot number, and a timestamp in the past is accepted as
long as it is after the parent's. Consensus doesn't use timestamps for anything else: the order of blocks and the time
between them come from slots. So timestamps only need to be roughly right.

> [!TIP]
> **With shards**
>
> Intermediate and leaf shard headers carry a slot, its Proof-of-Time output and the future Proof-of-Time output, like
> beacon chain headers. Their headers carry no `slot_iterations` and their bodies carry no checkpoints. Each shard block
> references a beacon chain block and uses beacon chain time. See [Shard blocks].

[Shard blocks]: Sharding/Shard_blocks.md

## Implementation notes

The crate [`ab-client-proof-of-time`] contains the client side of the chain:

- [`PotVerifier`] checks checkpoints and remembers recent results by seed and number of iterations. A slot that several
  blocks carry is checked once. When it has no checkpoints for a slot, it can compute the slot instead.
- [`PotState`] holds the local state described above.
- [`Timekeeper`] runs the proving loop on a dedicated thread.

[`ab-client-proof-of-time`]: /rust-docs/ab_client_proof_of_time/index.html
[`PotVerifier`]: /rust-docs/ab_client_proof_of_time/verifier/struct.PotVerifier.html
[`PotState`]: /rust-docs/ab_client_proof_of_time/source/state/struct.PotState.html
[`Timekeeper`]: /rust-docs/ab_client_proof_of_time/source/timekeeper/struct.Timekeeper.html

The types of the chain ([`PotSeed`], [`PotOutput`], [`SlotNumber`] and others) are in [`ab_core_primitives::pot`].

[`PotSeed`]: /rust-docs/ab_core_primitives/pot/struct.PotSeed.html
[`PotOutput`]: /rust-docs/ab_core_primitives/pot/struct.PotOutput.html
[`ab_core_primitives::pot`]: /rust-docs/ab_core_primitives/pot/index.html
