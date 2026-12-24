# Proof-of-Time in blocks

The Proof-of-Time chain by itself is described in [Slots]. Blocks add two things to it. First, beacon chain blocks
carry checkpoints of the chain. So every slot output that a block uses can be checked from blocks alone, without
computing the chain. Second, blocks feed entropy back into the chain, so that its future slots depend on the blockchain
and not only on the output of slot 0.

[Slots]: ../Slots.md

> [!TIP]
> **From Subspace**
>
> The future Proof-of-Time output, the checkpoint coverage and the injection schedule come from Subspace, with the
> same current values. Subspace carries the checkpoints in a block justification, which the block hash doesn't cover.
> Abundance puts them in the block body, so the block root commits to them.

## Future Proof-of-Time

The consensus info of every block header ([`BlockHeaderConsensusInfo`]) contains three values that tie the block to
the Proof-of-Time chain:

- `slot`: the slot `s` the block claims;
- `proof_of_time`: the output of slot `s`, from which the global challenge of the solution is derived;
- `future_proof_of_time`: the output of slot `s + block_authoring_delay`, the block's future slot.

[`BlockHeaderConsensusInfo`]: /rust-docs/ab_core_primitives/block/header/struct.BlockHeaderConsensusInfo.html

A block can be built only once the chain has reached its future slot, which gives farms time to prove (see
[Slot numbers]). The future output is also where the chain continues after the block. The next block's checkpoints
start after it, and so does a node that follows the block (see [Finding the next slot input]). The genesis block is the
one exception: its future slot is its own slot, slot 0 (see [The genesis block]).

[Slot numbers]: ../Slots.md#slot-numbers
[Finding the next slot input]: #finding-the-next-slot-input
[The genesis block]: ../Slots.md#the-genesis-block

## Checkpoint coverage

Checkpoints let a node check the chain without computing it (see [Timekeepers]). The body of a beacon chain block
([`BeaconChainBody`]) carries one set of eight checkpoints ([`PotCheckpoints`]) for every slot after its parent's future
slot, up to and including its own future slot. The last set ends in the block's future output.

[Timekeepers]: ../Slots.md#timekeepers
[`BeaconChainBody`]: /rust-docs/ab_core_primitives/block/body/struct.BeaconChainBody.html
[`PotCheckpoints`]: /rust-docs/ab_core_primitives/pot/struct.PotCheckpoints.html

Both future slots are `block_authoring_delay` slots after their block's slot. So a block carries as many sets as there
are slots between its parent's slot and its own. The first block carries `block_authoring_delay` sets more, because its
checkpoints start at slot 1. Currently a block is produced in about one slot in 12 (`slot_probability`). So a block
carries about 12 sets of 128 bytes on average, 1536 bytes.

```d2
...@src/prelude

grid-rows: 1

a: "checkpoints in block A" {
  grid-rows: 1
  s: "…"
  s100: "100\nblock A"
  s104: "104\nfuture slot of A"
  s -> s100 -> s104
}
b: "checkpoints in block B" {
  grid-rows: 1
  s105: "105"
  s108: "108\nblock B"
  s112: "112\nfuture slot of B"
  s105 -> s108 -> s112
}

a.s104 -> b.s105
```

Block A at slot 100 and its child B at slot 108, with `block_authoring_delay` = 4. B carries the checkpoints of slots
105 to 112.

Each block's checkpoints start where its parent's ended. So along one chain of blocks, every slot from slot 1 up to the
future slot of the last block is in exactly one block. A node that imports the blocks of a chain checks every slot once.
When a block arrives, the slots up to its parent's future slot have been checked already, with the checkpoints of its
ancestors. The block adds only the slots after that.

Checkpoints count toward the size of a block. So a block can follow its parent by at most about 40,960 slots: that many
sets fill the 5 MiB that a beacon chain block may have. At a block every 12 s on average, such a gap takes block
production stopping entirely, for example because of a bug in the software. No block can then be added at a later
slot. Nodes that restart initialize their Proof-of-Time state from the best block (see [Following the best block]), so
the slots after it are computed and audited again. Slot numbers follow the Proof-of-Time chain, not the time that has
passed, so blocks for these slots are valid and the chain continues.

[Following the best block]: ../Slots.md#following-the-best-block

### Checking the checkpoints

To check the Proof-of-Time of a block for slot `s` whose parent is at slot `parent_slot`:

1. The number of checkpoint sets must be the block's future slot minus the parent's future slot.
2. The last checkpoint of the last set must be the block's `future_proof_of_time`.
3. The first set is for the slot after the parent's future slot. Derive its input from the parent's future output with
   the rule in [Finding the next slot input]. Use the parameters change that the parent's block header carries, if any.
4. The input of each following set is derived the same way from the output of the set before it, its last checkpoint.
5. Verify every set against its input (see [Proof-of-Time]).
6. Start from the parent's `proof_of_time` and follow the chain for `s - parent_slot` slots. The output reached must be
   the block's `proof_of_time`. Every slot on the way was checked in step 5 or with the checkpoints of an ancestor.

[Proof-of-Time]: ../Primitives/Proof_of_Time.md

Steps 3 and 4 take each input from the claimed output of the previous slot. So the inputs of all sets are known before
any of them is verified, and all sets can be verified at the same time. If any claimed output is wrong, the set of that
slot fails to verify.

The inputs in steps 3 and 4 use the parameters change of the parent block, not one that the block itself announces.
The next block starts after this block's future slot. So a change announced by a block must take effect after its
future slot, or it would never be mixed in.

## Entropy injection

Injection makes the chain depend on blocks, so that nobody can compute it far in advance (see
[The Proof-of-Time chain]). Every block whose block number `n` is a multiple of `entropy_injection_interval` is an
injection block:

[The Proof-of-Time chain]: ../Slots.md#the-proof-of-time-chain

1. The source block is the block with block number
   `n - entropy_injection_interval · entropy_injection_lookback_depth` on the same chain. If that is 0 or less, the
   block injects nothing.
2. The entropy is the BLAKE3 hash of the solution chunk of the source block followed by its Proof-of-Time output
   ([`derive_pot_entropy()`]).
3. The block header announces a Proof-of-Time parameters change ([`PotParametersChange`]). It holds the entropy and
   the slot at which it is mixed in: the block's slot plus `entropy_injection_delay`.

[`derive_pot_entropy()`]: /rust-docs/ab_core_primitives/pot/struct.PotOutput.html#method.derive_pot_entropy
[`PotParametersChange`]: /rust-docs/ab_core_primitives/pot/struct.PotParametersChange.html

The planned `entropy_injection_interval` is 100 blocks and the planned `entropy_injection_lookback_depth` is 2.
`entropy_injection_delay` is currently 15 slots. So the first injection block is block 300, with entropy from block 100.
Block 400 injects entropy from block 200, and so on. With about 12 s per block, fresh entropy enters the chain about
every 20 minutes.

```d2
...@src/prelude

grid-rows: 1

b100: "block 100"
b200: "block 200"
b300: "block 300\nat slot s"
b400: "block 400"
slot: "slot s + 15"

b300 -> slot: "mixed in at"
b300 -> b100: "entropy from"
b100 -> b200 -> b300 -> b400
```

The chunk comes from the plot of the farm that produced the source block. So the entropy depends on that block, not
only on the Proof-of-Time output of its slot. The genesis block is never a source: its solution is a placeholder.

<!-- TODO: describe how `slot_iterations` increases once the mechanism is decided, only an increase is planned -->

The announced change stays in the block header of every following block until the slot iterations of a block include
it. Slot iterations are the number of iterations right after the parent's slot. So the first block whose parent is at
most one slot before the change's slot drops the change. A block whose parent is earlier still carries it, even if its
own slot reached the change's slot, because otherwise its children would lose the new number of iterations. So the
block header of any block has everything needed to continue the chain from its future slot. Verification derives the
expected change of every block from its parent and rejects a block header that differs.

### Why the lookback

The source block is `entropy_injection_interval · entropy_injection_lookback_depth` blocks below the injection block. So
the entropy is fixed long before the injection block is built, and the farm that builds it can't choose the entropy by
choosing among its solutions. The chain specification asserts at compile time that the lookback is at least
`block_confirmation_depth`. With the planned values, both are 200 blocks. So the source block is confirmed by the time
the injection block is built, and all chains that can still be extended share it (see [Confirmation]).

[Confirmation]: Confirmation.md

Forks that share the source block inject the same entropy, but that doesn't make their Proof-of-Time chains the same.
The entropy is mixed in at the slot of the injection block plus `entropy_injection_delay`. So forks whose injection
blocks are at different slots have different Proof-of-Time chains from the earlier of the two injection slots on.

### Why the delay

The delay has two lower bounds. First, a change must take effect after the future slot of the block that announces it,
as described in [Checking the checkpoints]. Second, that block is built only once the chain has reached its future
slot. Other nodes receive it a little later, and by then they may already be computing the slot after the future slot.
If the change applied to that slot, they would have to discard it and compute it again with the entropy, a
Proof-of-Time reorg (see [Proof-of-Time reorgs]). So a change takes effect at the earliest two slots after the future
slot. The chain specification asserts this at compile time: `entropy_injection_delay > block_authoring_delay + 1`.

[Checking the checkpoints]: #checking-the-checkpoints
[Proof-of-Time reorgs]: ../Slots.md#proof-of-time-reorgs

### Why injections don't overlap

An injection block whose parent still carries a pending change keeps that change and skips its own injection. The
chain specification rules this out with the assertion `entropy_injection_interval > entropy_injection_delay`, which also
rules out an interval of zero. Each block is at least one slot after its parent. So the parent of the next injection
block is at least `entropy_injection_interval - 1` slots after the previous injection block, which is not before the
slot of the previous change. The next injection block therefore drops the previous change.

## Finding the next slot input

Timekeepers, block builders and verifiers all need the input of the slot that follows a given one. All of them use one
rule ([`PotNextSlotInput::derive()`]). It takes the slot number and output of the previous slot, the number of
iterations in effect, and the parameters change that is pending, if any:

1. The next slot is the previous slot plus one.
2. If there is no pending change, or its slot is after the next slot, the seed is the previous output and the number of
   iterations stays the same.
3. Otherwise, the number of iterations is the one in the change. If the change's slot is exactly the next slot, the
   seed is derived from the change's entropy and the previous output ([`seed_with_entropy()`]). If it is earlier, the
   seed is the previous output.

[`PotNextSlotInput::derive()`]: /rust-docs/ab_client_proof_of_time/struct.PotNextSlotInput.html#method.derive
[`seed_with_entropy()`]: /rust-docs/ab_core_primitives/pot/struct.PotOutput.html#method.seed_with_entropy

A node's local Proof-of-Time state follows its best block (see [Following the best block]). When the best block
changes, the node applies the rule to the block's future slot, its future output and the change in its block header.
That gives the input of the slot after the block's future slot. From there, the node moves forward over slots whose
checkpoints it has already checked, from other blocks or from its own timekeeper.

[Following the best block]: ../Slots.md#following-the-best-block

> [!TIP]
> **With shards**
>
> Only beacon chain blocks carry checkpoints and parameters changes. So entropy enters the Proof-of-Time chain only
> through beacon chain blocks, and intermediate and leaf shard blocks claim slots of the same chain. See
> [Shard blocks].

[Shard blocks]: ../Sharding/Shard_blocks.md

## Implementation notes

The checks are in [`ab_client_block_verification::beacon_chain`]. The parameters change of a block is derived together
with its other consensus parameters by [`derive_consensus_parameters()`]. Blocks are built and checked with the same
function. The rule for the next slot input is [`PotNextSlotInput`], in the crate that also holds the local
Proof-of-Time state and the timekeeper.

[`ab_client_block_verification::beacon_chain`]: /rust-docs/ab_client_block_verification/beacon_chain/index.html
[`derive_consensus_parameters()`]: /rust-docs/ab_client_consensus_common/consensus_parameters/fn.derive_consensus_parameters.html
[`PotNextSlotInput`]: /rust-docs/ab_client_proof_of_time/struct.PotNextSlotInput.html
