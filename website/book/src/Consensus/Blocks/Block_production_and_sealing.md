# Block production and sealing

A block for slot `s` is produced in two steps that are `block_authoring_delay` slots apart. When the Proof-of-Time
output of slot `s` is known, the node gives its farmers the slot's challenge. It builds the block only when the chain
reaches slot `s + block_authoring_delay`. The time in between is for the farmer to prove. The block also carries the
future Proof-of-Time output of slot `s + block_authoring_delay`, so it can't exist before that slot is computed. A farm
that proves faster than the delay can't release its block any earlier, so it gains nothing from its speed.

This page follows one block from its slot to its seal: what the node tells its farmers, when it may claim a slot, what
it fills into the block and how the farm seals it. It assumes [Proving] and [Farm commitments]. [Blocks] describes the
structure of a block, and [Block verification] the checks every node applies to it.

[Proving]: ../Farming/Proving.md
[Farm commitments]: ../Farming/Farm_commitments.md
[Blocks]: ../Blocks.md
[Block verification]: Block_verification.md

```d2
...@src/prelude

shape: sequence_diagram

timekeeper: Timekeeper
node: Node
farmer: Farmer

timekeeper -> node: "output of slot s"
node -> farmer: "slot s with its challenge\nand parameters"
farmer -> node: "solution,\nafter auditing and proving"
timekeeper -> node: "output of slot s + block_authoring_delay,\nthe block can be built"
node -> farmer: "pre-seal hash of the block\nbuilt for slot s"
farmer -> node: "seal"
```

The timekeeper stands for the Proof-of-Time chain as the node sees it, whether the node computes it or checks
checkpoints from others (see [Timekeepers]).

[Timekeepers]: ../Slots.md#timekeepers

## Announcing a slot

When the node's Proof-of-Time chain reaches slot `s`, the node announces the slot to its farmers. The announcement is
for a block on top of the node's current best block. It contains:

- the slot number and its global challenge (see [The Proof-of-Time chain]);
- the solution range of the block;
- the shard rotation index of the block, which selects the shard membership commitment a solution reveals (see
  [Which value a rotation reveals]);
- the history size of the block, from the latest super segment created before it (see [Global history]).

[The Proof-of-Time chain]: ../Slots.md#the-proof-of-time-chain
[Which value a rotation reveals]: ../Farming/Farm_commitments.md#which-value-a-rotation-reveals
[Global history]: ../Archival_history/Global_history.md

The farmer audits its sectors against the challenge and proves the candidates it finds (see [Auditing] and
[Proving]). It drops candidates from sectors that aren't valid at the announced history size (see
[Which sectors are audited]). It sends each solution to the node. The node keeps the solutions of slot `s` together
with the parameters it announced the slot with.

[Auditing]: ../Farming/Auditing.md
[Which sectors are audited]: ../Farming/Auditing.md#which-sectors-are-audited

## Claiming a slot

When the chain reaches slot `s + block_authoring_delay`, the node claims slot `s`: it takes the solutions of slot `s`
and builds a block with one of them. If none arrived, the node has no block for slot `s`.

The block is built on the node's best block at the time of the claim. That isn't necessarily the block that was best
when slot `s` was announced, because the node may have imported other blocks in between. So the node checks that the
solutions are still valid on top of its current best block. It claims slot `s` only if all of these hold:

1. **The slot is above the parent's slot.** Every block must have a higher slot than its parent (see [Slots]). If the
   new best block is at slot `s` or later, slot `s` can't follow it.
2. **The Proof-of-Time output of slot `s` extends the parent's.** It must follow from the parent's output, with the
   number of iterations and any entropy injection that the parent determines. Forks can differ after an injection slot
   (see [Following the best block]). If the node announced slot `s` with an output from a different fork, the challenge
   and with it every solution belong to that fork.
3. **The solution parameters are unchanged.** A solution depends on parameters other than the slot, for example the
   solution range and the shard rotation index. They must be the same for a block on top of the current best block as in
   the announcement. They change only at boundaries: the solution range at a retarget, the shard rotation index at the
   start of a rotation. If the best block changed across such a boundary, a solution may be outside the new solution
   range or reveal the shard membership commitment of another rotation. The node then drops the solutions of the slot
   rather than build a block that fails verification.

[Slots]: ../Slots.md#slot-numbers
[Following the best block]: ../Slots.md#following-the-best-block

The history size is deliberately not one of the solution parameters. History can grow with any block, so comparing it
would drop slots whose sectors stay valid. A sector can stop being valid in between, when the new best block takes
history to the next replot point of its index (see [Replot schedule]). A block with a solution from that sector fails
verification. This race is rare and accepted.

[Replot schedule]: ../Farming/Replot_schedule.md

## Building the block

The node fills in every part of the block except the seal. [Blocks] describes the parts. Most of them follow from the
parent and earlier blocks, so every node would fill in the same values. The node adds the solution, a timestamp from its
clock that is above the parent's (see [Block timestamps]), and the contents of the body.

[Block timestamps]: ../Slots.md#block-timestamps

<!-- TODO: describe how the state root of a new block is computed once execution of transactions is specified -->

## Sealing

The node computes the pre-seal hash of the block, which covers everything except the seal (see [The pre-seal hash]).

[The pre-seal hash]: ../Blocks.md#the-pre-seal-hash

The node asks the farm that produced the solution to seal the pre-seal hash. It identifies the farm by its shard
membership commitments root, which it recomputes from the solution and the shard rotation index of the block. The farm
commitments root can't serve here. It depends on the seal key commitments root, which only a seal opens, and the seal
doesn't exist yet. Only the farm with that root seals the block.

The farm signs the pre-seal hash with its next unused seal key (see [Farm identity and seal keys]). The node adds the
seal to the block header. The block root covers the seal too, so it is known only now.

[Farm identity and seal keys]: ../Farming/Farm_identity_and_seal_keys.md

Then the node imports the block. Import verifies it like a block from any other node. It checks every value the node
filled in, the solution and the seal (see [Block verification]). So neither the node nor the farmer checks the block
while producing it. The farmer seals whatever pre-seal hash its node sends (see [The farmer and its node]).

[The farmer and its node]: ../Farming.md#the-farmer-and-its-node

## Why a solution can't be stolen

Once a block is published, its solution is public. Anyone could put it into a block of their own, with other contents.
That block has another pre-seal hash and needs a seal of it. A seal made with a key the farm didn't commit to makes the
solution invalid (see [How verifiers get the roots]). [Stealing a solution] describes the ways around this and what they
cost.

[How verifiers get the roots]: ../Farming/Farm_commitments.md#how-verifiers-get-the-roots
[Stealing a solution]: ../Putting_it_together/Security.md#stealing-a-solution

Only the farm itself can seal the same pre-seal hash again, with another of its keys. That gives the block another
root. The farm gains nothing from it, because it can change the block root anyway by changing the block's contents.

> [!TIP]
> **With shards**
>
> A solution that qualifies for the farm's leaf shard can also qualify for the intermediate shard above it and for the
> beacon chain. So one solution can produce blocks on up to three chains in the same slot. Each block has its own
> pre-seal hash and is sealed with its own seal key. See [Farming on many chains].

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md

<!-- TODO: describe how intermediate and leaf shard blocks are produced once that is implemented -->

## Implementation notes

[`SlotWorker`] announces slots, keeps the solutions of each slot and claims slots. [`BeaconChainBlockBuilder`] builds
beacon chain blocks. [`BeaconChainBlockProducer`] runs the builder and imports the block. The farmer seals with
[`SealKeys::seal()`].

[`SlotWorker`]: /rust-docs/ab_client_block_authoring/slot_worker/struct.SlotWorker.html
[`BeaconChainBlockBuilder`]: /rust-docs/ab_client_block_builder/beacon_chain/struct.BeaconChainBlockBuilder.html
[`BeaconChainBlockProducer`]: /rust-docs/ab_client_block_authoring/beacon_chain/struct.BeaconChainBlockProducer.html
[`SealKeys::seal()`]: /rust-docs/ab_farmer_components/seal_keys/struct.SealKeys.html#method.seal
