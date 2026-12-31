# Security

The protocol has to guarantee three things. One chain grows at the target rate, a block in about `slot_probability` of
slots, and honest nodes agree on it. Blocks are won in proportion to plotted space, and that space stores the history of
the chain. History stays available, so that anyone can retrieve it and check it. This page goes through the attacks on
these guarantees and what stops each of them.

The arguments assume that the attacker has less plotted space than honest farms have together, and that a timekeeper
that publishes its outputs is about as fast as any the attacker has (see [Timekeepers]). [A faster timekeeper] shows
what a faster one is worth.

[Timekeepers]: Slots.md#timekeepers
[A faster timekeeper]: #a-faster-timekeeper

<!-- TODO: analyze bribing and other attacks that depend on rewards once rewards are decided -->

Subspace documentation covers many of these attacks too (see [Subspace security analysis]).

[Subspace security analysis]: https://academy.autonomys.xyz/autonomys-network/consensus/security

## Attacks on storage

A farm's chance to win a slot has to come from data it stores, not from computation it can do after the challenge is
known. And the stored data has to be history that the network needs.

### Plotting on demand

**Threat:** a farm answers challenges for sectors it never stored, by creating their encoded chunks once the challenge
is known.

To answer an audit of a sector it doesn't store, a farm has to build Proof-of-Space tables of its records again (see
[Why an audit is cheap]). It can't do that in advance. The audited s-bucket follows from the global challenge, which
nobody knows before the slot's Proof-of-Time output, and keeping the results for all s-buckets is plotting.

The farm doesn't need the tables of all records, though. If it plotted the sector once and kept its sector contents map
(see [Plotting]), it knows which half of the records has a chunk in the audited s-bucket. Verification accepts any valid
proof, not only the one that plotting uses (see [Choosing among proofs]). An s-bucket with a proof has 1.5 of them on
average, so the tables of such a record give 1.5 chances instead of one. So a third of the records give as many chances
as the stored sector.

That is a third of the table building of plotting the sector, in every slot, for as long as the farm wants to win with
it. Storing the sector costs that table building once (see [Why generating costs more than storing]).

[Why an audit is cheap]: Farming/Auditing.md#why-an-audit-is-cheap
[Plotting]: Farming/Plotting.md
[Choosing among proofs]: #choosing-among-proofs

[Why generating costs more than storing]: Primitives/Proof_of_Space.md#why-generating-costs-more-than-storing

### Compressing plots

**Threat:** a farm stores its sectors in less space than their encoded chunks take, and reconstructs what an audit
reads.

An encoded chunk is a chunk XOR the 32-byte hash of a Proof-of-Space proof. The chunk comes from history, and a farm
that stores the same piece in several sectors can keep one copy of it for all of them. The hash doesn't compress. So a
farm that doesn't keep the hash has to produce the proof again for every audit that reads the chunk.

Producing a proof from nothing means building the tables of its record (see [Why generating costs more than storing]),
which is [plotting on demand](#plotting-on-demand). Keeping the proofs instead takes five times the space of the plot
(see [Proving]). In between, a farm can keep part of each proof and search for the rest when an audit needs it. The
search is what costs. A match depends on the `y` values of both entries, and `y` is the output of a hash. So the entries
that match a given one are only found by computing all entries of its table, and the farm has to build every table in
which a partner is missing.

[Proving]: Farming/Proving.md

For example, a farm can keep one of every 8 `x` values of a proof: 8 values of `K` bits, 20 bytes instead of the 32 of
the encoded chunk. Each kept value is a leaf of the 8 under a table-4 entry. To find the other 7, the farm builds tables
1 to 3 of the record and follows matches up from the kept value: its partner in table 1, the partner of that pair in
table 2, and the partner of that in table 3. That gives all 64 `x` values. Where an entry has more than one partner, the
matches from table 4 up show which one belongs to the proof, with a few hashes as in verification. Building tables
1 to 3 is 2 of the 6 rounds of matching, roughly a third of building all tables. The farm also needs the chunks
themselves for every audit, so it keeps a copy of its pieces as well, and saves space only if it holds every piece in at
least three sectors (20 + 32/3 < 32 bytes per chunk), and close to 3/8 only with many more.

Audits read chunks too often for that to pay off. A record has \\( 2^{15} \\) chunks in \\( 2^{16} \\) s-buckets, so it
has a chunk in the audited s-bucket of its sector in half of all slots, at an s-bucket that the challenge picks at
random. A proof produced for one audit is of no use for the next, and the tables built on the way are larger than the
record, so they can't be kept either. With the example above, a third of a table build in every second slot adds up to
all tables of the record every 6 slots. Across the farm, that is the table building of plotting all of it again every
6 slots, where a farm that stores its sectors does it once per replot. Even a way that needed only a hundredth of a
table build would mean plotting again every 200 slots, about three minutes, to save part of the 1 MiB of each record.
Compressing only some chunks of a record saves that share of the space for that share of the work, because every chunk
is as likely to be audited as any other.

Dropping part of a sector loses its chances in proportion (see [Why an audit is cheap]).

Dropping bits of the encoded chunks themselves needs no Proof-of-Space. The farm then computes the audit hash of every
value a chunk could have, in every slot: 2 values for one dropped bit, 256 for 8 bits. The audit hash is keyed with the
sector slot challenge, so none of this can be done in advance (see [Auditing]). Every dropped bit saves the same 1/256
of the space, about 0.4%, while it doubles the hashing, so each bit costs as much hashing as all bits before it
together. 8 bits save about 3%, 32 GiB of every TiB, for about 128 million compressions per slot for 1 TiB instead of
500,000 (see [Why an audit is cheap]). A Zen 4 core of an AMD Threadripper 7970X hashes about 77 million 32-byte inputs
per second with BLAKE3 (see [BLAKE3 benchmarks]), so with slots of 1 s that is about 1.7 CPU cores per TiB, busy all the
time. Every halving of the energy of a hash pays for one more bit, so hardware a thousand times as efficient as a CPU
would allow about 10 more bits (\\( 2^{10} \approx 1000 \\)). But even 16 bits save only about 6%, for 256 times the
hashing of 8 bits.

[Auditing]: Farming/Auditing.md
[BLAKE3 benchmarks]: https://github.com/BLAKE3-team/BLAKE3/pull/575

A farm that drops bits can't recover its records from the plot anymore. A record keeps exactly as many chunks as
recovering it needs (see [Plotting]), so erasure coding can't tell which of the possible values of a chunk is the real
one. The record root can, but checking one chunk against it needs the rest of the record, which is uncertain in the same
way, so all dropped bits of the record have to be guessed at once. So the farm needs each piece from elsewhere to prove
a solution.

Each dropped bit also doubles the values that land in the solution range, and only the real one makes a solution. The
farm finds out which one is real by building the tables of the record and comparing with the chunk of the piece. All
farms together get `slot_probability` candidates per slot, planned to be 1/12 (see [The solution range]), so with 8 bits
a farm with 1% of all space builds tables for 256 · 1% · 1/12 ≈ 0.2 candidates per slot, little next to the hashing.

[The solution range]: Farming/Auditing.md#the-solution-range

So dropping bits isn't worth it. Whatever the hardware, it saves a few percent of space at most, and the farm pays for
it in hashing for as long as it farms. A farm that keeps a copy of its pieces next to the plot, one for all sectors with
the same piece, pays for the copy as well: 8 dropped bits save 1/32 of the plot, so the copy takes more space than they
save unless the farm holds every piece in more than 32 sectors. A farm that instead downloads each piece within the time
that proving has (see [Time budget]) keeps no history in its plot, but gets no more than the same few percent for it,
and misses a block whenever a download is late. Storing whole encoded chunks stays the cheapest way to farm.

[Time budget]: Farming/Proving.md#time-budget

<!-- TODO: quantify the cheapest known way to produce a proof from a part of it, as a share of building the tables of
     its record, if an analysis is done -->

### Choosing among proofs

**Threat:** a farm stores more encoded chunks per record than plotting prescribes, to get more chances from the same
records.

Verification only checks that the proof of a solution is valid for the audited s-bucket. Which valid proofs mask which
chunks is a convention of the farmer (see [Which proofs are used]). So a farm can also store:

- The chunks of s-buckets that have a proof candidate but come after the first \\( 2^{15} \\).
- Copies of a chunk masked with other valid proofs of its s-bucket. An s-bucket with a proof candidate has 1.5 of them
  on average.

With the reference table builder, that is up to 1.77 times the chunks of a record. A builder that doesn't drop any proof
candidates finds up to 1.96 times the chunks, but takes about 1.57 times as long. Each extra chunk takes as much space
as a chunk of another record and gives the same chance, so the farm wins no more per byte. Copies don't compress better
than other chunks: deriving one from another needs both proofs. The farm only saves table building, downloading pieces
and erasure coding, about 43% per byte with the reference table builder (\\( 1 - 1 / 1.77 \\)). That is a one-time cost
of a sector, small compared to storing and auditing it until history has grown about four times (see [Replot schedule]).

[Which proofs are used]: Primitives/Proof_of_Space.md#which-proofs-are-used
[Replot schedule]: Farming/Replot_schedule.md

The protocol accounts for two effects:

- **History density.** Extra chunks store no new history, because any \\( 2^{15} \\) chunks recover the record. A farm
  that stores all of them holds about half as many pieces in the same space. The solution range measures space, not
  pieces, so the space it shows can hold as little as about half as many copies of history.
- **Farm size.** With more chunks per record, a farm can take up to about 123 TiB instead of about 64 TiB. The space
  that one shard assignment moves into a shard grows accordingly (see [How much space a leaf shard needs]).

[How much space a leaf shard needs]: #how-much-space-a-leaf-shard-needs

<!-- TODO: decide whether to define a canonical proof for each s-bucket and reject blocks whose chunks are masked with
     another one. Nodes that follow the chain could check it by building the tables of the winning record, which takes
     well under a second. A specified table builder would make its optimizations part of consensus, while a canonical
     proof defined by all valid proofs, for example the one with the smallest hash, would forbid dropping candidates
     while building tables -->

### Keeping only part of history

**Threat:** farms store some of history, for example only old segments, and the rest is lost.

A farm doesn't choose which pieces its sectors need. They follow from the sector ID, uniformly from all of history at
the sector's history size, with a share from its newest segments (see [Plotting]). The inputs of the sector ID leave
little choice: the farm commitments root, a 16-bit sector index, and the history size that the [replot schedule] allows
for that index. Other pieces take other sector indices or another farm commitments root, which is a new farm plotted
from scratch. Either way, the pieces are again chosen by a hash.

[replot schedule]: Farming/Replot_schedule.md

A farm does choose which records of a sector it stores. Only the record of a winning solution is checked, so a farm can
leave out records and use their space for records of other sectors. It wins as much per byte as with complete sectors.
A farm that leaves out the records of pieces it can't obtain saves their recovery. The reference farmer recovers such a
piece from other pieces of its segment instead, which also repairs history that is missing elsewhere (see
[Recovering a missing piece]).

[Recovering a missing piece]: Archival_history/Retrieval_and_storage.md#recovering-a-missing-piece

Leaving out records doesn't remove copies of history, it moves them, because the records that take their place hold
pieces chosen by the hash as well. If farms leave out new pieces that are hard to get, anyone can see it in block
headers: a solution shows whether its piece is from recent history, and about `recent_history_fraction` of all solutions
should be.

The replot schedule stops farms from keeping old sectors forever: each sector index has to be replotted once per period.
A farm that chooses which indices to use still doesn't replot less (see [How the schedule spreads replotting]).

[How the schedule spreads replotting]: Farming/Replot_schedule.md#how-the-schedule-spreads-replotting

History stays checkable whoever provides it. Every piece is checked against a super segment root, so a provider can't
substitute other data. Any 128 of the 256 pieces of an archived history segment recover the others (see
[Retrieval and storage]).

[Retrieval and storage]: Archival_history/Retrieval_and_storage.md

<!-- TODO: describe how storage pricing and the minimum replication factor keep enough space for history once they are
     designed, the replication factor has to assume farms that store more chunks per record than the reference farmer
     (see Choosing among proofs) -->

## Attacks on randomness and time

### Grinding challenges

**Threat:** a farm influences future challenges, so that its own sectors win.

If the challenge came from the previous block, a farm could produce many variants of its block and keep the one that
gives its sectors the next win. Variants cost nothing, because eligibility comes from stored data, not from block
contents. Here the global challenge is a hash of the slot's Proof-of-Time output and the slot number (see [Slots]).
Block contents and the choice of a solution don't enter it.

[Slots]: Slots.md#the-proof-of-time-chain

Blocks influence the Proof-of-Time chain only through entropy injection (see [Entropy injection]). Two rules keep that
from being ground:

- **The entropy is fixed in advance.** It comes from a block that is already confirmed, so the producer of the injection
  block can't change it (see [Why the lookback]). The producer of the source block could choose among its own solutions.
  But to see what a choice does, it would have to know the injection slot, about 2400 slots later with the planned
  values, and compute Proof-of-Time up to there.
- **The effect comes too late to be seen.** The producer of the injection block can change the injection slot, by
  claiming another slot or by withholding the block. But when it builds the block, the first output that changes is
  still `entropy_injection_delay - block_authoring_delay` slots (currently 11) ahead. So it chooses blind, unless it
  computes Proof-of-Time that far ahead of everyone, for every alternative.

[Entropy injection]: Blocks/Proof_of_Time_in_blocks.md#entropy-injection
[Why the lookback]: Blocks/Proof_of_Time_in_blocks.md#why-the-lookback

<!-- TODO: quantify what withholding an injection block gives a farm that also runs a faster timekeeper -->

### A faster timekeeper

**Threat:** a timekeeper with a faster CPU or a custom chip computes Proof-of-Time ahead of everyone else.

A timekeeper that publishes its outputs gives nobody an advantage. Other nodes check its checkpoints and move their
chain forward with them (see [Timekeepers]). The fastest public timekeeper sets the pace for everyone.

A timekeeper that keeps its outputs to itself sees the challenges of the public chain early. Its farms can prove early
and build their blocks as soon as its own chain reaches their future slots. But a block carries checkpoints up to its
future slot, so publishing it hands the lead to every node that imports it (see [Following the best block]). What the
lead does give is more time to plot on demand, on top of `block_authoring_delay`.

[Following the best block]: Slots.md#following-the-best-block

Entropy injection limits that lead. Outputs from the injection slot on need the injected entropy, and nobody knows the
injection slot before the injection block exists. A block for slot `s` is built when the public chain reaches slot
`s + block_authoring_delay`, and its entropy is mixed in at slot `s + entropy_injection_delay`. So whatever the private
timekeeper computed from the injection slot on is lost, and its lead shrinks to at most
`entropy_injection_delay - block_authoring_delay - 1` slots, currently 10, unless its own farm produced the injection
block. Until the next injection, about 1200 slots later with the planned values, the lead grows again by its speed
advantage. To keep it across an injection, a timekeeper would need one chain for every slot the injection block might
claim, each on its own core as fast as the first.

A private fork is different, because it has injection blocks of its own, which the attacker knows at once. There a
faster timekeeper counts like space. A timekeeper twice as fast gives the fork twice as many slots in the same time, and
every slot is another chance to win. So a fork with less space can outgrow the chain if its space, multiplied by the
speed advantage of its timekeeper, exceeds the space of honest farms (see [Attacks with forks] for the premise). The
planned Proof-of-Time ASIC narrows the speed difference that anyone can buy (see [Why AES]).

[Attacks with forks]: #attacks-with-forks
[Why AES]: Primitives/Proof_of_Time.md#why-aes

<!-- TODO: describe how increases of `slot_iterations` keep slots at about 1 s once the mechanism is decided -->

### Manipulating timestamps

**Threat:** a block producer writes a false timestamp into its block.

Timestamps feed nothing that consensus uses: the order of blocks, the time between them and the retarget come from slots
(see [Block timestamps]). The limit on the drift keeps timestamps from running ahead of real time, so the next block can
always have a valid one.

[Block timestamps]: Slots.md#block-timestamps

## Attacks with forks

The best chain is the one that took the most plotted space to build (see [Fork choice]). All arguments in this section
rely on it.

[Fork choice]: Blocks/Confirmation.md#fork-choice

### Simulating many forks

**Threat:** producing a block costs a farm nothing but the storage it already has, so it extends many forks at once and
keeps whichever turns out best.

Challenges come from Proof-of-Time. So on forks with the same Proof-of-Time chain, a farm audits its sectors against the
same challenges, and extending many forks gives it the same chances as extending one, apart from differences between
their solution ranges. A fork gets challenges of its own only once its Proof-of-Time chain differs. That happens at its
first injection block whose slot differs from the chain's, and at the latest once its injected entropy comes from its
own blocks (see [Why a fixed depth is safe]). From then on, each fork needs its own Proof-of-Time chain, computed one
slot after another in real time. Simulating forks with different challenges costs one timekeeper per fork, and the
challenges of forks can split only at injection blocks, every `entropy_injection_interval` blocks.

[Why a fixed depth is safe]: Blocks/Confirmation.md#why-a-fixed-depth-is-safe

What the attacker can choose is the slot of an injection block. Every slot it wins could hold the block, and each choice
gives a fork with other challenges, of which it keeps the luckiest. In the long run, this is worth about 1.21 times the
attacker's space if challenges change every 100 blocks, as planned (following the analysis of
[Bagaria et al.], where the randomness of a chain changes every \\( c \\) blocks). A fork that is not deeper than
`block_confirmation_depth` contains only a few injection blocks, so it gains less.

[Bagaria et al.]: https://arxiv.org/abs/1910.02218

### Deep forks and long-range attacks

**Threat:** an attacker builds a fork that replaces many blocks, racing the chain or building the fork later from far in
the past.

To replace blocks, a fork has to take more plotted space to build than the chain. With timekeepers of equal speed, a
fork with less space than honest farms falls behind on average. Its race is then the gambler's ruin of the
[Bitcoin paper]. Each block goes to the fork with a probability equal to the attacker's share of all space, ignoring
network delay. The chance that the fork ever catches up from some number of blocks behind is the ratio of the attacker's
space to the honest space, raised to that number. For example, an attacker with a third of all space has a ratio of 1/2,
so a fork 20 blocks behind catches up with a chance of \\( 2^{-20} \\).

[Bitcoin paper]: https://bitcoin.org/bitcoin.pdf

A fork that the attacker builds in secret from the start isn't behind at first. To replace as many blocks as possible,
it has to reach `block_confirmation_depth` blocks before the chain does, because after that nodes reject it. The
attacker can try again and again, so what counts is how often one of the forks succeeds (see
[How much space has to be honest]).

[How much space has to be honest]: #how-much-space-has-to-be-honest

A fork built later from far in the past can't catch up without a faster timekeeper, which counts like extra space (see
[A faster timekeeper]). And nodes that follow the chain reject any fork that branches off below the archiving point,
however it was built (see [Why a fixed depth is safe]).

<!-- TODO: describe how a node that joins the network tells the chain from a long-range fork once sync is decided -->

### Beacon chain forks and shards

**Threat:** an attacker replaces the last beacon chain blocks, and with them the shard blocks that reference them.

The newest beacon chain blocks are replaced most often, so shard blocks can't reference them (see
[Which block is referenced]). The table shows how often a referenced block is replaced later, on its own and with an
attacker that has 30% of all space and publishes its beacon chain blocks late to replace honest ones:

[Which block is referenced]: Sharding/Shard_blocks.md#which-block-is-referenced

| Depth of the reference | Without an attacker | With an attacker |
|------------------------|---------------------|------------------|
| 0                      | 3% to 10%           | 12% to 15%       |
| 1                      | 0.1% to 1.1%        | 1.2% to 2.7%     |
| 2                      | up to 0.13%         | 0.1% to 0.6%     |
| 3                      | up to 0.01%         | 0.02% to 0.15%   |

**Threat:** an attacker publishes beacon chain blocks late, so that references of earlier shard blocks become too old.

Producers reference depth 3, and every late beacon chain block with an earlier slot than the shard block makes the
reference deeper. With a limit of 6, the attacker from above makes about 2% of all shard blocks invalid this way. With a
limit of 7 it is about 0.9%, and with a limit of 8 up to 0.4%. Without an attacker, practically no shard blocks are
affected. A higher limit lets farmers continue on a shard for longer after the rotation has ended. With the planned
limit of 8, that is about 2% of a rotation.

The lower limit is 2 because the depth can also decrease in a beacon chain reorg (see [Which block is referenced]). With
a lower limit of 3, 0.03% to 0.2% of all shard blocks would become invalid this way without any attacker. With 2, it
practically never happens.

<details>
<summary>How the shares were computed</summary>

The numbers come from a simulation of 24 nodes with the same space, `slot_probability` of 1/12 and
`block_authoring_delay` of 4 slots. A block takes a random time to reach each other node, 1 s, 2 s or 3 s on average and
at most twice as long. The ranges cover these delays. Every number is the average of four runs with 300,000 slots each.

1. **Honest nodes** extend the best block they know and publish blocks right away. As in
   [How much space has to be honest], they win more often than `slot_probability`, to make up for blocks wasted because
   of the delay.
2. **The attacker** knows all blocks at once, and its blocks reach everyone without delay. It extends a fork of its own
   in secret. When the honest chain is about to catch up, it publishes just enough blocks to replace it (selfish mining,
   see [Eyal and Sirer]). It gives up the fork when it falls behind.
3. **Shard blocks** are made by honest nodes every three slots, with a reference at each depth on the best chain that
   the node knows at that moment.
4. **At the end**, each reference is compared with the resulting beacon chain: whether the referenced block is on it,
   and at which depth.

This attacker wants to win more beacon chain blocks than its share of space. One that gives up beacon chain blocks to
harm shards could do more.

[Eyal and Sirer]: https://arxiv.org/abs/1311.0243

</details>

## How much space has to be honest

The protocol is designed for at least 70% of all plotted space being honest. A simple majority isn't enough, for three
reasons:

- **Luck.** Blocks are won at random, so a fork with less space is sometimes ahead for a while. Deeper confirmation
  makes that rarer.
- **Network delay.** Honest farms that win before they have seen each other's blocks extend the same parent, and only
  one of these blocks stays on the chain. An attacker that builds its own fork wastes none.
- **Many forks.** The attacker can farm several forks and keep the best one (see [Simulating many forks]).

[Simulating many forks]: #simulating-many-forks

The last two set a limit that no confirmation depth can overcome. Honest farms need more than about 55% of all space if
blocks reach all farms instantly, and more than about 59% if that takes 2 s. The closer the honest share is to the
limit, the deeper confirmation has to be. The table shows the `block_confirmation_depth` at which an attacker that tries
all the time succeeds at most once in 1000 years:

| Honest space | No delay | 1 s of delay | 2 s of delay | 3 s of delay |
|--------------|----------|--------------|--------------|--------------|
| 65%          | 210      | 280          | 410          | 850          |
| 67%          | 160      | 200          | 280          | 450          |
| 70%          | 110      | 130          | 160          | 210          |
| 75%          | 70       | 70           | 80           | 100          |

So the planned depth of 200 blocks is enough for 70% with up to 2.8 s of delay. The rest is a margin, for example for an
attacker whose timekeeper is somewhat faster (see [A faster timekeeper]).

<details>
<summary>How the confirmation depths were computed</summary>

Inputs: `slot_probability` of 1/12 and slots of 1 s, so a block every 12 s or about 2.6 million blocks a year, and
`entropy_injection_interval` of 100 blocks. `delay` is the time in seconds that a block takes to reach all honest farms.
It is an assumption, not a measurement. The attacker builds its forks in private, has as many timekeepers as it needs,
all as fast as the public one, and its blocks have no delay.

**Speed of both sides.** In the worst case, honest farms waste all wins in the `delay` slots after each block. Retargets
keep the chain at `slot_probability` blocks per slot regardless, so honest farms win more often in the remaining slots.
The attacker's forks benefit from the same solution range:

- `honest_wins_per_slot = slot_probability / (1 - slot_probability · delay)`
- `attacker_wins_per_slot = honest_wins_per_slot · attacker_share / honest_share`

**The limit.** The chain outgrows all forks of the attacker if `slot_probability` is larger than
`1.21 · attacker_wins_per_slot`. That is the same as
`honest_share · (1 - slot_probability · delay) > 1.21 · attacker_share`. A faster timekeeper multiplies the right side
by its speed advantage.

**One fork.** A fork succeeds if it has `block_confirmation_depth` blocks before the chain has as many after the point
where the fork branched off. Both times are sums of random waiting times (Gamma distributions). For the chain, `delay`
is added for each block.

**Many forks.** A fork contains an injection block every `entropy_injection_interval` blocks. From each of them on,
every further win of the attacker starts another fork with challenges of its own, which the calculation treats as
independent. The chance that at least one of them succeeds is computed from the last injection block backwards, and
averaged over the positions where the fork can branch off.

**Successes per year.** The attacker can start a fork from every block, so the chance is multiplied by the number of
blocks in a year. Forks from neighbouring blocks tend to succeed together and count as one success. In simulations with
a single fork from every block, about one in 6 successful forks is a separate success if the attacker wins 30% of all
blocks, and one in 4 at 25%. Simulations of all forks at once, with an interval of 50 blocks, give about twice as many
separate successes, so the result is multiplied by 2. With longer intervals the factor is likely smaller, so the result
errs on the safe side.

**The depth** is then the smallest one with at most 0.001 successes a year. It isn't proven that a private fork is the
best attack on this protocol, only on similar ones.

</details>

<details>
<summary>How the block time, confirmation depth and injection interval were chosen</summary>

The three are chosen together with the model above, for 70% honest space and at most one success in 1000 years.

**Block time.** What matters is network delay as a share of the time between blocks, so shorter blocks need a smaller
delay to be as safe. This is the depth needed with an injection interval of 100 blocks:

| Block time | 1 s of delay | 2 s of delay | 3 s of delay |
|------------|--------------|--------------|--------------|
| 6 s        | 163          | 346          | over 1300    |
| 8 s        | 143          | 215          | 488          |
| 10 s       | 133          | 175          | 272          |
| 12 s       | 127          | 157          | 210          |
| 15 s       | 121          | 141          | 172          |
| 20 s       | 115          | 128          | 145          |

Shorter blocks don't confirm sooner unless the delay is well below 1 s, and they fail first if it turns out higher than
expected. Longer blocks tolerate more delay but make every confirmation take longer. A block every 12 s with a depth of
200 confirms in about 40 minutes and stays within the target up to about 2.8 s of delay, which is the largest unknown
until block propagation can be measured.

**Injection interval.** The gain from many forks comes from choosing the slots of injection blocks, so fewer injection
blocks within the confirmation depth mean less gain. This is the depth needed at a block every 12 s:

| `entropy_injection_interval` | 2 s of delay | 3 s of delay |
|------------------------------|--------------|--------------|
| 25 blocks                    | 204          | 324          |
| 50 blocks                    | 170          | 238          |
| 100 blocks                   | 157          | 210          |
| 200 blocks                   | 151          | 197          |

A longer interval lets a faster private timekeeper build up a longer lead before the next injection resets it, and
fresh entropy enters the chain less often (see [A faster timekeeper]). 100 blocks gets most of the gain of longer
intervals. `entropy_injection_lookback_depth` is then 2, the smallest value that keeps the source block confirmed.

</details>

### How much space a leaf shard needs

Every rotation assigns whole farms to random leaf shards (see [Shard assignment]). So an attacker with less than half of
all space sometimes gets a majority in one of them. The more farms a leaf shard has, the closer it is to the mix of all
farms, and the rarer that gets. The table shows how much space a leaf shard needs so that it happens in any of 1024 leaf
shards at most once in 1000 years, with 2 s of delay and planned rotations of 360 blocks. Farms are assumed full and
storing as many chunks per record as they can, about 123 TiB each (see [Choosing among proofs]):

| Honest space | Full farms per leaf shard | Space per leaf shard |
|--------------|---------------------------|----------------------|
| 65%          | 580                       | 70 PiB               |
| 70%          | 290                       | 35 PiB               |
| 75%          | 170                       | 20 PiB               |

So a leaf shard needs about 35 PiB. The number of shards doesn't change by itself: it only ever increases, by a decision
of the community, and this is the space to plan with. An increase stays in place even if plotted space drops later.

A majority in a leaf shard lasts for one rotation. It can replace blocks that the shard has already confirmed itself. To
get a wrong segment into global history, its fork also has to stay ahead until the beacon chain confirms the segment.
The planned `shard_confirmation_depth` spans three rotations, each with other farms.

[Shard assignment]: Sharding/Shard_assignment.md

<details>
<summary>How the space per leaf shard was computed</summary>

Inputs: `slot_probability`, `delay` and slots as above, rotations of 360 blocks or 72 minutes, and 1024 leaf shards. All
farms are full and store as many chunks per record as they can, which is the worst case: smaller farms make the mix of
farms in a shard more even. Farms that store only the chunks that plotting prescribes need 0.52 times the space for the
same number of farms.

1. **What counts as a majority.** Honest farms of a leaf shard waste some of their blocks because of the delay, so its
   chain grows in proportion to `honest_share / (1 + slot_probability · delay · honest_share)`. With 2 s of delay, an
   attacker with 48% of the space of the shard is as fast. All forks of a shard use the challenges of the beacon chain,
   so many forks don't help.
2. **How often shards change.** 1024 leaf shards with 7305 rotations a year get about 7.5 million random sets of farms.
   For at most 0.001 failures a year, a single one may fail with a chance of about \\( 10^{-10} \\).
3. **The chance for one shard in one rotation.** The numbers of farms of both sides in a leaf shard are random (Poisson
   distributions), with averages of `farms_per_leaf_shard · attacker_share` and `farms_per_leaf_shard · honest_share`.
   The chance is the sum over all combinations where the attacker has at least 48% of the farms.
4. **The result** is the smallest `farms_per_leaf_shard` for which the chance is low enough.

The honest share matters most. At 70%, allowing one failure in 100 years instead of 1000 takes 260 farms instead of 290,
and 64 leaf shards instead of 1024 take 250.

For the fork that has to stay ahead for the whole `shard_confirmation_depth`, the attacker's share is the average of its
shares in all rotations, and the number of blocks of both sides is random too. With 70% honest space and 290 farms per
leaf shard, this succeeds less than once in 1000 years over two rotations, and less than once in a million years over
three.

</details>

## Attacks on seals and keys

### Stealing a solution

**Threat:** someone takes a published solution and puts it into a block with other contents.

The new block needs a seal of its own pre-seal hash that leads to the same farm commitments root. The thief has three
options (see [How verifiers get the roots] for what the seal is checked against):

1. **Forge a seal with one of the farm's keys.** The thief has to find a digest with exactly the digits of a known
   signature, or invert a hash chain (see [Security level]).
2. **Use a key of its own with a proof that ends at the farm's seal key commitments root.** The thief has to find a key
   whose public key, or a node computed from it, equals a node of the farm's tree. It can't aim at many nodes at once.
   The key index is part of every hash of a key and also its position in the tree, so each key it tries can only match
   the nodes above that one position. The hash function of the tree is different for every farm, so a search can't
   target many farms either (see [Why only seal keys depend on the farm and the chain]).
3. **Find another sector ID for which the published proofs still verify.** That amounts to finding a new solution, with
   storage of one's own. It isn't theft anymore, and it is the cheapest option.

The first two take about \\( 2^{128} \\) hashes, or \\( 2^{64} \\) for a quantum computer.

[How verifiers get the roots]: Farming/Farm_commitments.md#how-verifiers-get-the-roots
[Security level]: Primitives/One_time_signatures.md#security-level
[Why only seal keys depend on the farm and the chain]: Farming/Farm_commitments.md#why-only-seal-keys-depend-on-the-farm-and-the-chain

Seals can't be altered either. To seal the same block again with the same key, an outsider needs another randomizer
whose digest has the same digits. A randomizer has 9 bytes, so there are \\( 2^{72} \\) of them against \\( 2^{128} \\)
digests. Such a randomizer exists only with a probability of about \\( 2^{-56} \\). So nobody but the farm can change
the root of a sealed block.

### Reusing a seal key

**Threat:** a farm signs two different pre-seal hashes with one seal key, and anyone can then forge seals with it.

A reused key lets anyone seal any solution of that farm (see [A seal key never signs two messages]). The damage stops at
that farm: a forged seal leads only to its own farm commitments root, and the keys of other farms are unrelated (see
[Hashing inside a signature]).

[Hashing inside a signature]: Primitives/One_time_signatures.md#hashing-inside-a-signature
[A seal key never signs two messages]: Farming/Farm_identity_and_seal_keys.md#a-seal-key-never-signs-two-messages

<!-- TODO: describe what happens to blocks sealed with a reused key once equivocation is decided -->

### Grinding farm commitments

**Threat:** a farm searches for farm commitments that open in two ways, or for a farm commitments root with useful
properties.

The farm commitments root has 32 bytes, so two sets of commitments with the same root cost about \\( 2^{128} \\) hashes.
The shard membership commitments tree beneath it has 16-byte nodes, so a collision inside it costs only about
\\( 2^{65} \\) hashes. The farm needs two chain ends for the same chain index that lead to the same root. It tries many
values for the neighbouring node of each of them, until both pairs have the same parent node.

With such a tree, the farm has two values for each of the \\( 2^{10} \\) rotations of the chain, and can choose between
two shards. But the neighbouring node came from the search, so it isn't the end of a real chain. In the \\( 2^{10} \\)
rotations of that other chain, the farm has no value to reveal and can't produce blocks.

So the search buys little: a choice between two shards for one farm, paid for with as many rotations without blocks. The
keys of this tree are fixed, so the search can start before launch, and any farm can reuse a collision found in it. On
the beacon chain it has no effect, because it accepts farms of all shards.

[Node sizes]: Primitives/Hashing_and_Merkle_trees.md#node-sizes

Trying many roots doesn't make sectors win more often. A root fixes the farm's sector IDs, which decide pieces, seeds
and audits. But audits use challenges that don't exist yet when the farm plots. Every root gives each sector index one
replot point per period, so no root replots less.

## Hash sizes

Most hashes in consensus have 32 bytes, including every hash that others rely on to identify content, such as block
roots and roots of history. Seals and the trees of farm commitments use 16-byte hashes, because their signatures and
proofs are in every block header (see [Node sizes]). There an attack has to hit a fixed target: a preimage or a second
preimage, for which 16 bytes give 128 bits of security against classical attackers. Collisions of seal digests don't
help, because randomizers can't be predicted and the signed message is a 32-byte hash (see [Randomizers]). Every key
index, chain and position of a seal key has its own hash function, and so does the seal key commitments tree of each
farm. So a search targets one value at a time (see [Hashing inside a signature]). Collisions matter only in the shard
membership commitments tree (see [Grinding farm commitments]).

[Grinding farm commitments]: #grinding-farm-commitments
[Randomizers]: Primitives/One_time_signatures.md#randomizers

Proof-of-Time values have 16 bytes because an AES block does. The inputs of Proof-of-Time are public, so neither
preimages nor collisions of its values give anything. What matters is that an output can't be obtained without the
sequential computation, for which no quantum speed-up is known (see [Why AES]). The global challenge, injected entropy
and Proof-of-Space seeds (32 bytes) and the audit value (8 bytes) are used as random values, not to identify anything.
So no collision or preimage of them helps an attacker either.

| Size      | Values                                         | Attack, and what it gives                    | Classical        | Quantum          |
|-----------|------------------------------------------------|----------------------------------------------|------------------|------------------|
| 16&nbsp;B | Hashes inside seals, seal key commitments tree | Preimage or second preimage: steal solutions | \\( 2^{128} \\)  | \\( 2^{64} \\)   |
| 16&nbsp;B | Shard membership commitments                   | Preimage: the next shard of some farm        | ~\\( 2^{108} \\) | ~\\( 2^{54} \\)  |
| 16&nbsp;B | Shard membership commitments                   | Preimage: the next shard of a chosen farm    | \\( 2^{128} \\)  | \\( 2^{64} \\)   |
| 16&nbsp;B | Shard membership commitments tree              | Collision: a choice of two shards            | ~\\( 2^{65} \\)  | ~\\( 2^{64} \\)  |
| 32&nbsp;B | Farm commitments root                          | Collision: a choice of two shards            | \\( 2^{128} \\)  | ~\\( 2^{128} \\) |
| 32&nbsp;B | Sector IDs                                     | Collision: one sector counted twice          | \\( 2^{128} \\)  | ~\\( 2^{128} \\) |
| 32&nbsp;B | Pre-seal hash                                  | Collision: one seal, two headers             | \\( 2^{128} \\)  | ~\\( 2^{128} \\) |
| 32&nbsp;B | Block, history and state roots                 | Collision: other contents                    | \\( 2^{128} \\)  | ~\\( 2^{128} \\) |

The classical costs follow from the output size. A collision takes about as many hashes as the square root of the number
of possible outputs, and a preimage about as many as the number itself. The shard membership commitments of all farms
share one hash function, so a preimage search targets all farms at once. With about \\( 2^{20} \\) farms, it hits some
farm after about \\( 2^{108} \\) hashes (see [Why only seal keys depend on the farm and the chain]). Grover's algorithm
halves the bits of preimage searches. Quantum collision search does little better than classical search in realistic
cost models, which count the hardware it needs.

<!-- TODO: describe quantum speed-ups of Proof-of-Space table building or time-memory trade-offs if an analysis is done
     -->
