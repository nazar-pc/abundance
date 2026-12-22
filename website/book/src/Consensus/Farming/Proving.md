# Proving

An audit that finds a chunk close enough to the challenge of a slot gives the farm a candidate, not yet a solution.
Proving turns the candidate into a [`Solution`]. A solution holds the chunk, the Proof-of-Space proof that masks it in
the plot, and the proofs that place it in global history. Anyone can check it with the block that carries it and the
super segment headers of the chain, without access to the plot.

This page describes proving step by step, what a solution contains and what it leaves out, how it ends up in a sealed
block, and what a verifier checks. It assumes [Proof-of-Space], [Pieces], [Farm commitments], [Plotting] and
[Auditing].

[`Solution`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html
[Proof-of-Space]: ../Primitives/Proof_of_Space.md
[Pieces]: ../Archival_history/Pieces.md
[Farm commitments]: Farm_commitments.md
[Plotting]: Plotting.md
[Auditing]: Auditing.md

> [!TIP]
> **From Subspace**
>
> Proving comes from Subspace. Subspace proves the chunk with KZG witnesses against a record commitment. Abundance uses
> Merkle proofs that end in a super segment root. A Subspace solution also carries the farmer's public key, and the
> block is signed with the matching key. An Abundance solution carries no key. Its sector ID depends on the farm's seal
> keys, so a seal made with another key makes the solution invalid.

## From candidate to solution

A candidate is an encoded chunk in the audited s-bucket of a sector whose distance is within the solution range (see
[Auditing]). In its simple reference form, the farm turns it into a solution like this:

1. **Find the record.** Look up which record of the sector the chunk belongs to. Its position in the sector is the
   piece offset. The sector layout maps the chunks of each s-bucket to their records (see [Plotting]).
2. **Regenerate the proofs.** Derive the Proof-of-Space seed of the record from the sector ID and the piece offset, and
   create its \\(2^{15} \\) proofs. If the audited s-bucket of this record has the placeholder proof, the chunk can't be
   proven, and the candidate is dropped.
3. **Unmask the record.** Read the \\(2^{15} \\) stored chunks of the record. XOR each with the hash of the proof for
   its s-bucket. This gives the chunks of the extended record as they were before plotting. The one at the audited
   s-bucket is the winning chunk.
4. **Recover the extended record.** Erasure decode the \\(2^{15} \\) chunks into all \\(2^{16} \\) chunks of the
   extended record (see [Erasure coding]).
5. **Build the chunk proof.** Build the Merkle tree over the \\(2^{16} \\) chunks, source chunks first. Its root is the
   record root. The chunk proof is the proof of the winning chunk at the position of the audited s-bucket. It has 16
   nodes.
6. **Add the history proofs.** Take the record proof, the segment root, the segment proof, the shard index and the
   local segment index from the piece header of the record. The farm stores the piece header of every record it
   plots.
7. **Reveal the shard membership commitment.** Take the farm's shard membership commitment for the shard rotation of
   the block, with the proof of its chain end (see [Farm commitments]). The rotation index follows from the number of
   the block that the solution is for.
8. **Assemble the solution.** Put all of the above together with the sector index, history size and piece offset that
   identify the record.

[Erasure coding]: ../Primitives/Erasure_coding.md

The Proof-of-Space proofs in step 2 are needed twice. They unmask the chunks, and the proof for the audited s-bucket
goes into the solution. The plot doesn't store proofs. A proof is 160 bytes, five times the size of the chunk it masks,
so storing them would take five times the space of the plot itself. Regenerating them costs one table build for one
record.

Masking is what ties storage to plotting. The audit hash is computed from encoded chunks, which only exist in the plot.
The verifier recomputes the encoded chunk from the plain chunk and the proof, and checks that the proof is valid for the
seed of this record. A farm that kept no plot would have to build tables for every record of its sectors in every slot
to answer the same challenges (see [Why generating costs more than storing]).

[Why generating costs more than storing]: ../Primitives/Proof_of_Space.md#why-generating-costs-more-than-storing

Step 4 recovers the chunks that plotting dropped. The chunk proof is a proof in the tree over the whole extended record,
so building it needs every chunk, whichever half the winning chunk is in. The record root comes out of the same tree.
If the plot is intact, it is the record root the archiver committed to, and the record proof from the piece header
proves it in the segment.

A farm can have candidates in several sectors in one slot, and several in one sector. Each is proven the same way.

## What a solution proves

A solution proves two things about the same chunk: that it is part of global history, and that it is stored in a
sector of the farm and wins the audit there.

```d2
...@src/prelude

grid-columns: 2

seal: "Seal and shard membership commitment"
farm_commitments_root: "Farm commitments root"
sector_id: "Sector ID"
pos_proof: "Proof-of-Space proof"
super_segment_root: "Super segment root (block header)"
segment_root: "Segment root"
record_root: "Record root"
chunk: "Chunk"

seal -> farm_commitments_root -> sector_id
sector_id -> pos_proof: "seed"
pos_proof -> chunk: "masks"
chunk -> record_root: "chunk proof"
record_root -> segment_root: "record proof"
segment_root -> super_segment_root: "segment proof"
```

The chain from the chunk to the super segment root is the chain of a piece with one more level. A piece carries its
record, so the verifier computes the source chunks root and then the record root from it. A solution carries only one
chunk. It proves the chunk in the tree over all \\(2^{16} \\) chunks of the extended record, so it carries the record
root itself. From the record root up, the proofs are the same as in the piece (see [Verifying a piece]).

[Verifying a piece]: ../Archival_history/Pieces.md#verifying-a-piece

The other chain starts from the block. The seal and the revealed shard membership commitment give the farm commitments
root. With the sector index and history size it gives the sector ID. The sector ID and the piece offset
give the seed that the Proof-of-Space proof must be valid for. The hash of that proof masks the chunk, and the distance
is computed from the encoded chunk.

## What a solution contains

The exact layout is in the rustdoc of [`Solution`]. Every field has a fixed size, so a solution has a fixed size too.
Its contents fall into four groups:

- **The chunk and its history proofs.** The chunk, its chunk proof, the record root and record proof, the segment root
  and segment proof, and the shard index and local segment index of the segment.
- **The record.** The sector index, the history size of the sector and the piece offset of the record in the sector.
- **The Proof-of-Space proof** for the audited s-bucket of the record ([`PosProof`]).
- **The farm.** The shard membership commitment revealed for the shard rotation of the block, with the proof of its
  chain end in the shard membership commitments tree.

[`PosProof`]: /rust-docs/ab_core_primitives/pos/struct.PosProof.html

The chunk is carried unmasked. The chunk proof, the record root and everything above them commit to history as it was
archived, which is the same for every farm. The encoded chunk is different in every plot. The verifier computes it from
the chunk and the proof.

### What is not in a solution

A solution carries no public key and no other identifier of the farm (see [Farm identity and seal keys]). The farm's
keys enter through the farm commitments root instead.

[Farm identity and seal keys]: Farm_identity_and_seal_keys.md

Neither the farm commitments root nor the sector ID is in the solution. The verifier recomputes them from the revealed
shard membership commitment, its proof and the seal of the block (see [How verifiers get the roots]). This also binds
the solution to the farm's seal keys: someone who copies a solution into a block of their own can't seal that block.

[How verifiers get the roots]: Farm_commitments.md#how-verifiers-get-the-roots

Values that follow from what the verifier already knows aren't carried either. The shard rotation index follows from
the block number. The audited s-bucket follows from the sector ID and the slot's challenge. The piece index, the
segment index and the position of the segment in its super segment follow from the sector ID, the piece offset, the
history size and the super segment headers (see [Piece indices that are not carried]).

[Piece indices that are not carried]: ../Archival_history/Pieces.md#piece-indices-that-are-not-carried

## From solution to sealed block

The farmer sends the solution to its node. When Proof-of-Time reaches slot `s + block_authoring_delay`, the node can
build a block for slot `s`, the slot of the challenge, with the solution in its block header (see [Block production and
sealing]). The node then asks the farm to seal the block, identifying it by the shard membership commitments root that
it recomputes from the solution. It sends the pre-seal hash, the hash of the block header without its seal. The solution
is part of the block header, so the pre-seal hash covers it.

[Block production and sealing]: ../Blocks/Block_production_and_sealing.md

The farm signs the pre-seal hash with its next unused seal key. The seal holds the signature, the key index and the
proof of the key in the seal key commitments tree (see [Farm identity and seal keys]). The node completes the block
header with the seal.

> [!TIP]
> **With shards**
>
> The solution ranges of the farm's intermediate shard and leaf shard are at least as wide as that of the beacon chain.
> So one solution can be valid for up to three blocks in the same slot: on the beacon chain, the intermediate shard and
> the leaf shard. Each block has its own pre-seal hash, so each is sealed with its own seal key (see
> [Farming on many chains]).

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md

## How a solution is checked

A solution is checked as part of the block that carries it. [Block verification] lists all checks of a block. For the
solution, the verifier uses the slot, Proof-of-Time output, solution range, block number, seal and pre-seal hash of the
block, the genesis root of the chain, and super segment headers. The checks run in this order
([`Solution::verify_full()`]):

1. **Farm commitments root and sector ID.** Derive the shard rotation index from the block number. Recompute the farm
   commitments root from the revealed shard membership commitment, its proof and the seal. Only a seal from which no
   seal key commitments root can be recovered fails here. Derive the sector ID from the farm commitments root, the
   sector index and the history size.
2. **Proof-of-Space.** Derive the global challenge, the sector slot challenge and the audited s-bucket as described in
   [Auditing]. The Proof-of-Space proof must be valid for the seed of the sector ID and the piece offset, at that
   s-bucket.
3. **Distance.** XOR the chunk with the hash of the proof. The distance of this encoded chunk must be within the
   solution range, as described in [Auditing].
4. **Chunk proof.** The chunk proof must prove the chunk against the record root, at the position of the audited
   s-bucket.
5. **History size.** The history size of the sector must not be larger than the current history size (see
   [Global history]).
6. **Piece offset.** The piece offset must be below `max_pieces_in_sector`.
7. **Sector validity.** The sector must be valid under the [Replot schedule] at the current history size.
8. **Piece index.** Derive the piece index from the sector ID, the piece offset and the history size (see [Plotting]).
   The super segment that contains its segment must exist.
9. **History proofs.** The record proof must prove the record root against the segment root, at the position of the
   piece in its segment. The segment proof must prove the segment root against the root of that super segment.

[Block verification]: ../Blocks/Block_verification.md
[`Solution::verify_full()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.verify_full
[Global history]: ../Archival_history/Global_history.md
[Replot schedule]: Replot_schedule.md

Beyond step 1, the shard membership commitment, its proof and the seal have no check of their own. If any of them is
wrong, the farm commitments root and the sector ID are different, and step 2 fails (see [How verifiers get the roots]).

Steps 1 to 4 use the block and values from earlier blocks. Steps 5 to 9 also use the current history size and super
segment headers, which are known only once the parent block is imported. So block verification runs steps 1 to 4 in
the part that can run for many blocks at once, and steps 5 to 9 once the parent block is imported
([`Solution::verify_stateless()`] and [`Solution::verify_piece()`]).

[`Solution::verify_stateless()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.verify_stateless
[`Solution::verify_piece()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.verify_piece

> [!TIP]
> **With shards**
>
> For a block of an intermediate or leaf shard, step 2 is preceded by a shard check. The shard drawn for the farm from
> its farm commitments root and revealed shard membership commitment must be that leaf shard, or a leaf shard below
> that intermediate shard. The solution range is multiplied by the number of intermediate shards or by the total number
> of leaf shards (see [Shard assignment]).

[Shard assignment]: ../Sharding/Shard_assignment.md

## Time budget

Proving has to finish within the `block_authoring_delay` slots between the challenge and the block (see [Time budget of
auditing]). Most of it goes into building the Proof-of-Space tables for the seed of the winning record (see
[Proof-of-Space]). That is the same work as for one record during plotting, and it can use several cores in parallel, so
most farms are expected to finish within a single slot. Proving also reads all stored chunks of that record. A sector
stores its chunks grouped by s-bucket, so these are \\(2^{15} \\) separate reads of 32 bytes, one in every s-bucket that
holds a chunk of the record (see [Plotting]).

[Time budget of auditing]: Auditing.md#time-budget

The [`ab_farmer_components::proving`] module implements the steps above. It proves the candidates of a sector best
first, in order of their distance.

[`ab_farmer_components::proving`]: /rust-docs/ab_farmer_components/proving/index.html
