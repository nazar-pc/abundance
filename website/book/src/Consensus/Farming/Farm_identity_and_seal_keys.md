# Farm identity and seal keys

A farm that finds a solution has to seal the block it is for. Only that farm may be able to do it, otherwise anyone
could take a published solution and put it into a different block. Seals use one-time signatures, which stay secure
against quantum computers but allow each key to sign only once. So a farm needs many seal keys, and it has to fix all of
them before it plots.

Keeping all of these keys and the other secrets of a farm separately would be impractical. Instead, everything is
derived from one identity secret that only the farmer knows. This page describes that secret, what is derived from it,
and the seal keys with the rule that keeps them safe.

The signature scheme of seal keys is described in [One-time signatures], and this page doesn't repeat it. How a farm
commits to its seal keys and to its shard membership commitments is described in [Farm commitments].

[One-time signatures]: ../Primitives/One_time_signatures.md
[Farm commitments]: Farm_commitments.md

## The identity secret

The identity secret is a random value, generated when the farm is created and stored with the farm. It is never used
directly. The farmer derives every secret of the farm from it with BLAKE3's `derive_key` mode. Each derivation has its
own context string, so the derived values are unrelated to each other. Knowing one of them reveals nothing about the
others or about the identity secret. The context strings follow the format BLAKE3 recommends for key derivation:
application, date and purpose, for example `abundance 2026-12-13 WOTS+C secret seed`.

| Derived value                     | Known to        |
|-----------------------------------|-----------------|
| Shard membership commitments seed | farmer and node |
| WOTS+C secret seed                | farmer only     |

The shard membership commitments seed is what the farmer gives its node (see [The farmer and its node]). It is derived
separately from the WOTS+C secret seed, so the node learns nothing about the seal keys.

[The farmer and its node]: ../Farming.md#the-farmer-and-its-node

These derivations are a convention of the reference farmer, not a consensus rule. Verifiers never see any of the
secrets. They see the shard membership commitments a farm reveals and its seals. From these they recompute the farm
commitments root and derive the sector ID of the solution from it. Another implementation could derive its secrets
differently and produce blocks that are equally valid.

## No public identifier

A solution carries no public key and no other identifier of the farm. A farm is bound to its seal keys by the farm
commitments root. The root is an input of every sector ID of the farm, and it commits to the public keys of all of the
farm's seal keys. A seal from a key outside that tree gives a different root and therefore a different sector ID, and
the solution fails verification (see [Farm commitments]). Copying public values of another farm gains nothing. With
their own seal keys, a copier gets their own farm commitments root and their own sectors. With the other farm's root
they get its sector IDs, but they can't seal a single block, because they don't have its seal keys.

Where something has to name a farm, the root of its shard membership commitments serves. Verifiers recompute it from any
solution of the farm (see [Farm commitments]). For example, the node uses it to tell which farm has to seal a block.

## Keys of farm commitments

All hashes of farm commitments are keyed, and the keys are public. Shard membership commitments and the farm commitments
root use fixed keys. The keys of seal keys are derived from the genesis root of the chain and the root of the farm's
shard membership commitments ([`SealKeyHashingKeys`]). One of them is the WOTS+C public seed, which keys the public
hashes of all seal keys of the farm. The other keys the seal key commitments tree. So farms with different shard
membership commitments use different hash functions for their seal keys, and a farm computes its shard membership
commitments before its seal keys. [Farm commitments] describes why the keys are derived this way.

[`SealKeyHashingKeys`]: /rust-docs/ab_core_primitives/farm_commitments/struct.SealKeyHashingKeys.html

```d2
...@src/prelude

secret: "Identity secret" {near: top-center; style.stroke-dash: 4}
genesis_root: "Genesis root"
shard_seed: "Shard membership commitments seed" {style.stroke-dash: 4}
wots_secret: "WOTS+C\nsecret seed" {style.stroke-dash: 4}
chains: "Shard membership commitment chains"
shard_root: "Shard membership\ncommitments root"
seal_hashing_keys: "Seal key\nhashing keys"
seal_keys: "2²⁰ seal keys"

secret -> shard_seed
secret -> wots_secret
shard_seed -> chains
chains -> shard_root
shard_root -> seal_hashing_keys
genesis_root -> seal_hashing_keys
seal_hashing_keys -> seal_keys: "WOTS+C\npublic seed"
wots_secret -> seal_keys
```

Dashed boxes are secret seeds. The shard membership commitment chains and the public keys of the seal keys are the farm
commitments (see [Farm commitments]).

The WOTS+C secret seed and the public seed together define the seal keys (see [Hashing inside a signature]). The
public seed depends on the genesis root, so the same identity secret gives unrelated seal keys on another chain.

[Hashing inside a signature]: ../Primitives/One_time_signatures.md#hashing-inside-a-signature

## Seal keys

A farm has \\(2^{20} \\) seal keys ([`WotsPlusCSealKeyIndex::NUM_KEYS`]). Each is a WOTS+C one-time key, identified
by its key index from 0 to \\(2^{20} - 1 \\). The key index takes 3 bytes in a seal, and larger values are rejected
when a seal is parsed. The key index has two roles. It is part of every hash of its key, so each key uses its own hash
functions. It is also the position of the key's public key in the seal key commitments tree.

[`WotsPlusCSealKeyIndex::NUM_KEYS`]: /rust-docs/ab_core_primitives/wots_plus_c_seal/struct.WotsPlusCSealKeyIndex.html#associatedconstant.NUM_KEYS

The root of that tree is part of the farm commitments root, which is in every sector ID of the farm. So all seal keys
of a farm are fixed before its first sector is plotted, and their number can't grow later.

The number of keys is a trade-off. Each doubling adds one 16-byte node to the proof in every seal, and the farm has to
generate twice as many public keys when it is created. With \\(2^{20} \\) keys the proof has 20 nodes. A farm uses
one key per block it seals, so how long its keys last depends on its share of the space. For example, a farm with 1% of
the space seals about one in a hundred blocks. With a block about every 10 s, as currently, that is about 86 blocks a
day, and its keys last for decades. A farm that wins every block would use them up in about four months.

When a farm runs out of seal keys, its sectors still find solutions, but it can't seal blocks with them anymore. More
keys would mean another seal key commitments root, so another farm commitments root and other sector IDs. The farm
needs a new identity and a full replot. The reference farmer warns on every seal once fewer than 10% of the keys of a
farm remain.

## A seal key never signs two messages

A seal key must never sign two different pre-seal hashes. Two signatures of different messages with the same key let
anyone forge signatures with that key (see [Why a key signs only once]). Any seal key of a farm can seal any solution
of the farm. So with one reused key, anyone could seal every solution the farm has published, or will publish, with
other block contents.

[Why a key signs only once]: ../Primitives/One_time_signatures.md#why-a-key-signs-only-once

Consensus doesn't enforce this rule. Verifiers accept a seal from any key of the farm and keep no record of the keys
that were used. Preventing reuse is the duty of the farmer.

The farmer uses seal keys strictly in order. It keeps a counter, the index of the first key that was never handed out
for signing. Before it hands out a key, it writes the counter one past that key to disk and waits until the write is
durable. Only then is the key used. So a key that was handed out once is never handed out again, even after a crash.
A crash can only skip keys. The farmer keeps three keys prepared ahead of use, so a restart skips at most three.

Every seal request takes a new key, even when the node asks to seal the same pre-seal hash again. Two different keys
signing the same message are harmless. So the farmer doesn't limit seals to one per solution. It couldn't anyway,
because a seal request carries only the pre-seal hash and the shard membership commitments root of the farm.

The counter is stored in two copies, each with a sequence number under a checksum. Writes alternate between the copies.
The valid copy with the higher sequence number is the latest one, so a write torn by a crash leaves the previous copy
intact. Storage is expected to keep bytes intact once they are written durably. If the latest copy is corrupted later,
the previous copy is used, and the key handed out with the latest write is handed out once more.

### When the counter is lost

If the counter is missing, or neither copy is valid, the farm doesn't open. This is a hard error with no recovery. The
farm has to be wiped, which means a new identity and a full replot.

There is nothing safe to fall back to. Starting the counter from zero again would reuse keys, because any key of the
farm may have been used. The highest key index seen on chain is only a lower bound, because seals of blocks that were
not included are not visible. Treating all keys as used would keep the farm auditing, but it could never seal a block,
so its solutions would be worthless. Either way, the only way out is a new identity.

The counter must never go backwards either. Restoring an old backup of a farm, or using copies of one farm at the same
time, would reuse keys.

> [!TIP]
> **With shards**
>
> One solution can seal up to three blocks in the same slot: one on the beacon chain, one on an intermediate shard and
> one on a leaf shard. Each of them is a separate pre-seal hash and uses its own seal key. This is why the farmer keeps
> three keys prepared.
>
> Leaf shard blocks use up most seal keys, because a farm competes there only with the farms of its shard. For example,
> a full farm of about 64 TiB on a leaf shard with 1 PiB assigned to it seals about one in sixteen of its blocks, about
> 540 a day. Its keys last for about five years. See [Farming on many chains].

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md

## Implementation notes

The identity secret and its derivations are in [`IdentitySecret`]. The farmer stores it in its farm with [`Identity`].

[`IdentitySecret`]: /rust-docs/ab_farmer_components/identity_secret/struct.IdentitySecret.html
[`Identity`]: /rust-docs/ab_farmer/single_disk_farm/identity/struct.Identity.html

Seal keys are in the [`seal_keys`] module. [`SealKeys`] seals pre-seal hashes. [`SealKeysWorker`] prepares the next
keys and writes the counter before it hands out a key. The counter and the seal key commitments described in
[Farm commitments] are kept in [`SealKeysStorage`]. The module documentation describes the layout.

[`seal_keys`]: /rust-docs/ab_farmer_components/seal_keys/index.html
[`SealKeys`]: /rust-docs/ab_farmer_components/seal_keys/struct.SealKeys.html
[`SealKeysWorker`]: /rust-docs/ab_farmer_components/seal_keys/struct.SealKeysWorker.html
[`SealKeysStorage`]: /rust-docs/ab_farmer_components/seal_keys/trait.SealKeysStorage.html
