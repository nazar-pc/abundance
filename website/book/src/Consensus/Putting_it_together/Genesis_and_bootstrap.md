# Genesis and bootstrap

The rules of every block refer to what came before it: a parent block, earlier blocks, archived history and plotted
space. At the start of a chain none of these exist. The genesis block has no parent, there is no history to plot, and
nobody has plotted anything. So the start needs a few special rules. Separately, the external entropy in the genesis
block keeps anyone from plotting before launch, so every farm starts from zero plotted space at the same time.

## Before launch

The software and the chain specification are published days or weeks before launch. The chain specification holds the
consensus constants and the initial consensus parameters. The one input it leaves out is the external entropy: the hash
of a Bitcoin block at a height announced in advance. Once that block exists, every node builds the genesis block from
the chain specification and the external entropy.

The external entropy does two things. It keeps the first slots unknown until launch (see
[The genesis block] in Slots). Through the genesis root, it also keeps farms from deriving their sector IDs, and so from
plotting, before launch (see [Keys bound to the chain and the farm]).

[The genesis block]: ../Slots.md#the-genesis-block
[Keys bound to the chain and the farm]: ../Farming/Farm_commitments.md#keys-bound-to-the-chain-and-the-farm

## The genesis block

Because every node builds the genesis block itself, it is not verified like other blocks. It proves nothing: it is the
agreed starting point of the chain. Its block root, the genesis root, identifies the chain.

Its block header holds:

- **Prefix.** Block number 0 and shard index 0. There is no parent, so the parent root and the Merkle Mountain Range
  root are all zeros. The timestamp is 0, so it puts no real limit on the timestamp of block 1.
- **Result.** The body root of an empty body: the genesis block includes no segments and no intermediate shard blocks,
  and carries no checkpoints. The state root commits to the initial state (see [The state root]).
- **Consensus info.** Slot 0, and the Proof-of-Time output derived from the external entropy, which is also the future
  Proof-of-Time output. The solution is a placeholder ([`Solution::genesis_solution()`]) that no farm produced. This is
  why the genesis block is never the source of injected entropy (see [Entropy injection]).
- **Seal.** A WOTS+C seal whose bytes are all zero, which no farm signed.
- **Consensus parameters.** The initial values of the three fixed consensus parameters, from the chain specification:
  `solution_range`, `slot_iterations` and `num_shards`. No optional value is present.

[The state root]: ../Blocks.md#the-state-root
[`Solution::genesis_solution()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.genesis_solution
[Entropy injection]: ../Blocks/Proof_of_Time_in_blocks.md#entropy-injection

<!-- TODO: the genesis state root will be the result of executing the genesis block, describe the initial state once
     it is specified -->

<!-- TODO: consensus constants such as `retarget_interval` or `block_confirmation_depth` are not committed by the
     genesis root, describe how the genesis block commits to them once that is decided -->

Block 1 derives its consensus parameters from these values, as every block does from its parent (see
[Consensus parameters]). So the `slot_iterations` of the genesis block applies from slot 1 on. The initial solution
range is chosen for a chain that starts from zero plotted space (see [The initial solution range]).

[Consensus parameters]: ../Blocks/Block_verification.md#consensus-parameters
[The initial solution range]: #the-initial-solution-range

## The genesis segment

Without plotted space no block can be produced, and without blocks there would be no history to plot. So the genesis
block is archived at once, without waiting for confirmation. It fills only a small part of the first recorded history
segment of 128 MiB, so zero bytes follow it up to the end, which completes the segment (see
[Archiving confirmed blocks]). This genesis segment gives farms history to plot from the first moment.

[Archiving confirmed blocks]: ../Archival_history/Segments.md#archiving-confirmed-blocks

The padding needs no entropy of its own: the genesis root already keeps farms from plotting before launch, whatever
the pieces contain.

History size 1 is the genesis segment alone, 256 pieces (see [History size]). Until blocks fill the next recorded
history segment and a block includes it, every sector is plotted at history size 1 and selects all its pieces from these
256. An exception in the replot schedule keeps history size 1 valid for every sector index until history reaches the
first replot point of the index above 1 (see [When a sector is valid]). So a farm can plot all of its sector indices at
launch.

[History size]: ../Archival_history/Global_history.md#history-size
[When a sector is valid]: ../Farming/Replot_schedule.md#when-a-sector-is-valid

## Block 1

Block 1 is the first block whose solution comes from a farm. A farm can produce it as soon as it has plotted a sector at
history size 1 and finds a solution in it. Three things about block 1 are special:

- Its checkpoints start at slot 1 (see [Checkpoint coverage]).
- Its body includes the genesis segment, and it creates super segment 0 (see [Super segments]).
- Its solution is checked at history size 1, against that super segment (see [History size]).

[Checkpoint coverage]: ../Blocks/Proof_of_Time_in_blocks.md#checkpoint-coverage
[Super segments]: ../Archival_history/Global_history.md#super-segments

## The first periodic events

Three rules repeat every fixed number of blocks. With the planned values, their first occurrences are:

```d2
...@src/prelude

direction: right

b0: "block 0\ngenesis"
b1: "block 1\nsuper segment 0"
b180: "block 180\nfirst retarget"
b300: "block 300\nfirst injection"
b560: "block 560\nrotation 1"

b0 -> b1 -> b180 -> b300 -> b560
```

**Solution range retarget.** Every block whose block number is a multiple of `retarget_interval` (currently 180)
carries the next solution range. The first is block 180. It measures the slots from the genesis block, at slot 0, to
its own slot, and the new range applies from block 181 on (see [The solution range]). These slots include those before
block 1, while the first sectors were plotted, so the first retarget sees slower blocks than the plotted space
produces.

[The solution range]: ../Farming/Auditing.md#the-solution-range

**Entropy injection.** With the planned values, block 300 is the first injection block, with entropy from block 100:
earlier blocks have no source block, or the genesis block would be the source (see [Entropy injection]). Until
`entropy_injection_delay` slots after block 300, the Proof-of-Time chain follows from the external entropy alone.

**Shard rotation.** Every rotation after rotation 0 starts `shard_rotation_delay` blocks after the block that provides
its entropy, and lasts `shard_rotation_interval` blocks (see [Which value a rotation reveals]). Rotation 0 takes its
entropy from the genesis block, which exists from the start. So rotation 0 starts at the genesis block and lasts until
block `shard_rotation_interval + shard_rotation_delay`, where rotation 1 starts with entropy from block
`shard_rotation_interval`. With the planned interval of 360 blocks and delay of 200 blocks, rotation 0 lasts 560 blocks,
and rotation 1 takes its entropy from block 360.

[Which value a rotation reveals]: ../Farming/Farm_commitments.md#which-value-a-rotation-reveals

## The initial solution range

The chain measures plotted space through the solution range, and the solution range only adjusts as blocks are
produced (see [The solution range]). At launch, no space is plotted at all. So the initial solution range in the
genesis block is a value chosen in advance. The planned value is the solution range of about 1 TiB of pieces.

The value sets how fast blocks come while farms plot from zero:

- If it assumed far less space, the first plotted sectors would already give a solution in most slots. Many farms
  would produce blocks for the same slots, and the chain would fork often.
- If it assumed far more space, blocks would be rare until that much space is plotted. Retargets would be rare too,
  because they come every `retarget_interval` blocks.

Once more than about 1 TiB is plotted, blocks come in more than `slot_probability` of slots. A retarget over blocks
that came faster narrows the range by up to a factor of 4. The range for 1024 times as much space, 1 PiB, is at least
five retargets away (\\( 4^5 = 1024 \\)).

A farm's chance to produce a block is proportional to its share of all plotted space. While farms are still plotting,
those that plot faster hold a larger share than they will once the others finish plotting.

> [!TIP]
> **With shards**
>
> In rotation 0, the shard of every farm is derived with the `shard_membership_entropy` from the Proof-of-Time output
> of the genesis block, and so from the external entropy. See [Shard hierarchy] and [Shard assignment].

[Shard hierarchy]: ../Sharding/Shard_hierarchy.md
[Shard assignment]: ../Sharding/Shard_assignment.md
