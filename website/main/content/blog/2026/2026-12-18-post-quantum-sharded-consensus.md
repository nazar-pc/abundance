---
title: Post-quantum sharded consensus
date: 2026-12-18
draft: false
description: Consensus fixes and hash-based one-time signatures
tags: [ status-update ]
authors: [ nazar-pc ]
---

As I mentioned a long time ago in [We are building a blockchain], [trees everywhere] and other posts, the protocol was
re-designed compared to Subspace to not use KZG, but one piece of the consensus remained tied to Ed25519, which is not
post-quantum secure. With recent news it seemed like a good time to replace the last bits with PQC, but due to various
trade-offs, doing that turned out to be trickier than swapping one signature scheme for another, which is what this post
is about.

[We are building a blockchain]: ../2025-04-08-we-are-building-a-blockchain
[trees everywhere]: ../2025-04-14-trees-everywhere

<!--more-->

## Choosing a signature scheme

Block sealing (signing) was already prepared for a potential swap:

```rust
pub struct BlockHeaderEd25519Seal {
    pub public_key: Ed25519PublicKey,
    pub signature: Ed25519Signature,
}

#[non_exhaustive]
pub enum OwnedBlockHeaderSeal {
    Ed25519(BlockHeaderEd25519Seal),
}
```

Unfortunately, the choice is not as simple, since post-quantum cryptography results in massive signatures on the order
of kilobytes. For something that will be included in every block header forever, it looked quite undesirable. There are
also questions about underlying security assumptions the signature scheme requires.

In the end I settled on hash-based signature schemes as the safest option using an already-used robust primitive (a hash
function), spent some time researching options and eventually chose WOTS+C hash-based one-time signatures.

[Signatures from nothing but hashes: a visual guide to SLH-DSA] is a great detailed description of how the SLH-DSA
stateless signature scheme is designed, with WOTS+ being one of the underlying components. Unfortunately, due to being
stateless, SLH-DSA signatures are large, and we want a relatively compact signature scheme. It turns out that one-time
signatures are a decent fit for farming purposes. They would be even easier to implement for non-sharded [Subspace], but
even here it is not too bad.

[Signatures from nothing but hashes: a visual guide to SLH-DSA]: https://www.sodalabs.xyz/blog/slh-dsa-hash-based-signatures-explained
[Subspace]: https://subspace.github.io/protocol-specs/docs/category/consensus

## WOTS+C implementation

WOTS+C is a generic scheme that works with any plug-in hash function. I didn't find a crate that I liked for this
purpose, so I had to design my own. Welcome [`ab-wots`]!

[`ab-wots`]: https://crates.io/crates/ab-wots

`ab-wots` is a generic implementation of the WOTS+ and WOTS+C schemes where you can plug in your own hash function.
There are opt-in features for standard FIPS 205 instantiations of WOTS+ with SHA2 and SHAKE, as well as a SPHINCS+C
instantiation of WOTS+C with SHAKE. There is also a custom example with [BLAKE3] that demonstrates how to use it with a
hash function that is capable of efficiently hashing multiple values with SIMD.

[BLAKE3]: https://github.com/BLAKE3-team/BLAKE3

The implementation landed in [PR 1018] and, depending on the parameters used, can actually be very competitive with and
even beat Ed25519 (see some sample benchmarking results in the PR), which was already a very fast and well-optimized
scheme.

[PR 1018]: https://github.com/nazar-pc/abundance/pull/1018

With one-time signatures being stateful, using them is way more involved than simply having a single private key,
signing any message with it and getting a signature back. You can explore the initial abstractions introduced in core
primitives in [PR 1025] and updated in [PR 1030]. In short, the farmer will prepare 2^20 one-time WOTS+C keys and keep
track of them to make sure each is used at most once. From my calculations this should be plenty for any production
deployment.

[PR 1025]: https://github.com/nazar-pc/abundance/pull/1025
[PR 1030]: https://github.com/nazar-pc/abundance/pull/1030

## Shard assignment issue fixed

As mentioned in [Steps towards multi-shard farming] about a year ago, farmer assignment to shards is supposed to be both
permissionless and private. While the idea was correct and technically functional, the implementation that landed in
[PR 476] was actually a bit problematic: it prepared a tree of private commitments, but assigned to shards based on the
root, so after the first solution the assignment of the farmer was predictable going forward and the fact that
commitments were private was useless.

[Steps towards multi-shard farming]: ../2025-12-11-steps-towards-multi-shard-farming
[PR 476]: https://github.com/nazar-pc/abundance/pull/476

Well, I fixed that in [PR 1024] by deriving assignment from the individual commitments instead of the root. While at
it, the proofs have actually decreased in size by using hash chains (WOTS+C signatures used above also have hash chains
inside), which trades smaller proofs for a small amount of iterative hashing with a fast hash function, which seemed
like a great trade-off. Specifically, each farm will have a tree of 2^8 hash chains of 2^10 length each, with hashes
being just 16 bytes.

[PR 1024]: https://github.com/nazar-pc/abundance/pull/1024

The way the tree of hash chains above works is quite simple: we take 2^8 random values and hash them 2^10 times each,
then commit to the final outputs as a Merkle Tree. Anyone can re-derive any hash from the previous hash in the same
chain, but going in reverse means finding a pre-image of the hash function, which is hard. So with each shard rotation
the farmer reveals the previous value in a chain, a pre-image of the value revealed before it, which keeps the next
value private while making it trivially verifiable.

## Shard rotation issue fixed

While that was great, I discovered another issue. You see, Subspace is a non-sharded blockchain, so farmers keep
replotting sectors once they randomly expire, and when/how they do it doesn't matter as long as they do it. With
sharding it is important that a farmer can't consolidate their storage on a specific shard on purpose, so there is a
need to limit the size of the "unit" of space that moves between shards at once.

On one hand, it should be limited in size, on the other we really do not want a farmer to end up following every shard
in existence since that would destroy scalability.

The original implementation considered a pair of the identity plus history size at which sectors were plotted as such a
unit. However, it turned out that even for reasonably small farmers replotting would cause them to follow an
unsustainable number of shards concurrently, so it had to change.

In [PR 1027] I re-designed it to make the farm identity a unit. The whole history is then sliced into exponentially
growing periods, and for each period each sector (~1 GiB each, meaning up to ~64 TiB total for the whole farm) is
assigned a fixed history size at which it must be plotted. I wouldn't be able to design that myself since I'm quite bad
with probabilities, so thank Claude for that. There are some small concessions to keep the design simple that allow the
effective farm unit to grow up to 2x during very early stages of the network, but it quickly converges at only slightly
above 1x. Essentially, a sector remains valid until the replotting point in the next period plus a small grace interval
measured in beacon chain blocks to give time to replot. Grace is what makes two history sizes temporarily valid, which
is why the effective size is slightly larger than 1x eventually and possibly up to 2x very early in the blockchain
history under some extreme circumstances.

[PR 1027]: https://github.com/nazar-pc/abundance/pull/1027

## Post-quantum signature scheme integrated

After all of the above, [PR 1030] prepared a bunch of additional infrastructure related to WOTS+C sealing in both core
primitives and farmer, then [PR 1031] finally replaced Ed25519 with WOTS+C for good.

[PR 1031]: https://github.com/nazar-pc/abundance/pull/1031

Ed25519 is no longer used by consensus, it remains only in libp2p peer identities (will be replaced during networking
rework) and RISC-V benchmarks. There is also Sr25519 used in the simple wallet contract, which will (most likely) be
swapped out for WOTS+C at some point too.

## Where is everything now

Now the whole consensus is essentially Chia-based PoSpace and a ridiculous amount of BLAKE3 hashes of various kinds,
lengths and shapes (trees and chains). Funny how everything converged on so few primitives in the end, but I do think it
is a good thing.

Sharding design and implementation should be in good shape, I am not aware of any design issues or implementation bugs
with it. The node implementation, of course, still needs a lot of work, from block production/import to sync and the
networking stack, not to mention integrating the RISC-V interpreter I designed earlier this year into the actual smart
contract execution environment.

## Next steps

With the sharding design and implementation work of the last week or so over, I think this is a good time to start
adding a consensus description to the book. I really don't expect things to change much going forward, and it would be
nice to have a higher-level description with diagrams vs just digging for things in the code. Especially because a
substantial amount of code is there to make things efficient rather than the most readable.

If you have anything to discuss on this or related topics, you can find me on [Zulip], otherwise I'll be back soon with
more updates.

[Zulip]: https://abundance.zulipchat.com/
