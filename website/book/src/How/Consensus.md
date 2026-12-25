# Consensus

While [Proof-of-Work] and [Proof-of-Stake] have solidified as primary ways to achieve consensus in blockchains, they
both inevitably lead to centralization and potentially to reduction of security.

[Proof-of-Work]: https://wikipedia.org/wiki/Proof_of_work
[Proof-of-Stake]: https://wikipedia.org/wiki/Proof_of_stake

Proof-of-Work needs specialized hardware and cheap electricity, which limits who can participate. As difficulty grows,
rewards of small miners become rare and unpredictable, so they have to join pools. Services like Nicehash also rent out
large amounts of compute for a short time, which makes attacking anything smaller than [Bitcoin] fairly inexpensive.

[Bitcoin]: https://bitcoin.org

With Proof-of-Stake, those who already own tokens get richer, which arguably makes it a permissioned system.
Participants have to register on chain first, and most implementations limit their number with a minimum stake or a
small set of active validators. Nodes that go offline are punished, and staked tokens are locked. All of this leads to
pooling and centralization too. Nominated staking, as in [Polkadot], helps to some degree, but it doesn't replace
participating individually.

[Polkadot]: https://polkadot.com

So most networks of either kind are less decentralized than they seem, and few could support millions of participants.

## Proof-of-Space

An alternative that is talked about less is [Proof-of-Space]. There are different variations of it, but all of them
allow permissionless participation with low energy usage, and use a resource that is generic, widely distributed and
abundant: disk storage.

[Proof-of-Space]: https://en.wikipedia.org/wiki/Proof_of_space

The most prominent example is [Chia]. It is essentially an energy-efficient version of Bitcoin that fills disks with
random data instead of calculating hashes. Like almost every other Proof-of-Space blockchain, it suffers from the
[Farmer's dilemma]. Space used to store the history and state of the blockchain can't be used for farming. So a rational
farmer stores neither and relies on others to do it.

[Chia]: https://www.chia.net/
[Farmer's dilemma]: https://academy.autonomys.xyz/subspace-protocol/advancing-blockchain

## Proof-of-Archival-Storage

[Proof-of-Archival-Storage] is a flavor of Proof-of-Space that fills disks with the history of the blockchain itself
instead of random data. This resolves the Farmer's dilemma, because storing the history is how farmers win blocks. It
also has a few interesting side effects:

[Proof-of-Archival-Storage]: ../Consensus/Overview.md

* The price of on-chain storage doesn't have to be hardcoded. The chain can measure both demand (the size of its
  history) and supply (the space pledged by farmers), so an automated market maker can approximate the real price of
  hardware, whatever the token price is.
* The history of the blockchain can't be lost, however large it becomes, as long as the blockchain is operational.
  Farmers have an incentive to keep it.
* The blockchain becomes a Distributed Storage Network, because any data uploaded to it can later be retrieved from
  farmers.

To make pools less necessary, [Autonomys Network] was deployed with a voting mechanism. It makes rewards 10 times as
frequent as block rewards alone, so even relatively small farmers can receive them every week.

[Autonomys Network]: https://www.autonomys.xyz/

As a result, Proof-of-Archival-Storage seems to come closest to a consensus mechanism that is permissionless,
distributed and secure at the same time.

## What Abundance adds

Abundance builds on Subspace consensus, which [Autonomys Network] uses. Farmers store the archived history of the
blockchain and prove that they store it to win the right to produce blocks. Proof-of-Time paces the protocol. On top of
that Abundance adds three things.

The first is [Sharding]. It splits the work of the network between many chains, so that throughput grows with the number
of participants. Farms are assigned to shards at random and without registration.

The second is that all consensus primitives are post-quantum. They are built from hash functions and symmetric ciphers
only, with nothing that relies on elliptic curves. Blocks are sealed with [WOTS+C one-time signatures] built on BLAKE3.
History is committed to with BLAKE3 Merkle trees, and shard assignment uses BLAKE3 hash chains. Proof-of-Space is
derived from Chia's, and Proof-of-Time is based on AES.

The third is the [replot schedule]. Farmers have to replot from time to time, so that their plots also contain newer
history. In Subspace, parts of a plot expire at random history sizes. Here, a deterministic schedule spreads replotting
evenly over history and keeps the size of a farm bounded, which sharding depends on.

The [Consensus overview] describes the whole protocol in detail.

[Sharding]: Sharding.md
[WOTS+C one-time signatures]: ../Consensus/Primitives/One_time_signatures.md
[replot schedule]: ../Consensus/Farming/Replot_schedule.md
[Consensus overview]: ../Consensus/Overview.md
