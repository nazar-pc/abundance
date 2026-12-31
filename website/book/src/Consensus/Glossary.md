# Glossary

A short definition of each term, with a link to the page that explains it.

## Chains and blocks

- **Archiving point:** the block number that the next best block confirms. Other blocks at or below it are rejected
  ([Confirmation]).
- **Beacon chain:** the chain at the top of the hierarchy, the shard with index 0 ([Shard hierarchy]).
- **Beacon chain reference:** the beacon chain block that an intermediate or leaf shard block references, which decides
  the values it is checked with ([The beacon chain reference]).
- **Best block:** the last block of the best chain, which a node extends ([Fork choice]).
- **Best chain:** the chain with the highest total weight of its blocks ([Fork choice]).
- **Block number:** the height of a block in its chain ([Overview]).
- **Block root:** the identifier of a block, the root of a Merkle tree over the parts of its header ([The block root]).
- **Body root:** the root that commits to the body of a block ([The body]).
- **Confirmed:** a block that can't be replaced anymore ([Confirmation]).
- **Genesis root:** the block root of the genesis block, which identifies the chain ([Genesis and bootstrap]).
- **Pre-seal hash:** the hash of a block header without its seal, which the seal signs ([The pre-seal hash]).
- **Seal:** the one-time signature of a block by the farm whose solution it carries ([Block production and sealing]).
- **State root:** the root that commits to the state of contracts ([The state root]).

[Shard hierarchy]: Sharding/Shard_hierarchy.md
[The beacon chain reference]: Sharding/Shard_blocks.md#the-beacon-chain-reference
[Fork choice]: Blocks/Confirmation.md#fork-choice
[Overview]: Overview.md#terms
[The block root]: Blocks.md#the-block-root
[The body]: Blocks.md#the-body
[Confirmation]: Blocks/Confirmation.md
[The pre-seal hash]: Blocks.md#the-pre-seal-hash
[Block production and sealing]: Blocks/Block_production_and_sealing.md
[The state root]: Blocks.md#the-state-root

## Time

- **Checkpoint:** one of 8 outputs in the course of a slot, the last one being the output of the slot. They let a slot
  be verified in parallel ([Proof-of-Time]).
- **Entropy injection:** mixing entropy from an earlier block into the Proof-of-Time chain ([Entropy injection]).
- **External entropy:** the hash of a Bitcoin block that nobody can know before launch, the start of the Proof-of-Time
  chain ([Genesis and bootstrap]).
- **Future slot:** the slot `block_authoring_delay` slots after the slot of a block ([Future Proof-of-Time]).
- **Global challenge:** the challenge that all farms audit in a slot, derived from its Proof-of-Time output
  ([Auditing]).
- **Injection block:** a block that schedules an entropy injection, one in every `entropy_injection_interval` blocks
  ([Entropy injection]).
- **Proof-of-Time:** a computation that proves that time has passed ([Proof-of-Time]).
- **Slot:** one step of the Proof-of-Time chain, about one second ([Slots]).
- **Timekeeper:** whoever computes the Proof-of-Time chain and announces its outputs ([Timekeepers]).

[Proof-of-Time]: Primitives/Proof_of_Time.md
[Entropy injection]: Blocks/Proof_of_Time_in_blocks.md#entropy-injection
[Genesis and bootstrap]: Blocks/Genesis_and_bootstrap.md
[Future Proof-of-Time]: Blocks/Proof_of_Time_in_blocks.md#future-proof-of-time
[Auditing]: Farming/Auditing.md
[Slots]: Slots.md
[Timekeepers]: Slots.md#timekeepers

## History

- **Archived history segment:** the 256 pieces made from a recorded history segment ([Pieces]).
- **Archiving:** turning confirmed blocks into segments and pieces ([Archival history]).
- **Chunk:** 32 bytes of a record ([Pieces]).
- **Distributed Storage Network (DSN):** the farmers and nodes from which any piece of history can be retrieved
  ([The Distributed Storage Network]).
- **Erasure coding:** adding parity data to source data, such that any half of the result is enough to recover all of it
  ([Erasure coding]).
- **Global history:** the history of all shards, with their segments ordered by the beacon chain ([Global history]).
- **History size:** the number of segments in global history ([History size]).
- **Local segment index:** the number of a segment in the history of its own shard ([Segments]).
- **Own segments:** the segments that a block includes from the history of its own shard
  ([Including new segments in blocks]).
- **Piece:** a record with its proofs, the unit that farms plot ([Pieces]).
- **Piece index:** the number of a piece in global history ([Global indices]).
- **Record:** 1 MiB of archived history ([Pieces]).
- **Recorded history segment:** 128 MiB of confirmed blocks ([Segments]).
- **Segment:** a recorded history segment together with the archived history segment made from it ([Segments]).
- **Segment header:** the index and the root of a segment, linked to the previous segment header ([Segment headers]).
- **Segment index:** the number of a segment in global history ([Global indices]).
- **Segment root:** the root of a Merkle tree over the records of a segment ([Pieces]).
- **Super segment:** the segments that one beacon chain block adds to global history ([Global history]).
- **Super segment root:** the root of a Merkle tree over the segments of a super segment, which pieces are proven
  against ([Global history]).

[Archival history]: Archival_history.md
[Pieces]: Archival_history/Pieces.md
[The Distributed Storage Network]: Archival_history/Retrieval_and_storage.md#the-distributed-storage-network
[Global history]: Archival_history/Global_history.md
[History size]: Archival_history/Global_history.md#history-size
[Segments]: Archival_history/Segments.md
[Global indices]: Archival_history/Global_history.md#global-indices
[Erasure coding]: Primitives/Erasure_coding.md
[Including new segments in blocks]: Archival_history/Segments.md#including-new-segments-in-blocks
[Segment headers]: Archival_history/Segments.md#segment-headers

## Farming

- **Auditing:** checking in every slot whether a farm has a chunk close enough to the challenge ([Auditing]).
- **Candidate:** an audited chunk within the solution range, before it is turned into a solution ([Auditing]).
- **Encoded chunk:** a chunk of an extended record masked with the hash of a Proof-of-Space proof, as plots store it
  ([Plotting]).
- **Farm:** an identity with its plots and seal keys, at most \\( 2^{16} \\) sectors ([Farming]).
- **Farm commitments:** the shard membership commitments and the seal key commitments of a farm ([Farm commitments]).
- **Farm commitments root:** the root of everything a farm commits to before plotting, a part of every sector ID
  ([Farm commitments]).
- **Farmer:** whoever runs one or more farms ([Farming]).
- **Piece offset:** the position of a piece in a sector ([Piece selection]).
- **Plot:** the disk space of a farm ([Plotting]).
- **Plotting:** filling a sector with encoded pieces ([Plotting]).
- **Proof-of-Space:** a function that turns a seed into proofs that mask the chunks of a plot, so that keeping the plot
  is cheaper than computing it when it is needed ([Proof-of-Space]).
- **Proving:** turning a winning chunk into a solution ([Proving]).
- **Replot point:** the history size at which a sector has to be plotted again ([Replot points]).
- **Retarget:** the adjustment of the solution range every `retarget_interval` blocks ([The solution range]).
- **S-bucket:** one of the \\( 2^{16} \\) positions in an extended record. A sector stores the chunks of all its records
  at the same position together, and an audit reads them ([Sector layout]).
- **Seal key:** one of the one-time keys of a farm ([Farm identity and seal keys]).
- **Seal key commitments:** the Merkle tree over all seal keys of a farm, whose root is fixed before plotting
  ([Farm commitments]).
- **Sector:** the part of a plot that is plotted at once, about 1 GiB ([Plotting]).
- **Sector ID:** the hash that everything in a sector depends on ([Sector identity]).
- **Sector index:** the number of a sector in its farm ([Sector identity]).
- **Solution:** the proof that a farm stores a winning chunk ([Proving]).
- **Solution distance:** how far an audited chunk is from the challenge. A smaller distance is a higher quality
  ([Auditing]).
- **Solution range:** how close to the challenge a chunk has to be to win ([The solution range]).

[Farming]: Farming.md
[Farm commitments]: Farming/Farm_commitments.md
[Plotting]: Farming/Plotting.md
[Proof-of-Space]: Primitives/Proof_of_Space.md
[Proving]: Farming/Proving.md
[Replot points]: Farming/Replot_schedule.md#replot-points
[Sector layout]: Farming/Plotting.md#sector-layout
[Farm identity and seal keys]: Farming/Farm_identity_and_seal_keys.md
[Sector identity]: Farming/Plotting.md#sector-identity
[Piece selection]: Farming/Plotting.md#piece-selection
[The solution range]: Farming/Auditing.md#the-solution-range

## Shards

- **Base block:** the beacon chain block that first includes a segment of a shard ([Sharded history]).
- **Child shard, parent shard:** a shard directly below or above another one ([Shard hierarchy]).
- **Intermediate shard:** a shard below the beacon chain that collects the blocks of its leaf shards
  ([Shard hierarchy]).
- **Leaf shard:** a shard at the lowest level, the only kind with transactions ([Shard hierarchy]).
- **Phantom shard:** a shard index that no block can have ([Phantom shards]).
- **Shard:** any chain of the hierarchy ([Sharding]).
- **Shard confirmation window:** the blocks after a base block in which a shard can still replace its segments
  ([Sharded history]).
- **Shard membership commitment:** a secret value that a farm reveals in its solutions, a new one for each rotation.
  Together with shard membership entropy, it decides the shard of the farm ([Farm commitments]).
- **Shard membership entropy:** the random value that all farms share in a rotation ([Shard assignment]).
- **Shard rotation:** the period for which farms stay on the same shards ([Rotations]).

[Sharded history]: Sharding/Sharded_history.md
[Phantom shards]: Sharding/Shard_hierarchy.md#phantom-shards
[Sharding]: Sharding.md
[Shard assignment]: Sharding/Shard_assignment.md
[Rotations]: Sharding/Shard_assignment.md#rotations
