# Block verification

A node imports a block only after checking it against every consensus rule. This includes blocks the node built
itself. Verification is split into two parts ([`BlockVerification`]). The concurrent part needs only the block, the
headers of its ancestors and the block number of the best block. So a node can check many blocks at once, while their
parents are still being imported. Most of the work is in this part, including Proof-of-Space and Proof-of-Time. The
sequential part runs once the parent block is imported.

[`BlockVerification`]: /rust-docs/ab_client_block_verification/trait.BlockVerification.html

This page lists the rules that make a beacon chain block valid, in the order in which they are checked. The [summary]
at the end lists them in one table.

[summary]: #summary

> [!TIP]
> **From Subspace**
>
> The split comes from Subspace. Subspace checks the solution range and the piece of the solution in the part that
> needs the parent block. Abundance derives all consensus parameters except the super segment root from ancestor
> headers, so it checks them in the concurrent part.

## Parsing

A block is a header followed by a body. Before any consensus rule is checked, both must parse, as described in
[Encoding]. Parsing also checks that the parts fit together:

- The shard index in the header prefix is valid for the kind of chain the header is for. On the beacon chain it is 0
  ([`BlockHeaderConsistencyError`]).
- The body root in the header is the root of the body.
- The intermediate shard blocks root in the header is the root of the intermediate shard blocks in the body.

[Encoding]: ../Blocks.md#encoding
[`BlockHeaderConsistencyError`]: /rust-docs/ab_core_primitives/block/header/enum.BlockHeaderConsistencyError.html

Bytes that fail these checks are not a block at all. So no other check ever sees a body that doesn't match its header.

## Concurrent checks

The checks of the concurrent part run in this order.

### Archiving point

The block number must be above the archiving point, the block number that the next best block confirms. A block at or
below it would compete with a block that can't change anymore (see [Confirmation]). This check needs only block
numbers, so it comes first.

[Confirmation]: Confirmation.md

### Header prefix

The header prefix must continue the parent:

- The block number is the parent's block number plus one.
- The shard index is the parent's shard index.
- The Merkle Mountain Range root is the root over the block roots of all ancestors, up to and including the parent.
- The timestamp follows the rules in [Block timestamps].

[Block timestamps]: ../Slots.md#block-timestamps

The parent is found by the parent root in the header prefix, so the parent root needs no check of its own.

### Consensus parameters

Consensus parameters follow from the chain. Every node derives the values a block must carry from its parent header and
earlier ancestors. The header must carry exactly those values ([`derive_consensus_parameters()`]):

- **Solution range.** The parent's next solution range if the parent carries one, otherwise the parent's solution
  range.
- **Next solution range.** Present only in blocks whose block number is a multiple of `retarget_interval`. Its value
  follows from the slots of the last `retarget_interval` blocks (see [The solution range]).
- **Slot iterations.** The number of iterations that applies right after the parent's slot. It is the parent's value,
  unless a Proof-of-Time parameters change in the parent takes effect by then.
- **Proof-of-Time parameters change.** The parent's pending change, as long as the block's slot iterations don't
  include it. Otherwise, a new change in a block where entropy is injected, and none in other blocks (see
  [Proof-of-Time in blocks]).
- **Number of shards.** The parent's number of shards.

[`derive_consensus_parameters()`]: /rust-docs/ab_client_consensus_common/consensus_parameters/fn.derive_consensus_parameters.html
[The solution range]: ../Farming/Auditing.md#the-solution-range
[Proof-of-Time in blocks]: Proof_of_Time_in_blocks.md

The super segment root is the one consensus parameter that is not checked here. It needs the parent imported, so the
sequential part checks it.

### Shard rotation and shard membership entropy

The verifier derives the shard rotation index of the block from its block number ([`ShardRotationIndex`]). The index
selects the shard membership commitment that the solution must reveal (see [Farm commitments]). It also selects the
earlier beacon chain block whose Proof-of-Time output provides `shard_membership_entropy`. That block must be an
ancestor of the block being verified. On the beacon chain, the shard drawn with this entropy has no effect.

[`ShardRotationIndex`]: /rust-docs/ab_core_primitives/solutions/struct.ShardRotationIndex.html
[Farm commitments]: ../Farming/Farm_commitments.md

### Solution

The first half of the solution check follows: steps 1 to 4 of [How a solution is checked]
([`Solution::verify_stateless()`]). They check the seal and the sector ID, the Proof-of-Space proof, the distance and
the chunk proof.

[How a solution is checked]: ../Farming/Proving.md#how-a-solution-is-checked
[`Solution::verify_stateless()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.verify_stateless

### Proof-of-Time

The slot of the block must be above the parent's slot. The Proof-of-Time outputs in the header and the checkpoints in
the body must extend the parent's Proof-of-Time chain, as described in [Checking the checkpoints].

[Checking the checkpoints]: Proof_of_Time_in_blocks.md#checking-the-checkpoints

<!-- TODO: sampling of full Proof-of-Time verification during sync is node implementation, describe it once sync is
     decided -->

## Sequential checks

The sequential part needs data that exists only once the parent block is imported. The segments that the block must
include are completed when its parent is imported (see [Including new segments in blocks]). A super segment that the
parent creates is also stored only then.

[Including new segments in blocks]: ../Archival_history/Segments.md#including-new-segments-in-blocks

### Archiving point and block size

The archiving point is checked again, because the best block can change while the block waits for its parent.

The encoded block must not be larger than the maximum block size, currently 5 MiB. This bounds what every node has to
store and archive per block.

<!-- TODO: the maximum block size will be read from the chain state at the parent block -->

### Super segment root

The verifier derives the super segment that the block creates, if any. The block must carry its root, and must carry
no root if it creates no super segment (see [Global history]).

[Global history]: ../Archival_history/Global_history.md

### Solution piece

The second half of the solution check follows: steps 5 to 9 of [How a solution is checked]
([`Solution::verify_piece()`]). They check the history size and piece offset of the solution, the validity of its
sector under the [Replot schedule], and the proofs of its piece against global history. `max_pieces_in_sector` is
currently 1000. The current history size of the block comes from the latest super segment that blocks before it created
(see [History size]).

[`Solution::verify_piece()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.verify_piece
[Replot schedule]: ../Farming/Replot_schedule.md
[History size]: ../Archival_history/Global_history.md#history-size

<!-- TODO: `max_pieces_in_sector` will be read from the chain state -->

### Own segments

The body must include exactly the segments that the node's own archiver completed for this block. The local segment
index of the first one and all segment roots, in order, must match (see [Including new segments in blocks]).

<!-- TODO: describe checks of intermediate shard block headers included in the body, like continuity of their block
     numbers and parent links, once they exist -->

## Import

Import computes the state root of the block from the state at its parent and compares it with the state root in the
header. A block with a different state root is rejected. [The state root] describes what it commits to.

[The state root]: ../Blocks.md#the-state-root

<!-- TODO: describe how executing the block changes the state root once execution is specified -->

## Block 1

Block 1 is the only block whose parent is the genesis block, so two checks differ. Its checkpoints start at slot 1 (see
[Checking the checkpoints]). Its solution is checked at history size 1, against the super segment that block 1 creates
(see [History size]). [Genesis and bootstrap] describes how the chain starts.

[Genesis and bootstrap]: ../Putting_it_together/Genesis_and_bootstrap.md

## Summary

| Check                                    | Part       | Why                                                      |
|------------------------------------------|------------|----------------------------------------------------------|
| Header and body parse                    | Parsing    | Only well-formed bytes are a block ([Encoding])          |
| Body and intermediate shard blocks roots | Parsing    | The header commits to the body                           |
| Above the archiving point                | Both       | Confirmed blocks can't be replaced ([Confirmation])      |
| Block number and shard index             | Concurrent | The block extends its parent on the same chain           |
| Merkle Mountain Range root               | Concurrent | The header commits to all ancestors ([Blocks])           |
| Timestamp                                | Concurrent | Roughly correct wall-clock time ([Block timestamps])     |
| Solution range and next solution range   | Concurrent | Target rate of blocks ([The solution range])             |
| Slot iterations, Proof-of-Time change    | Concurrent | One Proof-of-Time chain ([Proof-of-Time in blocks])      |
| Number of shards                         | Concurrent | Every node uses the same shard layout                    |
| Shard rotation index and entropy         | Concurrent | Inputs of the shard draw ([Shard assignment])            |
| Seal and sector ID                       | Concurrent | Only the farm can seal its solution ([Farm commitments]) |
| Proof-of-Space proof                     | Concurrent | The chunk comes from a plotted sector ([Proving])        |
| Solution distance                        | Concurrent | The chunk is close enough to the challenge ([Auditing])  |
| Chunk proof                              | Concurrent | The chunk belongs to the record ([Proving])              |
| Slot above the parent's slot             | Concurrent | Every block claims a new slot ([Slots])                  |
| Proof-of-Time checkpoints and outputs    | Concurrent | Time passed as claimed ([Proof-of-Time in blocks])       |
| Block size                               | Sequential | Bounded storage per block                                |
| Super segment root                       | Sequential | The same global history on every node ([Global history]) |
| Sector history size, piece offset        | Sequential | The sector is plotted from existing history ([Plotting]) |
| Sector valid under the replot schedule   | Sequential | History is replotted over time ([Replot schedule])       |
| Record proof and segment proof           | Sequential | The chunk is part of global history ([Pieces])           |
| Own segments                             | Sequential | Every node archives the same segments ([Segments])       |
| State root                               | Import     | The header commits to the state ([The state root])       |

[Blocks]: ../Blocks.md
[Shard assignment]: ../Sharding/Shard_assignment.md
[Proving]: ../Farming/Proving.md
[Auditing]: ../Farming/Auditing.md
[Slots]: ../Slots.md
[Plotting]: ../Farming/Plotting.md
[Pieces]: ../Archival_history/Pieces.md
[Segments]: ../Archival_history/Segments.md

> [!TIP]
> **With shards**
>
> Intermediate and leaf shard blocks are checked against a solution range wider than that of the beacon chain. The
> shard drawn for the farm must be that leaf shard, or a leaf shard below that intermediate shard. A beacon chain block
> also checks that the shard segments in its body are not confirmed already and continue those included before. See
> [Shard blocks].

[Shard blocks]: ../Sharding/Shard_blocks.md
