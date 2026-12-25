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

<!-- TODO: describe the fork choice rule once it is decided -->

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

Block `n - 5` was confirmed when block `n` was added. Block `n - 4` is confirmed by the next block `n + 1`, whichever
fork that block is added to. So no fork can replace block `n - 4` either. The deepest point where a fork can branch off
is block `n - 4`. Such a fork replaces blocks `n - 3` to `n`. So the largest possible reorg is
`block_confirmation_depth - 1` blocks.

## Why a fixed depth is safe

Bitcoin has no confirmed blocks: any block can be replaced by a fork with more work, and users decide how many blocks
are enough. The same reasoning gives a fixed depth here, with a fork choice rule that also prefers the chain that took
more resources to build. Here the resource is plotted space over time. To replace blocks, a fork has to win more of the
same slots than the chain, and Proof-of-Time stops anyone from creating slots faster. So a fork needs more plotted space
than the farms that built the chain had during those slots. With less space, the chance of a fork shrinks exponentially
with its depth, and `block_confirmation_depth` makes a fork that deep very rare for an attacker with up to 30% of all
space (see [How much space has to be honest]).

[How much space has to be honest]: ../Putting_it_together/Security.md#how-much-space-has-to-be-honest

<!-- TODO: link the fork choice rule once it is decided, this argument assumes that it prefers the chain that took more
     plotted space to build, which counting blocks doesn't do once forks retarget to different solution ranges -->

A fork can't be built later from far back either. Its first blocks claim slots whose challenges are already public.
But at most `entropy_injection_interval` blocks after the fork branched off, it has an injection block of its own,
which mixes entropy in `entropy_injection_delay` slots after its own slot (see [Entropy injection]). Unless that block
is at the same slot as the chain's block with the same block number, the entropy is mixed in at another slot. At the
latest `entropy_injection_interval · (entropy_injection_lookback_depth + 1)` blocks after the fork branched off, the
entropy itself comes from the fork's own blocks. Either way, the fork's Proof-of-Time chain then differs from the
chain's, and every slot has to be computed one after another, which takes as long as the slots took. A fork that
starts later can't catch up without a faster Proof-of-Time. So a deep fork has to be built at about the same time as
the chain it replaces, with more space for its whole length.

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
