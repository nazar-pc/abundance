# Farm commitments

Farms don't register anywhere, yet verifiers have to know two things about a farm that finds a solution: which shard it
belongs to and which keys may seal its blocks. A farm fixes both before it plots its first sector, by committing to
them:

- **Shard membership commitments** decide the shard of the farm. Anyone can farm without permission, and space has to be
  spread roughly evenly over all shards, so a farm must not be able to choose its shard. The assignment also has to stay
  hidden until the farm finds a solution. If it was known in advance, the farms of one shard could be attacked together,
  which would threaten the safety of that shard. So each shard rotation has its own secret value, which the farm reveals
  only in a solution.
- **Seal key commitments** decide who can seal blocks. Each seal key signs only once, so a farm has a large but limited
  number of them. The farm commits to the public keys of all of them, and a seal shows that its key is one of them.

Every block header carries a revealed value and a seal key, both with a proof, so the proofs have to be small. This is
why both sets of values are committed to with trees, and why the shard membership commitments also use hash chains.

The roots of both are then hashed into a single farm commitments root, which is an input of the ID of every sector of
the farm. This ties the shard, the seal keys and the plotted space together. A farm can't change its shard assignment or
its seal keys without replotting everything, and nobody else can seal blocks with its solutions.

This page describes the two commitments, how they combine, and how verifiers recompute the root from a block without the
root ever being sent. [Farm identity and seal keys] describes the identity and the keys the commitments are made
from.

[Farm identity and seal keys]: Farm_identity_and_seal_keys.md

```d2
...@src/prelude

chains: "2⁸ chains of\n2¹⁰ shard membership\ncommitments"
public_keys: "2²⁰ seal key public keys"
shard_root: "Shard membership\ncommitments root"
seal_root: "Seal key\ncommitments root"
seal_type: "Seal type"
farm_root: "Farm\ncommitments\nroot"
sector: "Sector index,\nhistory size"
sector_id: "Sector ID"

chains -> shard_root: "tree over\nchain ends"
public_keys -> seal_root: "tree"
shard_root -> farm_root
seal_root -> farm_root
seal_type -> farm_root
farm_root -> sector_id
sector -> sector_id
```

## Keys bound to the chain and the farm

Every hash of farm commitments is keyed, with one key per purpose:

- The steps of shard membership commitment chains, the shard membership commitments tree and the farm commitments root
  use fixed keys, the same on every chain. The farm's secret seed keys only value 0 of each chain.
- The WOTS+C public seed of the farm's seal keys and the seal key commitments tree use keys derived with BLAKE3's
  `derive_key` from the genesis root and the farm's shard membership commitments root ([`SealKeyHashingKeys`]). They
  are different for every chain, and for every farm with its own shard membership commitments.

[`SealKeyHashingKeys`]: /rust-docs/ab_core_primitives/farm_commitments/struct.SealKeyHashingKeys.html

All inputs are public, so anyone can derive these keys. Each purpose has its own key (see [Keys as domain separators]).
The farm commitments root commits to the seal keys, so another chain gives another farm commitments root, and plots
made for one chain are useless on any other.

[Keys as domain separators]: ../Primitives/Hashing_and_Merkle_trees.md#keys-as-domain-separators

The genesis root matters for launch. The genesis block header carries a Proof-of-Time output derived from external
entropy, which becomes known only shortly before launch (see [Slots]). Without the genesis root, no farm can compute its
seal key commitments, because their keys are derived from the genesis root. So it can't compute its farm commitments
root, its sector IDs or the seeds of its Proofs-of-Space either, and nothing can be plotted before the chain starts.
All farms start from zero plotted space at the same time (see [Genesis and bootstrap]).

[Slots]: ../Slots.md#the-genesis-block
[Genesis and bootstrap]: ../Putting_it_together/Genesis_and_bootstrap.md

### Why only seal keys depend on the farm and the chain

Keys that differ between farms make the hash functions of different farms different. Without them, a single search for
a preimage or a second preimage targets the values of all farms at once, so each attempt is more likely to hit one of
them. With about \\(2^{20} \\) farms, an attack that costs \\(2^{128} \\) hashes against one farm costs about
\\(2^{108} \\) against some farm.

For seal keys this would be fatal. An attacker could build a path from a key of their own and vary its last node until
it matches the seal key commitments root of any farm. That key would then seal every solution of that farm. So the keys
of seal keys depend on the farm.

The keys of shard membership commitments can't depend on the farm without a per-farm value in every solution. Their root
is the first per-farm value a verifier computes, and the keys of seal keys are derived from it. Sharing them costs only
privacy, so they are fixed. Deriving them from the genesis root would only stop a search from starting before launch,
which is short compared to the life of the chain. All farms reveal values at the same chain and position in a rotation,
so a preimage search for the next value targets all of them at once. A hit after about \\(2^{108} \\) hashes reveals the
next shard of one farm, which the search can't choose, for one rotation, and the search has to finish before the farm
reveals the value itself.

## Shard membership commitments

A shard membership commitment is a 16-byte value. A farm reveals one of them in every solution, and the value depends
only on the shard rotation of the block. Together with `shard_membership_entropy`, it decides which leaf shard the farm
is assigned to in that rotation. The value must be secret until it is revealed, so that nobody can tell a farm's next
shard in advance. Yet every revealed value must be checkable against a root that the farm fixed before plotting.

### Hash chains

The values come from [`ShardMembershipCommitment::NUM_CHAINS`] hash chains, \\(2^8 \\) of them. Each chain has
[`ShardMembershipCommitment::CHAIN_LENGTH`] values, \\(2^{10} \\), followed by its chain end. That is \\(2^{18} \\)
values in all. A chain is computed as follows:

1. Value 0 is a hash keyed with the farm's secret [`ShardMembershipCommitmentsSeed`]. Its input is the chain index.
2. Each next value is a hash keyed with the fixed chain step key. Its input is the chain index, the index of the
   previous value and the previous value.
3. The value after the last one, at index \\(2^{10} \\), is the chain end. It is never revealed.

Every hash is truncated to 16 bytes. The farmer derives the seed from the farm's identity secret (see
[Farm identity and seal keys]). The seed is private to the farm and to the node it trusts, which needs it to follow the
farm's shard assignment (see [The farmer and its node]).

[`ShardMembershipCommitment::NUM_CHAINS`]: /rust-docs/ab_core_primitives/solutions/struct.ShardMembershipCommitment.html#associatedconstant.NUM_CHAINS
[`ShardMembershipCommitment::CHAIN_LENGTH`]: /rust-docs/ab_core_primitives/solutions/struct.ShardMembershipCommitment.html#associatedconstant.CHAIN_LENGTH
[`ShardMembershipCommitmentsSeed`]: /rust-docs/ab_core_primitives/farm_commitments/struct.ShardMembershipCommitmentsSeed.html
[The farmer and its node]: ../Farming.md#the-farmer-and-its-node

The chain index and the step index make every step a different function. Without them, all steps of all chains would
be the same function. One preimage search would then target every value the farm ever reveals at once. Two chains
that reached the same value would continue identically from there. Seals put the key index, the chain index and the
position into the hashes of their chains for the same reason (see [One-time signatures]).

[One-time signatures]: ../Primitives/One_time_signatures.md

### The tree over chain ends

The \\(2^8 \\) chain ends are the leaves of the shard membership commitments tree
([`ShardMembershipCommitmentsMerkleTree`]). It is a balanced tree with 16-byte nodes, keyed with a fixed key shared by
all farms (see [node sizes]). Its 16-byte root is the shard membership commitments root. The proof of a chain end has 8
nodes.

[`ShardMembershipCommitmentsMerkleTree`]: /rust-docs/ab_core_primitives/trees/type.ShardMembershipCommitmentsMerkleTree.html
[node sizes]: ../Primitives/Hashing_and_Merkle_trees.md#node-sizes

The leaves are chain ends, not values that will be revealed. So the sibling nodes in a revealed proof tell nothing about
the values of other chains.

### Which value a rotation reveals

Shard rotations are counted by the [`ShardRotationIndex`]. For a beacon chain block with block number `n`, it is
`(n - shard_rotation_delay) / shard_rotation_interval`, rounded down, where the subtraction stops at zero. All blocks
before `shard_rotation_interval + shard_rotation_delay` are therefore in rotation 0. The delay separates the block that
provides a rotation's `shard_membership_entropy` from the start of the rotation. It gives the node of a farm time to
start following the farm's next shard (see [Shard assignment]). It is also at least `block_confirmation_depth`, which
the chain specification asserts at compile time. So the block that provides the entropy is confirmed when the rotation
starts, all chains that can still be extended agree on the assignments, and a fork can't choose them. With the planned
`shard_rotation_interval` of 360 blocks and a block about every 12 s, a rotation lasts about 72 minutes.

[`ShardRotationIndex`]: /rust-docs/ab_core_primitives/solutions/struct.ShardRotationIndex.html
[Shard assignment]: ../Sharding/Shard_assignment.md

The rotation index selects a chain and a value in it, with integer division:

```text
chain_index = (rotation_index / CHAIN_LENGTH) % NUM_CHAINS
value_index = CHAIN_LENGTH - 1 - rotation_index % CHAIN_LENGTH
```

Each chain serves \\(2^{10} \\) consecutive rotations, and its values are revealed backwards. Rotation 0 reveals value
1023 of chain 0, one step before its chain end. Rotation 1 reveals value 1022, and rotation 1023 reveals value 0. Then
rotation 1024 reveals value 1023 of chain 1, and so on.

Revealing backwards is what keeps the next value secret. A verifier hashes the revealed value forward to the chain end
and checks the chain end against the root. Hashing forward from a revealed value only gives the values of earlier
rotations, which are already public. The value of the next rotation is a preimage of the current one. Computing it from
public data means inverting the hash. So after a reveal, outsiders know which chain and position come next, but not the
value, and so not the next shard.

The revealed value depends only on the rotation index. It doesn't depend on when the farm plotted or how often it wins.
A farm that wins several times in one rotation reveals the same value every time. The number of steps from the revealed
value to its chain end depends only on the rotation index too. So it is the same for all farms, and no farm can make its
blocks more expensive to verify than those of others.

After \\(2^{18} \\) rotations, chain 0 is used again, and the values of the previous cycle are revealed again. At about
72 minutes per rotation, that takes about 36 years. From then on, anyone who recorded a farm's earlier solutions can
compute its shard as soon as a rotation's entropy is known, before the farm reveals anything. That affects only the
privacy of the assignment. Producing a block still needs a seal from the farm.

### Why chains and a tree

The simplest construction is one tree with a leaf for every rotation. With \\(2^{18} \\) leaves of 16 bytes, a solution
would carry a proof of 18 nodes, 288 bytes, in addition to the value. Chains move part of that cost from proof size to
hashing. Each 4 times longer chain removes two levels of the tree, 32 bytes of proof. In exchange, verification takes up
to 4 times as many chain steps. At the other extreme, a single chain of \\(2^{18} \\) values needs no proof at all,
but takes up to \\(2^{18} \\) sequential hashes to verify.

\\(2^8 \\) chains of \\(2^{10} \\) values put the revealed value and its proof at 144 bytes. A verifier hashes at most
\\(2^{10} \\) chain steps, plus 8 tree nodes. That is the same order of work as recovering the public key from a seal,
which takes 2040 chain steps (see [One-time signatures]). The steps of one chain depend on each other, so they can't be
hashed in parallel. The chains of several blocks can still be hashed at once.

### What a solution reveals

A [`Solution`] carries the revealed shard membership commitment and the proof of its chain end. It doesn't carry the
rotation index or the chain index. The verifier derives the rotation index from the block. Every solution reveals the
value, also on the beacon chain, because the verifier recomputes the farm commitments root from it (see
[How verifiers get the roots](#how-verifiers-get-the-roots)).

[`Solution`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html

> [!TIP]
> **With shards**
>
> The revealed value, `shard_membership_entropy` and the farm commitments root decide the farm's leaf shard for the
> rotation. Blocks of that leaf shard and of its intermediate shard check it. A farm doesn't register or apply for a
> shard, so shard assignment is permissionless. [Shard assignment] describes the draw.

## Seal key commitments

A farm has [`WotsPlusCSealKeyIndex::NUM_KEYS`] WOTS+C seal keys, \\(2^{20} \\) of them, and seals every block with a
new one ([Farm identity and seal keys] describes how they are derived and used). The seal key commitments tree
([`SealKeyCommitmentsMerkleTree`]) has one leaf per seal key. The leaf at index `k` is the compressed 16-byte WOTS+C
public key of the seal key with index `k`. The tree is balanced, with 16-byte nodes, and keyed with the farm's own seal
key commitments tree key. Its 16-byte root is the seal key commitments root.

[`WotsPlusCSealKeyIndex::NUM_KEYS`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/struct.WotsPlusCSealKeyIndex.html#associatedconstant.NUM_KEYS
[`SealKeyCommitmentsMerkleTree`]: /rust-docs/ab_core_primitives/trees/type.SealKeyCommitmentsMerkleTree.html

A seal carries the key index, the signature and the proof of the public key in the tree, 20 nodes
([`SealKeyCommitmentProof`]). [One-time signatures] describes how a verifier recovers the public key from the signature.

[`SealKeyCommitmentProof`]: /rust-docs/ab_core_primitives/block/header/struct.SealKeyCommitmentProof.html

## The farm commitments root

The farm commitments root is a keyed hash of both roots and the seal type ([`FarmCommitmentsRoot::derive()`]), with the
fixed key `hash("farm-commitments-root")`:

```text
farm_commitments_root = keyed_hash(
    farm_commitments_root_key,
    shard_membership_commitments_root ‖ seal_key_commitments_root ‖ seal_type
)
```

[`FarmCommitmentsRoot::derive()`]: /rust-docs/ab_core_primitives/solutions/struct.FarmCommitmentsRoot.html#method.derive

The input is 33 bytes, one BLAKE3 block. The seal type ([`BlockHeaderSealType`]) is an input, so one root can't be
opened with seals of two different types.

[`BlockHeaderSealType`]: /rust-docs/ab_core_primitives/block/header/enum.BlockHeaderSealType.html

The root is 32 bytes, while the nodes of both trees are 16 bytes. The root is never sent, so its size costs no header
bytes. Two sets of commitments with the same root would let a farm choose between two shards. With 32 bytes, a collision
of the root itself is out of reach. The 16-byte shard membership commitments tree beneath it is the weaker point. A
collision inside it gives one root two valid shard membership commitments in each rotation of one chain, so during those
rotations the farm can reveal either and choose between two shards. [Security] compares the cost of attacks
on all of these hashes.

[Security]: ../Putting_it_together/Security.md

The root determines three things:

- **Sector IDs.** A sector ID is the hash of the sector index, the history size and the farm commitments root, keyed
  with a fixed key ([`SectorId::new()`]). Everything about the encoding of a sector derives from its ID (see
  [Plotting]).
- **Replot points.** The key that positions the replot points of the farm's sectors is derived from the root (see
  [Replot schedule]).
- **Shard assignment.** The draw of the farm's leaf shard is a hash keyed with the root (see [Shard assignment]).

[`SectorId::new()`]: /rust-docs/ab_core_primitives/sectors/struct.SectorId.html#method.new
[Plotting]: Plotting.md
[Replot schedule]: Replot_schedule.md

All three use the same root, so none of them can change without the others. A farm that wants other seal keys, other
shard membership commitments or another shard draw needs a new root. A new root gives new sector IDs, so the whole farm
has to be replotted. The reverse matters too. All sectors with the same farm commitments root share one shard draw.
The sector IDs under one root differ only in the sector index and the history size. There are only \\(2^{16} \\)
sector indices, and the replot schedule limits the history sizes at which a sector index is valid. So the space that
one draw assigns to a shard is bounded (see [Farming on many chains]).

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md

The farmer derives a farm's commitments from its identity secret, so a farm has one farm commitments root per chain.
Sectors of every history size share it.

## How verifiers get the roots

No root is sent. A block header carries the solution and the seal, as it would anyway. The verifier recomputes the farm
commitments root from them ([`Solution::farm_commitments_root()`]):

1. It derives the rotation index from the block, for a beacon chain block from its block number. It hashes the
   revealed shard membership commitment forward to its chain end. It computes the shard membership commitments root from
   the proof at the chain's index ([`Solution::shard_membership_commitments_root()`]).
2. It derives the keys of the farm's seal keys from that root and the genesis root of the chain.
3. It recovers the seal's public key from the signature and the pre-seal hash. It computes the seal key commitments root
   from the proof at the key index.
4. It hashes both roots and the seal type into the farm commitments root.

[`Solution::farm_commitments_root()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.farm_commitments_root
[`Solution::shard_membership_commitments_root()`]: /rust-docs/ab_core_primitives/solutions/struct.Solution.html#method.shard_membership_commitments_root

With that root it derives the sector ID and verifies the rest of the solution. There is no separate check of the
revealed value, of either proof or of the recovered public key. A seal made with a key the farm didn't commit to gives a
different farm commitments root. The sector ID and the Proof-of-Space seed then differ from those the sector was plotted
with, and the Proof-of-Space check fails. On an intermediate or leaf shard block, the shard is checked first, so a wrong
root usually fails there as a wrong shard. A wrong value or proof gives a different shard membership commitments root,
and with it different keys for the seal. Under different keys, the message digest of the signature has the required
digit sum only about once in 748 cases, as often as a signing attempt succeeds (see [One-time signatures]). So the seal
almost always recovers no public key at all. In the remaining cases it recovers a different root, which fails like any
other wrong root. Only two things are rejected on their own: a key index out of range, when the header is parsed, and a
signature whose message digest doesn't have the required digit sum, because no public key can be recovered from it.
[Block verification] describes the order of all checks.

[Block verification]: ../Blocks/Block_verification.md

This is why the roots cost no bytes in the block header. The seal has to carry a signature and a proof of its key in
any case. The solution has to reveal the shard membership commitment for the shard draw. Sending the roots as well
would add bytes and a check that they match what the seal and the solution open. Recomputing them leaves nothing to
mismatch.

## Implementation notes

The farmer doesn't keep all of a farm's commitments. [`ShardMembershipCommitments`] holds the 256 chain ends, 4 KiB, and
their root, and [`FarmCommitments`] adds the farm commitments root. The farmer computes the chain ends when the farm
starts, about \\(2^{18} \\) hashes, before it opens its seal keys, whose keys depend on their root. When a solution
needs a shard membership commitment, the farmer hashes its chain from value 0 up to the revealed value, at most
\\(2^{10} \\) steps. It computes the proof from the chain ends.

[`ShardMembershipCommitments`]: /rust-docs/ab_farmer_components/farm_commitments/struct.ShardMembershipCommitments.html
[`FarmCommitments`]: /rust-docs/ab_farmer_components/farm_commitments/struct.FarmCommitments.html

Generating all \\(2^{20} \\) seal key public keys is far more expensive. It is done once per identity and chain. Only
the roots of \\(2^{12} \\) subtrees of 256 consecutive keys are stored, together with the root. The tree over the
subtree roots has the same root as the whole tree (see [Composability]). Before a key of a subtree is
used, the farmer generates the public keys of that subtree again to compute the proofs. The [`seal_keys`] module
describes the storage.

[Composability]: ../Primitives/Hashing_and_Merkle_trees.md#composability
[`seal_keys`]: /rust-docs/ab_farmer_components/seal_keys/index.html
