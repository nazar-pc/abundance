# Parameters

This page lists the values that shape the protocol. Other pages use them by name and explain what they do. All values
here are the ones planned for production. Chains for development and testing use other values for some of them, so that
things that normally take long happen sooner.

Parameters fall into three groups: constants that never change on a chain, values that a chain carries and can change,
and numbers that are fixed by data formats.

## Consensus constants

These are the fields of [`ConsensusConstants`] and of [`PotConsensusConstants`] in it. They are the same for the whole
life of a chain. Times assume a block every 12 s.

[`ConsensusConstants`]: /rust-docs/ab_client_consensus_common/struct.ConsensusConstants.html
[`PotConsensusConstants`]: /rust-docs/ab_client_consensus_common/struct.PotConsensusConstants.html

### Slots and blocks

| Constant                    | Value                    | What it sets                                                  | See                |
|-----------------------------|--------------------------|---------------------------------------------------------------|--------------------|
| `slot_duration`             | 1 s                      | How long a slot is meant to take                              | [Slot iterations]  |
| `slot_probability`          | 1/12                     | Share of slots with a block, so a block about every 12 s      | [Solution range]   |
| `block_authoring_delay`     | 4 slots                  | Time to create a solution before a block can be produced      | [Slot numbers]     |
| `retarget_interval`         | 200 blocks, about 40 min | How often the solution range is adjusted                      | [Solution range]   |
| `max_block_timestamp_drift` | 30 s                     | How far a block timestamp can be ahead of the verifier's time | [Block timestamps] |

[Slot iterations]: Slots.md#slot-iterations
[Solution range]: Farming/Auditing.md#the-solution-range
[Slot numbers]: Slots.md#slot-numbers
[Block timestamps]: Slots.md#block-timestamps

### Confirmation and entropy

| Constant                           | Value                    | What it sets                                                     | See                 |
|------------------------------------|--------------------------|------------------------------------------------------------------|---------------------|
| `block_confirmation_depth`         | 200 blocks, about 40 min | Depth at which a block can't be replaced anymore and is archived | [Confirmation]      |
| `entropy_injection_interval`       | 100 blocks, about 20 min | How often entropy is mixed into the Proof-of-Time chain          | [Entropy injection] |
| `entropy_injection_lookback_depth` | 2 intervals              | How far back the block that provides the entropy is              | [Entropy injection] |
| `entropy_injection_delay`          | 15 slots                 | Slots between an injection block and the slot of the injection   | [Entropy injection] |

[Confirmation]: Blocks/Confirmation.md
[Entropy injection]: Blocks/Proof_of_Time_in_blocks.md#entropy-injection

### Plotting

| Constant                  | Value       | What it sets                                                  | See               |
|---------------------------|-------------|---------------------------------------------------------------|-------------------|
| `max_pieces_in_sector`    | 1000 pieces | Size of a sector, and with it the size of the largest farm    | [Piece selection] |
| `recent_segments`         | 5 segments  | How many of the newest segments count as recent history       | [Piece selection] |
| `recent_history_fraction` | 1/2         | Share of the pieces in a sector that come from recent history | [Recent history]  |

[Piece selection]: Farming/Plotting.md#piece-selection
[Recent history]: Farming/Replot_schedule.md#recent-history-in-every-sector

<!-- TODO: update if recent_segments starts counting super segments or comes from chain state -->

### Shards

| Constant                           | Value                         | What it sets                                                           | See                      |
|------------------------------------|-------------------------------|------------------------------------------------------------------------|--------------------------|
| `shard_rotation_interval`          | 360 blocks, about 72 min      | How long a farm stays on a shard                                       | [Rotations]              |
| `shard_rotation_delay`             | 200 blocks, about 40 min      | Blocks between the entropy of a rotation and its start                 | [Rotations]              |
| `shard_confirmation_depth`         | 1080 blocks, about 3 h 36 min | How long the beacon chain waits for a shard to replace its segments    | [Sharded history]        |
| `min_beacon_chain_reference_depth` | 2 blocks                      | How recent the beacon chain block that a shard block references can be | [Beacon chain reference] |
| `max_beacon_chain_reference_depth` | 8 blocks                      | How old the beacon chain block that a shard block references can be    | [Beacon chain reference] |

[Rotations]: Sharding/Shard_assignment.md#rotations
[Sharded history]: Sharding/Sharded_history.md
[Beacon chain reference]: Sharding/Shard_blocks.md#which-block-is-referenced

### How the constants depend on each other

Constants can't be chosen one by one. These relations must hold, and they are checked when the node is compiled:

- `entropy_injection_interval · entropy_injection_lookback_depth` is at least `block_confirmation_depth`, so that the
  block that provides injected entropy is confirmed (see [Why the lookback]).
- `retarget_interval` is at least `block_confirmation_depth`, so that the blocks that a solution range is derived from
  are confirmed (see [Solution range]).
- `shard_rotation_delay` is at least `block_confirmation_depth`, so that the block that provides the entropy of a
  rotation is confirmed (see [Rotations]).
- `shard_confirmation_depth` is larger than `shard_rotation_interval`, so that farms of several rotations can replace a
  wrong segment (see [Why the wait is long]).
- `entropy_injection_delay` is more than `block_authoring_delay + 1`, so that injected entropy is really mixed in and
  known to timekeepers in time (see [Why the delay]).
- `entropy_injection_interval` is larger than `entropy_injection_delay`, so that one injection takes effect before the
  next one is scheduled (see [Why injections don't overlap]).

[Why the lookback]: Blocks/Proof_of_Time_in_blocks.md#why-the-lookback
[Why the wait is long]: Sharding/Sharded_history.md#why-the-wait-is-long
[Why the delay]: Blocks/Proof_of_Time_in_blocks.md#why-the-delay
[Why injections don't overlap]: Blocks/Proof_of_Time_in_blocks.md#why-injections-dont-overlap

The network also has to deliver a block much faster than blocks are produced, because blocks that are still on their way
when another one is produced are wasted. This is what decides `slot_probability`, and `block_confirmation_depth` follows
from it.

[How much space has to be honest] shows how the block time, `block_confirmation_depth`, `entropy_injection_interval` and
the amount of space per shard were chosen together, and what other values would mean for security.

[How much space has to be honest]: Security.md#how-much-space-has-to-be-honest

## Values that change

These are not constants. A chain starts with a first value, and later blocks can change it:

| Value                 | First value                    | How it changes                                             | See                    |
|-----------------------|--------------------------------|------------------------------------------------------------|------------------------|
| Solution range        | About 1 TiB of plotted pieces  | Every `retarget_interval` blocks, by at most a factor of 4 | [Solution range]       |
| `slot_iterations`     | About 206.5 million iterations | Only increases, so that a slot keeps taking about 1 s      | [Slot iterations]      |
| `num_shards`          | Set in the genesis block       | Only increases, by a decision of the community             | [The number of shards] |
| Maximum block size    | 5 MiB                          | Expected to grow over time                                 | [Block size]           |
| Proof-of-Time entropy | External entropy               | With every injection                                       | [Entropy injection]    |

[The number of shards]: Sharding/Shard_hierarchy.md#the-number-of-shards
[Block size]: Blocks/Block_verification.md#archiving-point-and-block-size

[Genesis and bootstrap] describes the genesis block and the external entropy.

[Genesis and bootstrap]: Blocks/Genesis_and_bootstrap.md

<!-- TODO: update how `slot_iterations`, `num_shards` and the maximum block size change once these mechanisms are
     decided -->

## Where derived values come from

Many rules take inputs from earlier blocks. This is how far back they look from block `n` at slot `s`, with the values
above:

| Value                    | Derived from                                                              | Distance          | See                                |
|--------------------------|---------------------------------------------------------------------------|-------------------|------------------------------------|
| Global challenge         | Proof-of-Time output of slot `s`, and `s`                                 | none              | [The Proof-of-Time chain]          |
| Solution range           | Block `n - 1`                                                             | 1 block           | [Solution range]                   |
| Next solution range      | Blocks `n - 2 · retarget_interval` and `n - retarget_interval`            | 400 blocks        | [Solution range]                   |
| Slot iterations          | Block `n - 1`                                                             | 1 block           | [Slot iterations]                  |
| Injected entropy         | Block `n - entropy_injection_interval · entropy_injection_lookback_depth` | 200 blocks        | [Entropy injection]                |
| History size             | Super segments created by blocks up to `n - 1`                            | 1 block or more   | [History size]                     |
| Own segments             | Segments ending at block `n - block_confirmation_depth - 1`               | 201 blocks        | [Including new segments in blocks] |
| Segments of other shards | Block `n - block_confirmation_depth - shard_confirmation_depth`           | 1280 blocks       | [Sharded history]                  |
| Shard membership entropy | Block `shard_rotation_index · shard_rotation_interval`                    | 200 to 559 blocks | [Rotations]                        |
| Archiving point          | Best block: `best_number + 1 - block_confirmation_depth`                  | 199 below best    | [Confirmation]                     |

[The Proof-of-Time chain]: Slots.md#the-proof-of-time-chain
[History size]: Archival_history/Global_history.md#history-size
[Including new segments in blocks]: Archival_history/Segments.md#including-new-segments-in-blocks

Forks can differ in everything that comes from the last `block_confirmation_depth` blocks: the solution ranges, slot
iterations and a pending Proof-of-Time parameters change. Injected entropy and shard membership entropy come from
confirmed blocks, which all chains that can still be extended share. So does the history size, because super segments
contain only segments that were confirmed before.

Block 1 is an exception for the history size and own segments, and rotation 0 for shard membership entropy (see
[Genesis and bootstrap] and [Rotations]).

Consensus deliberately uses no state. A light client that downloads only block headers can check all of these values,
except the segments and the history size, which need block bodies.

## Numbers fixed by formats

These numbers are part of data formats, proofs and Merkle trees. Changing one means a different protocol.

### History and plots

| What                         | Number                                             | See                            |
|------------------------------|----------------------------------------------------|--------------------------------|
| Record                       | 1 MiB, \\( 2^{15} \\) chunks of 32 bytes           | [Pieces]                       |
| Records in a segment         | 128 source and 128 parity                          | [Pieces]                       |
| Segments in a super segment  | at most \\( 2^{20} - 1 \\)                         | [Global history]               |
| S-buckets in a sector        | \\( 2^{16} \\), one for each chunk after extending | [Plotting]                     |
| Sectors in a farm            | at most \\( 2^{16} \\)                             | [Why the farm size is limited] |
| Ratio between replot periods | 4                                                  | [Replot periods]               |
| Proof-of-Space `K`           | 20                                                 | [Proof-of-Space]               |

[Pieces]: Archival_history/Pieces.md
[Global history]: Archival_history/Global_history.md#limit-on-segments
[Plotting]: Farming/Plotting.md
[Why the farm size is limited]: Sharding/Farming_on_many_chains.md#why-the-size-of-a-farm-is-limited
[Replot periods]: Farming/Replot_schedule.md#replot-periods
[Proof-of-Space]: Primitives/Proof_of_Space.md#parameters

### Blocks, farms and shards

| What                                    | Number                               | See                           |
|-----------------------------------------|--------------------------------------|-------------------------------|
| Proof-of-Time checkpoints in a slot     | 8                                    | [Proof-of-Time]               |
| Own segments in a block                 | at most 255                          | [Global history]              |
| Child shard blocks in a block           | at most 65535                        | [Shard blocks]                |
| Seal keys of a farm                     | \\( 2^{20} \\)                       | [Farm identity and seal keys] |
| Shard membership commitments of a farm  | \\( 2^8 \\) chains of \\( 2^{10} \\) | [Farm commitments]            |
| Intermediate shards                     | at most 1023                         | [Shard hierarchy]             |
| Leaf shards for each intermediate shard | at most 1023                         | [Shard hierarchy]             |

[Proof-of-Time]: Primitives/Proof_of_Time.md
[Shard blocks]: Sharding/Shard_blocks.md#rules-for-included-blocks
[Farm identity and seal keys]: Farming/Farm_identity_and_seal_keys.md
[Farm commitments]: Farming/Farm_commitments.md
[Shard hierarchy]: Sharding/Shard_hierarchy.md

[Hash sizes] lists which hashes are 16 and which are 32 bytes long, and what that means for security. The parameters of
the signature scheme are in [Parameters of seals].

[Hash sizes]: Security.md#hash-sizes
[Parameters of seals]: Primitives/One_time_signatures.md#parameters-of-seals
