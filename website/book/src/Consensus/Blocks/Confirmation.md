# Confirmation

Archiving needs blocks that never change. Segment roots end up in later blocks and in super segments, and farms plot
pieces derived from them (see [Segments]). Confirmation is the rule that makes a block permanent. A block is confirmed
at a fixed depth below the tip of its chain, `block_confirmation_depth` ([`ConsensusConstants`]).

[Segments]: ../Archival_history/Segments.md
[`ConsensusConstants`]: /rust-docs/ab_client_consensus_common/struct.ConsensusConstants.html

> [!TIP]
> **From Subspace**
>
> Confirmation at a fixed depth comes from Subspace, where blocks are archived `confirmation_depth_k` blocks deep and
> can't be replaced after that.

## Fork choice

When two nodes extend the same block at about the same time, the chain forks. Each node decides on its own which fork to
follow. Nodes can disagree for a short time, but eventually all of them have to end up on the same fork. The fork that a
node follows is its best chain. The last block of the best chain is the best block, which the node extends when it
produces a block.

The best chain is the one whose blocks have the highest total weight. The weight of a block only depends on its solution
range ([`BlockWeight::from_solution_range()`]):

```text
weight = SolutionRange::MAX / solution_range
```

[`BlockWeight::from_solution_range()`]: /rust-docs/ab_core_primitives/block/struct.BlockWeight.html#method.from_solution_range

A solution of a higher quality doesn't make a block heavier. The solution range is inversely proportional to plotted
space (see [The solution range]), so the total weight of a chain measures the space that it took to build it. The number
of blocks doesn't: a fork with little space has less frequent blocks at first, but later retargets give it a wider
solution range to compensate. That leads to the same block production rate, but each block weighs less than on a chain
with more space.

[The solution range]: ../Farming/Auditing.md#the-solution-range

Only totals are compared, never individual blocks. For example, 10 blocks with a weight of 100 have a total of 1000,
more than the 960 of 12 blocks with a weight of 80 on another fork. With one more block, the other fork has a total of
1040 and becomes the best chain, although each of its blocks is lighter.

If several chains have the same total weight, a node stays on the one it saw first. Other nodes may have seen another
one first. They all agree again once a new block makes one of the chains heavier.

> [!NOTE]
> **Implementation detail**
>
> In practice, the heaviest chain is the longest one for nodes that follow the chain, so they don't need to calculate
> weights. They only accept forks that share all confirmed blocks with their chain, and a retarget only depends on
> confirmed blocks. So retargets are the same on all of these forks, and a longer fork is also a heavier one. On
> intermediate and leaf shards, a few blocks around a retarget can be an exception, which only matters if two forks have
> almost the same weight.

> [!TIP]
> **With shards**
>
> The rule is the same on all chains. A parent shard also applies it to the block headers of its child shards, so it
> agrees with the nodes of a child shard on the best chain there. It can see much deeper forks than these nodes accept,
> because the beacon chain waits `shard_confirmation_depth` blocks for a shard to replace its blocks. On forks that deep,
> blocks with the same block number can have different weights, so the longest chain may not be the heaviest one.

## The confirmation depth

When block `n` is added to a chain, block `n - block_confirmation_depth` of that chain is confirmed. It enters the
recorded history, as described in [Segments]. The planned `block_confirmation_depth` is 200 blocks, about 40 minutes at
a block every 12 s.

The archiving point is the block number that the next best block confirms: `best_number + 1 - block_confirmation_depth`,
where `best_number` is the block number of the best block. A block at or below the archiving point would compete with a
block that can't change anymore, so [Block verification] rejects it.

[Block verification]: Block_verification.md

With `block_confirmation_depth` = 5 as an example, and best block `n`:

```d2
...@src/prelude

grid-rows: 2
grid-columns: 7

b5: "n − 5\nconfirmed"
b4: "n − 4"
b3: "n − 3"
b2: "n − 2"
b1: "n − 1"
b0: "n\nbest block"
next: "n + 1\nnext best block"
empty: "" {style.opacity: 0}
rejected: "fork n − 4\nrejected" {style.stroke-dash: 4}
accepted: "fork n − 3\naccepted"

b5 -> b4 -> b3 -> b2 -> b1 -> b0 -> next
b5 -> rejected
b4 -> accepted
```

Block `n - 5` was confirmed when block `n` was added. Block `n - 4` is at the archiving point: the next best block
confirms it, so it can't be replaced anymore either. The deepest fork that is still accepted branches off block `n - 4`
and replaces blocks `n - 3` to `n`. So the largest possible reorg is `block_confirmation_depth - 1` blocks.

## Why a fixed depth is safe

Bitcoin has no confirmed blocks: any block can be replaced by a fork with more work, and users decide how many blocks
are enough. The same reasoning gives a fixed depth here, because the best chain is also the one that took more
resources to build. Here the resource is plotted space over time. To replace blocks, a fork has to win more of the
same slots than the chain, and Proof-of-Time stops anyone from creating slots faster. So a fork needs more plotted space
than the farms that built the chain had during those slots. With less space, the chance of a fork shrinks exponentially
with its depth, and `block_confirmation_depth` makes a fork that deep very rare for an attacker with up to 30% of all
space (see [How much space has to be honest]).

[How much space has to be honest]: ../Security.md#how-much-space-has-to-be-honest

A fork can't be built later from far back either. Its first blocks can claim slots whose challenges are already public,
but only until the fork has a Proof-of-Time chain of its own. That happens at its first injection block, unless this
block is at the same slot as the chain's (see [Entropy injection]). At the latest it happens when the injected entropy
comes from the fork's own blocks, `entropy_injection_lookback_depth` injections later. From then on, every slot of the
fork has to be computed one after another, which takes as long as it took the chain. So without a faster Proof-of-Time,
a deep fork has to be built at about the same time as the chain it replaces, with more space for its whole length.

[Entropy injection]: Proof_of_Time_in_blocks.md#entropy-injection

A fixed depth removes what is left of the risk: nodes that follow the chain reject forks below the archiving point,
however they were built. The cost is that a node that followed another fork for more than `block_confirmation_depth`
blocks, for example while cut off from other nodes, can't switch back on its own.

## What confirmation enables

Every chain that can still be extended contains the same blocks up to the confirmed one. So a confirmed block can be
referred to by its block number alone, without its block root. Archived history relies on this. For example, a segment
header records the number of the last archived block, not its root (see [Segments]).

A fork can't branch off a confirmed block: its first block would be at or below the archiving point. So a node can drop
all blocks at or below the archiving point that are not on its chain, together with their descendants.

> [!TIP]
> **With shards**
>
> An intermediate or leaf shard confirms its blocks at `block_confirmation_depth` from its own point of view. The
> beacon chain adds their segments to global history only `shard_confirmation_depth` beacon chain blocks after the
> beacon chain block that includes them is confirmed. See [Sharded history].

[Sharded history]: ../Sharding/Sharded_history.md
