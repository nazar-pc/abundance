# Putting it together

Many rules of the earlier chapters take inputs from earlier blocks or slots. This page lists where each derived value
comes from and how far back. That shows which values all chains that can still be extended share, and which can differ
between forks. [The consensus loop] in the Overview follows one block from slot to plot. The other two pages of this
chapter:

- [Genesis and bootstrap]: how the chain starts, and when each periodic rule first takes effect.
- [Security]: the attacks on the protocol and what stops each of them.

[The consensus loop]: Overview.md#the-consensus-loop
[Genesis and bootstrap]: Putting_it_together/Genesis_and_bootstrap.md
[Security]: Putting_it_together/Security.md

## Where derived values come from

Take block `n` at slot `s`. Its block header carries some of the values below: the solution range, the next solution
range, slot iterations, a Proof-of-Time parameters change and the super segment root. A verifier derives them and
rejects a block header that differs. The other values are inputs of checks. Distances use the planned
`block_confirmation_depth` of 200 blocks, `entropy_injection_interval` of 100 blocks with
`entropy_injection_lookback_depth` of 2, `shard_rotation_interval` of 360 blocks and `shard_rotation_delay` of 200
blocks, and the current values of the others.

Consensus deliberately uses no state: every value comes from block headers and slots. So a light client that downloads
only block headers can check all of them, except that segments and super segments need block bodies.

| Value                        | Derived from                                                              | Distance           | See                       |
|------------------------------|---------------------------------------------------------------------------|--------------------|---------------------------|
| Global challenge             | Proof-of-Time output of slot `s`, and `s`                                 | none               | [Slots]                   |
| Solution range               | Block `n - 1`: `next_solution_range`, else `solution_range`               | 1 block            | [Auditing]                |
| Next solution range          | Slots of blocks `n - retarget_interval` and `n`                           | 180 blocks         | [Auditing]                |
| Slot iterations              | Block `n - 1`                                                             | 1 block            | [Slot iterations]         |
| Injected entropy             | Block `n - entropy_injection_interval · entropy_injection_lookback_depth` | 200 blocks         | [Proof-of-Time in blocks] |
| Slot the entropy is mixed in | Slot `s + entropy_injection_delay`                                        | 15 slots after `s` | [Proof-of-Time in blocks] |
| History size                 | Super segments created by blocks up to `n - 1`                            | 1 block or more    | [Global history]          |
| Super segment root           | Segments ending at block `n - block_confirmation_depth - 1`               | 201 blocks         | [Segments]                |
| Shard rotation index         | Block number `n`                                                          | none               | [Farm commitments]        |
| Shard membership entropy     | Block `shard_rotation_index · shard_rotation_interval`                    | 200 to 559 blocks  | [Block verification]      |
| Replot points of a sector    | Farm commitments root, sector index, history size                         | as history size    | [Replot schedule]         |
| Archiving point              | Best block: `best_number + 1 - block_confirmation_depth`                  | 199 below best     | [Confirmation]            |

[Slots]: Slots.md#the-proof-of-time-chain
[Auditing]: Farming/Auditing.md#the-solution-range
[Slot iterations]: Slots.md#slot-iterations
[Proof-of-Time in blocks]: Blocks/Proof_of_Time_in_blocks.md#entropy-injection
[Global history]: Archival_history/Global_history.md#history-size
[Segments]: Archival_history/Segments.md#including-new-segments-in-blocks
[Farm commitments]: Farming/Farm_commitments.md#which-value-a-rotation-reveals
[Block verification]: Blocks/Block_verification.md#shard-rotation-and-shard-membership-entropy
[Replot schedule]: Farming/Replot_schedule.md#when-a-sector-is-valid
[Confirmation]: Blocks/Confirmation.md#the-confirmation-depth

Block 1 is an exception for the history size, and rotation 0 for the shard membership entropy (see
[Genesis and bootstrap]).

<!-- TODO: add the input of a `slot_iterations` increase once the mechanism is decided -->

For a block `n` that is a multiple of both `retarget_interval` and `entropy_injection_interval`, such as block 1800:

```d2
...@src/prelude

grid-rows: 2
grid-columns: 4

rotation: "n − 360\nshard membership\nentropy"
segments: "n − 201\nlast block of\nnew segments"
confirmed: "n − 200\nconfirmed by n,\ninjected entropy"
retarget: "n − 180\nretarget\ninterval start"
empty: "" {style.opacity: 0}
injection: "slot s + 15"
block: "n\nat slot s"
parent: "n − 1\nparent"

rotation -> segments -> confirmed -> retarget -> parent -> block
block -> injection: "entropy mixed in"
```

The source block of `shard_membership_entropy` depends on where `n` falls in its rotation. For block 1800 it is block
1440. After rotation 0 it is always between `n - 559` and `n - 200`.

Most values fall into three groups:

- **From blocks that are not confirmed:** the solution range, slot iterations and a pending Proof-of-Time parameters
  change come from the parent, the next solution range also from the slots of blocks `n - retarget_interval` and `n`.
  Forks can differ in all of these.
- **From confirmed blocks:** the injected entropy, which with the planned values comes from the block that block `n`
  confirms, and the new segments, and with them the super segment root and history size. The source block of
  `shard_membership_entropy` is confirmed too. Every chain that can still be extended shares these blocks (see
  [Confirmation]).
- **From the slot:** the global challenge, and the slot at which injected entropy is mixed in.

> [!TIP]
> **With shards**
>
> Segments of intermediate and leaf shards that beacon chain block
> `n - block_confirmation_depth - shard_confirmation_depth` includes enter the super segment of beacon chain block `n`,
> 1280 blocks later with the planned `shard_confirmation_depth` of 1080. They are left out if a later beacon chain block
> up to `n - block_confirmation_depth` shows that their shard reorged them. Blocks of all chains use the shard rotation
> index and `shard_membership_entropy` of the beacon chain. See [Sharded history] and [Shard assignment].

[Sharded history]: Sharding/Sharded_history.md
[Shard assignment]: Sharding/Shard_assignment.md
