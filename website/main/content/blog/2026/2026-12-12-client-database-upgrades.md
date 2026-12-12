---
title: Client database upgrades
date: 2026-12-12
draft: false
description: Shard-aware and fixed-size blockchain database with minimal write amplification
tags: [ status-update ]
authors: [ nazar-pc ]
---

It has been a while since I wrote or did something with the client database. Ever since the original [prototype], the
only thing it received was some bug fixes. Well, at least before [the recent marathon] that is. But now that I'm getting
closer to actually implementing chains beyond the beacon chain, that history needs to go somewhere, so I spent some time
upgrading the database substantially.

[prototype]: ../2025-08-01-client-database-prototype
[the recent marathon]: ../2026-11-17-pulling-on-a-thread-of-unsafe

<!--more-->

## Background

The database is a key component of a blockchain, but due to architectural design decisions and intentional constraints
put on both the structure of the system and smart contracts in particular, the database here looks very unlike anything
you've seen elsewhere.

While a blockchain's state is a database, it is often stored in another database like the very popular key-value store
[RocksDB]. And that database goes into another database called a file system. Guess where the file system goes? It goes
onto an SSD, which is essentially another database given how far the virtual layout the file system works with usually
differs from how data is laid out on physical NAND chips.

[RocksDB]: https://github.com/meta/rocksdb

At least 4 database layers stacked on top of one another sounds a bit silly if you ask me, at least conceptually. I know
there are many good and valid technical reasons for it, but still.

I wrote about it [almost 1.5 years ago], and now that things are better defined, below are some unusual properties of
the database I came up with.

[almost 1.5 years ago]: ../2025-07-20-sparse-merkle-tree-and-client-database-preparation

## Fixed size

Since we know how many blocks need to be retained and archival history is the job of farmers rather than archival nodes,
it is in fact possible to calculate the upper bound on disk usage. It is not trivial, but it is possible and it is not
bad. In fact, I expect under 100 GiB will be sufficient for typical farmer needs. This bounded size also translates to
bounded memory usage (modulo memory allocator shenanigans, which is why I use [mimalloc] instead of the system
allocator).

[mimalloc]: https://github.com/microsoft/mimalloc

Now the situation is a bit trickier than that since farmers will rotate between shards, meaning there will be times when
they will follow more than one shard concurrently. So the actual behavior is more like "here is the minimum required
allocation without which the node doesn't start", and beyond that, extra space allows following more shards, temporarily
cache more things, etc.

## Direct I/O

Only direct I/O is used. All writes are 4096-byte aligned both on disk and in memory, data structures stored on disk can
even be read with `mmap` straight from disk if need be (not used though, it is a neat hack, but kernel behavior is
hardly optimal for this). Writes and reads are done very carefully to avoid extra memory copies, do only the bare
minimum number of allocations of the correct size upfront, avoid reallocations most of the time, etc. See [my post from
2 days ago] about `ab-aligned-buffer` and `ab-direct-io-file` crates for additional background on the primitives you can
reuse in your project.

[my post from 2 days ago]: ../2026-12-10-new-crates-releases

And it is effectively append-only. The 4096-byte pages are written into page groups (typically 256 MiB) and temporary
page groups are recycled whole once nothing in them is relevant anymore. There is no "mutable" state in the database,
only full pages in, and then whole page groups out. Very close to how SSDs operate internally BTW.

As a result, it essentially behaves near-optimally in terms of memory usage and disk read/write amplification.

## A single contiguous space

Many databases require multiple files and rely on the file system for various operations. Nothing like that exists here;
the whole database is just a contiguous file sliced into page groups. It works fine with a file, and can also work with
block devices directly, bypassing 3 of the 4 "database layers" I mentioned earlier.

In fact the database pays attention to page group reuse order, so it does a basic version of wear leveling internally
too, even across restarts, so even a more basic storage medium without a sophisticated SSD controller would work almost
equally well for this database. I think this is pretty neat.

## Guarantees and error recovery

A blockchain is a highly distributed and highly replicated database, right? Then why do we store it on top of multiple
layers of durable databases?

The design intentionally avoids waiting on the write path as much as possible. There is a bounded buffer of outstanding
writes that can complete asynchronously and only once it is exhausted do subsequent writes wait for anything. Nothing
is done to guarantee physical write order, no synchronization with disk like `fsync`.

Instead, all writes are accompanied by checksums (using [BLAKE3] of course) and the writes are structured in such a way
that as long as checksums match, the original write order can be recovered after restart or crash (doesn't really matter
which one).

[BLAKE3]: https://github.com/BLAKE3-team/BLAKE3

On restart, the node (individual shards really) starts from whatever survived in the database log, reconstructing
similar in-memory state to what was before shutdown or crash (it doesn't have to be 100% identical). And if something is
lost or outdated, it'll be synced from P2P network anyway, so not a huge loss either way.

This approach results in close to optimal efficiency, the lowest latency the hardware can support without manual
tracking, indices, etc.

This is only possible due to carefully designed data structures and small, bounded database size. Otherwise reading a
multi-terabyte database log on each restart would have been a terrible experience. As you can see, multiple deliberate
decisions stack nicely on top of each other and compound positive effects.

## Concrete steps accomplished recently

There were a lot of things done recently and I do not expect you to read the changes in detail, so I'll summarize the
key steps.

[PR 986] was a big simplification that replaced several bespoke storage items with a "universal" implementation for
slices of `TrivialType` values, which included segment and super segment headers for example. [PR 987] implemented some
of the intended behaviors when it comes to recovery after restart that turned out to not actually be there before. [PR
996] made page group headers much less special by making them behave more or less like other storage items.

[PR 986]: https://github.com/nazar-pc/abundance/pull/986
[PR 987]: https://github.com/nazar-pc/abundance/pull/987
[PR 996]: https://github.com/nazar-pc/abundance/pull/996

Then it turned out that driving writes by the same async method that initiates them causes a lot of trouble, so [PR 997]
added a database worker. The worker is now responsible for driving writes and helps to guarantee that state update and
disk write either both happen effectively atomically or do not happen at all, even if the caller of the write method
drops the corresponding future at any point in time. This removed a surprising amount of complexity by itself.

[PR 997]: https://github.com/nazar-pc/abundance/pull/997

[PR 1004] prepared for and [PR 1005] implemented freeing of outdated contents of temporary page groups from the
database. Before that, the effective database usage was growing without limits until it hit the allocated size and the
database crashed.

[PR 1004]: https://github.com/nazar-pc/abundance/pull/1004
[PR 1005]: https://github.com/nazar-pc/abundance/pull/1005

[PR 1011] added constants with size bounds to blocks and [PR 1012] finally took advantage of it to make the database
bounded in size.

[PR 1011]: https://github.com/nazar-pc/abundance/pull/1011
[PR 1012]: https://github.com/nazar-pc/abundance/pull/1012

And finally, in [PR 1016] the database gained the ability to serve multiple shards. Intermediate shard instances can be
opened from the beacon chain instance and matching leaf shard instances from those. Everything is backed by the same
file/block device and served by the same worker. A lot of care was put into handling restarts such that instances that
were open before shutdown/crash can be reopened again instead of always syncing from scratch.

[PR 1016]: https://github.com/nazar-pc/abundance/pull/1016

Of course, countless tests for all kinds of scenarios and edge cases were written, all thanks to some friendly robots
doing their job.

More work will still be needed for state caching and other things, but the overall design of the database is now close
to how I envisioned it from the start.

## Conclusion

For the last few days I've been taking a small detour back into sharded consensus. I discovered some issues with the
existing design and also wanted to replace ed25519 signature scheme for block signing with something post-quantum given
recent news. So all that will be the main topic of the upcoming update and from there I'll be back to getting
intermediate shards off the ground. That will likely need more preparation work first though.

I'm on [Zulip] if you need me, otherwise I'll be back some time soon talking about sharding and hash-based signatures.

[Zulip]: https://abundance.zulipchat.com/
