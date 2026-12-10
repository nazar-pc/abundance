---
title: New crates releases
date: 2026-12-10
draft: false
description: A bunch of crates were updated on crates.io since their original releases
tags: [ announcement ]
authors: [ nazar-pc ]
---

I only sparsely mentioned some improvements to the [published crates], so this post will outline key changes since and
why the crates might be of interest for you.

[published crates]: ../2026-03-14-first-crates-on-crates.io

<!--more-->

## [`ab-aligned-buffer`]

[`ab-aligned-buffer`]: https://docs.rs/ab-aligned-buffer

The crate serves the same high-level role: heap-allocated `OwnedAlignedBuffer` and `SharedAlignedBuffer` data structures
with aligned memory that could be used as backing for data structures.

The biggest change is that it is no longer constrained to being 16-byte aligned. Its heap allocation is still at least
16-byte aligned, but alignment can be increased if necessary, and it now supports offsets in the allocation. This means
it is possible to get a sub-buffer with smaller alignment from original aligned allocation.

A lot of this was driven by direct I/O needs where you generally deal with 4096-byte aligned memory pages (see
`ab-direct-io-file` crate below).

There are now nice APIs for creating and converting instances between different alignments without reallocations (unless
you want to reallocate). And all of it works on stable Rust!

Also in line with other crates this one is also `no-panic`! There are fallible allocation methods that allow you to
write panic-free code and many other methods and panic-free as well, only a few non-allocating operations can still
panic, like cloning `SharedAlignedBuffer` more than `isize::MAX` times or non-fallible constructors with oversized
inputs, mostly affecting 32-bit targets.

And there is now `AlignedBuffer` trait generalizing over both shared and non-shared variant, which is sometimes very
handy.

As a bonus, there is nightly-only opt-in integration with `ab-io-type` (see the crate below). This allows easy and very
convenient de-serialization of data structures, for example after reading something from disk or from the network. No
need to manually track padding bytes or slicing raw memory bytes into chunks of correct size.

And lastly there are some bug fixes for unlikely overflows, 32-bit target support improvements and other small tweaks.

I'm really quite happy with the way it turned out and hope more people find it useful and usable!

## [`ab-blake3`]

[`ab-blake3`]: https://docs.rs/ab-blake3

A few updates here. Besides removal of workarounds the latest versions of [rust-gpu] no longer need, there are major
performance improvements when hashing multiple values at once, where the number of values is smaller than 16 (it was
accidentally using the non-SIMD path in the initial release for the tail).

[rust-gpu]: https://github.com/rust-gpu/rust-gpu

## [`ab-direct-io-file`]

[`ab-direct-io-file`]: https://docs.rs/ab-direct-io-file

This is a big one! The API is much smaller and significantly improved. It now fully relies on buffers from
`ab-aligned-buffer`, which allows impressive memory optimizations. One can allocate a buffer once, then read from disk
straight into it without extra copies, potentially slice into several, shift to the necessary offset and use as a direct
backing for `TrivialType` (see `ab-io-type` crate below) data structures.

The internals rely on nightly features unfortunately, but if you can afford nightly, this might be a really nice
addition to your toolkit. I'm very pleased with how it looks now!

## [`ab-io-type`]

[`ab-io-type`]: https://docs.rs/ab-io-type

The biggest changes here are addressing a number of soundness issues and *significantly* more pleasant API.

Turned out there were a lot of cases where `TrivialBytes` can be safely converted into bytes, but the opposite was not
necessarily sound despite a number of checks original release had.

This is now solved by introducing `AnyBitPattern` trait that along with other API improvements makes converting to and
from bytes effortless.

In cases where not all bit patterns are valid, conversion is still possible, but runtime checks will be done on things
like enum variants, booleans, etc. You can even opt-out of `AnyBitPattern` and implement additional invariant checks for
your data structure (useful for new types that wrap primitives, but need to protect internal invariants).

Also simplified and streamlined metadata format, so much nicer to deal with!

The way things work now is quite awesome, integrates really well with the other crates and allowed to remove a lot of
`unsafe` and just tedious error-prone boilerplate across the whole repository.

## [`ab-merkle-tree`]

[`ab-merkle-tree`]: https://docs.rs/ab-merkle-tree

Another big one!

It was previously tied to BLAKE3, but not anymore, BLAKE3 support is now opt-in. The implementations are now generic
over hasher, but in contrast to your typical Merkle Tree crate, this one is aware of SIMD hashing and allows to
specialize hashing to the tree size. Like before, all panic-free and high-performance.

Speaking of performance, a bunch of optimizations landed that make trickier code paths massively faster. Unbalanced and
Sparse Merkle Tree implementations had ~80% performance improvements when hashing contiguous ranges of values with SIMD,
which previously was all sequential processes. Very nice!

On top of that some bugs were fixed and there are some new APIs that might be useful in specialized cases.

## [`ab-riscv-primitives`] / [`ab-riscv-interpreter`]

[`ab-riscv-primitives`]: https://docs.rs/ab-riscv-primitives
[`ab-riscv-interpreter`]: https://docs.rs/ab-riscv-interpreter

If some of the above updates were big, this one is enormous!

First of all, there are *many* more extensions, including vector extensions such as Zve32x/Zve64x, not just scalar
ones. RV64 wasn't quite what you were into? RV32 is now supported for base ISA and every extension too. Check [docs.rs]
for the full list.

[docs.rs]: https://docs.rs/ab-riscv-primitives/0.3.0/ab_riscv_primitives/#supported-isa-variants-and-extensions

Performance is massively improved with CoreMark score of ~3047 on Zen 4 and potential of going over 4000
with the [LLVM patch] under review. A lot of this is thanks to threaded dispatch execution implementation in addition to
previous (still available) `match` loop variant, which is more compact, but slower.

[LLVM patch]: https://github.com/llvm/llvm-project/pull/223255

All extensions that have [ACT4 tests] pass them, including `Ssstrict` subset. The overall implementation is designed to
be deterministic, precise and correct. I have no idea how it could be priced on the blockchain, but even vector
instructions implementation should be blockchain-grade!

[ACT4 tests]: https://github.com/riscv/riscv-arch-test

And if that wasn't enough, you can run basically everything except vector extensions in `const fn`, without heap
allocations, with compile-time panic-free guarantee! Can you imagine that?

And I made sure to include high-quality high-performance basic implementations of various components in the interpreter
crate with some examples, so starting from scratch is easier than ever, just look at [this example], parsing and running
an actual ELF binary in less than 100 lines of code with comments!

[this example]: https://github.com/nazar-pc/abundance/blob/533a341d45dc4b29e3452807010c22d986a669d7/crates/execution/ab-riscv-interpreter/examples/hello.rs

## What next?

I hope you're now as hyped as I am about all this! I think the crates are high quality and close a real gap in the
ecosystem. A lot of it is paid for with the requirement of Nightly compiler still, but that should mostly be a temporary
limitation that will be lifted eventually.

If you happen to use one of the crates above and find an issue with it, post it [on GitHub] or discuss with me
on [Zulip]. I'll post again at some point with future updates and more crates published on crates.io!

[on GitHub]: https://github.com/nazar-pc/abundance

[Zulip]: https://abundance.zulipchat.com/
