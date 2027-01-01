# Block verification

A node imports a block only after checking it against every consensus rule. This includes blocks the node built
itself. Verification is split into two parts ([`BlockVerification`]). The concurrent part needs only the block, the
headers of its ancestors and the block number of the best block. So a node can check many blocks at once, while their
parents are still being imported. Most of the work is in this part, including Proof-of-Space and Proof-of-Time. The
sequential part runs once the parent block is imported.

[`BlockVerification`]: /rust-docs/ab_client_block_verification/trait.BlockVerification.html

This page lists the rules that make a beacon chain block valid, in the order in which they are checked.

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
- **Next solution range.** Present only in blocks whose block number is a multiple of `retarget_interval`, starting with
  block `2 · retarget_interval`. Its value follows from the retarget interval before the last one (see
  [The solution range]).
- **Slot iterations.** The number of iterations that applies right after the parent's slot. It is the parent's value,
  unless a Proof-of-Time parameters change in the parent takes effect by then.
- **Proof-of-Time parameters change.** The parent's pending change until it takes effect, or a new change in an
  injection block (see [Proof-of-Time in blocks]).
- **Number of shards.** The parent's number of shards, so that every node uses the same hierarchy of shards.

[`derive_consensus_parameters()`]: /rust-docs/ab_client_consensus_common/consensus_parameters/fn.derive_consensus_parameters.html
[The solution range]: ../Farming/Auditing.md#the-solution-range
[Proof-of-Time in blocks]: Proof_of_Time_in_blocks.md

The super segment root is the one consensus parameter that is not checked here. It needs the parent imported, so the
sequential part checks it.

### Shard rotation and shard membership entropy

The block number determines the shard rotation index ([`ShardRotationIndex`]), which selects the shard membership
commitment that the solution must reveal (see [Farm commitments]). It also selects the earlier beacon chain block, on
the same chain, whose Proof-of-Time output is `shard_membership_entropy`. That entropy assigns the farm to a leaf shard
(see [Shard assignment]). The beacon chain accepts solutions of farms from every shard, so nothing is checked with it
here.

[`ShardRotationIndex`]: /rust-docs/ab_core_primitives/solutions/struct.ShardRotationIndex.html
[Farm commitments]: ../Farming/Farm_commitments.md

### Solution

The first half of the solution check follows: steps 1 to 4 of [How a solution is checked]
([`Solution::verify_stateless()`]). They check the seal and the sector ID, the distance, the Proof-of-Space proof and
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
([`Solution::verify_piece()`]). They check the history size and piece offset of the solution, the validity of its sector
under the [Replot schedule], and the proofs of its piece against global history. The current history size of the block
comes from the latest super segment that blocks before it created (see [History size]).

[`Solution::verify_piece()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.verify_piece
[Replot schedule]: ../Farming/Replot_schedule.md
[History size]: ../Archival_history/Global_history.md#history-size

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

> [!TIP]
> **With shards**
>
> Intermediate and leaf shard blocks are checked against a wider solution range (see [Farming on many chains]), and the
> farm must be assigned to the shard (see [Shard assignment]). They have no consensus parameters and no checkpoints. The
> beacon chain block they reference is checked instead, and their Proof-of-Time outputs are compared with those of the
> beacon chain (see [The beacon chain reference]). A beacon chain block also has to follow rules for the segments of
> shards that it includes (see [Sharded history]).

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md
[Shard assignment]: ../Sharding/Shard_assignment.md
[The beacon chain reference]: ../Sharding/Shard_blocks.md#the-beacon-chain-reference
[Sharded history]: ../Sharding/Sharded_history.md
