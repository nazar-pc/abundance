# Proof-of-Time

Proof-of-Time is a function that takes a fixed amount of sequential computation to evaluate. Checking its result takes
much less wall-clock time. Consensus uses it as a clock. A chain of its outputs is cut into slots and measures how much
time has passed. Each output also provides randomness that nobody could know before it was computed.

This page describes the function by itself: how it is evaluated, how its result is checked, and why it is built from
AES. [Slots] describes how the chain of outputs becomes slots and challenges. [Proof-of-Time in blocks] describes how
blocks carry Proof-of-Time.

[Slots]: ../Slots.md
[Proof-of-Time in blocks]: ../Blocks/Proof_of_Time_in_blocks.md

> [!TIP]
> **From Subspace**
>
> The function and its implementation are the same as in Subspace: iterated AES-128 with a key derived from the seed,
> eight checkpoints, and verification of the checkpoints in parallel. AES was chosen after a joint study with the
> hardware acceleration lab Supranational, described in the [Subspace documentation].

[Subspace documentation]: https://academy.autonomys.xyz/autonomys-network/consensus/proof-of-time

## What a delay function has to provide

Proof-of-Space alone does not stop anyone from producing blocks quickly. A farm's eligibility comes from storage that it
already holds, so nothing physical limits how fast blocks could be produced. An attacker could grow an alternative chain
from some point in the past to the present in a short time. Proof-of-Time adds the missing physical limit. Each slot
requires a computation that cannot be split across many processors. A chain covering a thousand slots therefore needs a
thousand slots' worth of sequential work, no matter how much hardware is available.

The function therefore needs:

- **Sequentiality.** The output must not be computable faster with more processors, only with a faster processor.
- **Small advantage for special hardware.** If a custom chip were much faster than a commodity CPU, its owner would see
  future outputs long before everyone else.
- **Cheap verification.** A node checks the Proof-of-Time of the slots covered by the blocks it imports. Checking must
  take much less time than computing.
- **Unpredictable output.** The output serves as randomness for challenges. It must look random to anyone who has not
  done the computation.
- **No secrets and no trusted setup.** Anyone must be able to compute and check it from public inputs alone.

Iterated AES-128 encryption, published together with intermediate checkpoints, has all five properties.

## Proving

The input is a 16-byte seed ([`PotSeed`]). The AES key ([`PotKey`]) is derived from it: the first 16 bytes of the
BLAKE3 hash of the seed. The prover takes the seed as a 16-byte block and encrypts it with this key. Then it encrypts
the result again, and so on, `slot_iterations` times in total. Each step is one standard AES-128 block encryption, all
with the same key. Each step needs the result of the previous one, so the steps can only run one after another.

[`PotSeed`]: /rust-docs/ab_core_primitives/pot/struct.PotSeed.html
[`PotKey`]: /rust-docs/ab_core_primitives/pot/struct.PotKey.html

The chain of encryptions is cut into eight equal segments of `checkpoint_iterations = slot_iterations / 8` steps. The
block reached at the end of each segment is recorded as a checkpoint, a 16-byte [`PotOutput`]. The eight checkpoints
together ([`PotCheckpoints`], 128 bytes) are the proof. The last of them is the output of the evaluation.

[`PotOutput`]: /rust-docs/ab_core_primitives/pot/struct.PotOutput.html
[`PotCheckpoints`]: /rust-docs/ab_core_primitives/pot/struct.PotCheckpoints.html

```d2
...@src/prelude

grid-rows: 2
grid-columns: 4

seed: "seed"
c1: "checkpoint 1"
c2: "checkpoint 2"
c3: "checkpoint 3"
c8: "checkpoint 8\n(output)"
c7: "checkpoint 7"
dots: "…" {style.stroke-width: 0; style.fill: transparent}
c4: "checkpoint 4"

seed -> c1 -> c2 -> c3 -> c4 -> dots -> c7 -> c8
```

Each arrow is `checkpoint_iterations` encryptions.

The whole evaluation is determined by the seed and the number of iterations. There is no secret involved. Anyone who
knows the seed derives the key and can repeat the computation. The function does not guarantee that the output is
hidden. It guarantees that obtaining the output takes `slot_iterations` AES encryptions done one after another.

The number of iterations must be a multiple of 16, which is twice the number of checkpoints. The next section explains
why. [`prove()`] and [`verify()`] both reject any other value. The planned value is about 206.5 million iterations per
slot. That takes about one second on a 6.2 GHz Raptor Lake desktop CPU. It is a regular consumer part, and a
relatively affordable one. Its AES-NI engine is highly optimized, and few CPUs reach such a high clock frequency, newer
ones included. So it is one of the lowest-latency AES implementations that exist without a custom chip.

[`prove()`]: /rust-docs/ab_proof_of_time/fn.prove.html
[`verify()`]: /rust-docs/ab_proof_of_time/fn.verify.html

## Verifying

Without checkpoints, the only way to check an output would be to recompute the whole chain. That takes as long as
proving it. Checkpoints break this dependency. Each segment starts from a known block and must end at the next
checkpoint. The first segment starts from the seed, the others from the previous checkpoint. A verifier checks the
eight segments independently, so all of them can be computed at the same time.

Each segment is then split once more, in the middle. The verifier encrypts `checkpoint_iterations / 2` times forward
from the start of the segment. It also decrypts `checkpoint_iterations / 2` times backward from the checkpoint at the
end. Then it checks that both halves arrive at the same block. With a fixed key, AES encryption is a permutation of
16-byte blocks, so decryption undoes it exactly. The two halves therefore meet if and only if encrypting the full
segment from its start gives the checkpoint. This is why the number of iterations must be a multiple of 16: there are
eight segments, and each needs an even number of steps.

```d2
...@src/prelude

grid-columns: 3
horizontal-gap: 80

start: "start of segment\n(seed or previous\ncheckpoint)"
meet: "same block?" {shape: diamond}
end: "end of segment\n(checkpoint)"

start -> meet: "encrypt\nforward"
end -> meet: "decrypt\nbackward"
```

Each half is `checkpoint_iterations / 2` steps.

Verification thus consists of 16 independent chains of `checkpoint_iterations / 2` steps each. Decrypting a block costs
about as much as encrypting it, so the total number of AES operations is the same as for proving. The longest chain,
however, is 16 times shorter.

Proving is limited by the latency of one AES operation, because every step waits for the previous one. Verification is
limited by throughput. AES hardware is pipelined: it starts a new operation before the previous one finishes, so it can
work on many independent blocks at once. Vector AES instructions go further and encrypt or decrypt several blocks in
one instruction. With enough independent work to keep the hardware busy, verifying a slot takes a fraction of the time
it took to prove it. How large a fraction depends on the CPU, not on the number of chains. In one
[benchmark from June 2025], verification took about a sixteenth of the time of proving. It ran on a Zen 4 CPU using the
VAES with AVX-512 path.

[benchmark from June 2025]: https://abundance.build/blog/2025-06-02-path-to-block-production-and-procrastination/

The split in the middle doubles the parallelism without making the proof larger. Checkpoints are the only data a proof
carries. Beacon chain blocks carry the checkpoints of every slot they cover, so more checkpoints would cost space in
every block.

A verifier has to know the seed and the number of iterations of the slot it checks. [Slots] describes where they come
from.

## Why AES

The usual verifiable delay functions in the literature are built on repeated squaring in a group of unknown order. Such
groups are RSA groups or class groups of imaginary quadratic fields. These functions have a short proof that is checked
in a tiny fraction of the proving time, which iterated AES does not have. They pay for this in other ways:

- Their delay depends on nobody knowing the order of the group. Whoever knows it can skip most of the squarings. An RSA
  modulus needs a trusted setup to make sure nobody knows its factors.
- A quantum computer running Shor's algorithm, or its extensions to class groups, computes the group order. That
  removes the delay.
- Modular squaring of large numbers is a computation where custom hardware can gain a large advantage over a CPU.

Iterated AES avoids all three. It is built from a permutation with no algebraic shortcut known after more than two
decades of public analysis. It needs no setup, and its inputs are all public. The key is not a secret either. Attacks
that recover AES keys, including Grover's quantum search, are therefore irrelevant to the delay. Nothing in it depends
on factoring or discrete logarithms, so a quantum computer offers no known way to evaluate the chain faster. Like the
other primitives, it relies only on symmetric primitives: a block cipher and a hash function.

The remaining concern is hardware. Common x86-64 and ARM CPUs execute an AES round as a single instruction. These are
AES-NI on x86-64 and the cryptography extension on ARMv8. Each step of ten rounds thus already runs on dedicated
circuits in the CPU. The Supranational study mentioned above did not expect a custom chip to be significantly faster
than the best CPU implementation. To take even that margin away, the plan is to develop a Proof-of-Time ASIC and
distribute it to the community. It doesn't have to reach the theoretical limit of AES latency. Every step closer to it,
relative to what an adversary might have, narrows the advantage of a custom chip or of a low-latency implementation
that someone keeps to themselves. A faster processor still produces outputs somewhat earlier than others. [Security]
analyses how much of a head start that gives and how the protocol limits it.

[Security]: ../Putting_it_together/Security.md

The price of AES is that verification is not succinct. It costs as many AES operations as proving. It is cheaper only
in wall-clock time, by using parallel hardware. Slots are planned at about one second, and verification takes a
fraction of that on current CPUs. This is affordable for every node.

## How consensus uses the output

The function itself knows nothing about slots or blocks. Consensus uses its output in a few places, each described on
its own page:

- The output of one slot is the seed of the next, so the slots form a single sequential chain. At regular intervals,
  entropy from blocks is mixed into the seed. See [Slots] and [Proof-of-Time in blocks].
- The output and the slot number are hashed into the global challenge. Farms audit their sectors against it. See
  [Slots] and [Auditing].
- Before each shard rotation, the Proof-of-Time output carried by a beacon chain block at a fixed position is used as
  `shard_membership_entropy`. It assigns farms to shards. See [Shard assignment].

[Auditing]: ../Farming/Auditing.md
[Shard assignment]: ../Sharding/Shard_assignment.md

## Implementation notes

The crate [`ab-proof-of-time`] has two functions, [`prove()`] and [`verify()`]. The types are in
[`ab_core_primitives::pot`]. The crate is `no_std`.

[`ab-proof-of-time`]: /rust-docs/ab_proof_of_time/index.html
[`ab_core_primitives::pot`]: /rust-docs/ab_core_primitives/pot/index.html

Proving uses the single-block AES instructions of x86-64 or ARMv8 when the CPU has them. Verification picks the widest
instructions available at run time:

- VAES with AVX-512, four blocks per instruction;
- VAES with AVX2, two blocks per instruction;
- AES-NI with SSE4.1;
- the ARMv8 AES instructions.

On other CPUs both functions fall back to a portable AES implementation. All variants compute standard AES-128. Tests
check that they agree with each other.
