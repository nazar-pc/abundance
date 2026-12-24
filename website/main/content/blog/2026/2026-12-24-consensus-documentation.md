---
title: Consensus documentation
date: 2026-12-24
draft: false
description: Technical documentation of the sharded permissionless Proof-of-Archival-Storage consensus for you and your friendly robots
tags: [ status-update ]
authors: [ nazar-pc ]
---

In the previous post I mentioned that [the consensus is finally post-quantum secure]. With that and the work I've done
since, I expect the biggest breaking changes to the consensus protocol to be behind us.

[the consensus is finally post-quantum secure]: ../2026-12-18-post-quantum-sharded-consensus

<!--more-->

Ever since that post I've been hard at work on consensus documentation, which you can now find in the [book]. There are
still some TODOs and details to fill in, but the majority of the protocol is there: from a single-chain post-quantum
evolution of [Subspace] to the sharding extension and security implications of it all.

[book]: https://abundance.build/book/
[Subspace]: https://academy.autonomys.xyz/subspace-protocol/consensus

## Simpler protocol

As I've been working through various aspects of the protocol, I found ways to simplify things. The inherent complexity
of it all is already high enough to not want extra incidental complexity on top.

The first thing I did was get rid of [SCALE codec] in the archiver in [PR 1035]. While SCALE codec itself is quite nice,
it contains variable size integers and forces memory copies in places where I would rather not have them. Variable size
integers especially have been a substantial source of complexity in archiving historically. While at it, I adjusted the
API, since segments produced during initial archiving are incomplete until they are confirmed on the beacon chain with a
super segment. Now the API reflects this, cutting down on memory copies, allocations and likely peak memory usage as
well. Happy to finally get this over with!

[SCALE codec]: https://github.com/paritytech/parity-scale-codec
[PR 1035]: https://github.com/nazar-pc/abundance/pull/1035

While discussing chain bootstrapping and parameters, I came to the conclusion that a stronger binding of the farm to the
chain is needed, such that plotting is not possible without the external Proof-of-Time (PoT) entropy that is needed to
start the chain itself. [PR 1038] both binds each farm to the genesis root of the beacon chain and puts external entropy
in the genesis block. This both fulfills the requirement and removes a few special cases from PoT handling, since the
genesis block of the beacon chain no longer has zeroes in its PoT fields. It is still a bit special in that it stores
the same PoT output as both its own and future PoT, which I might address in the future too. Otherwise, it behaves like
any other block, which is so much cleaner!

[PR 1038]: https://github.com/nazar-pc/abundance/pull/1038

Then, looking closer at farm rotation, I came to the conclusion that the identity hash is useless in all cases except
one, and the only case where it did something at all was kind of weak anyway, so [PR 1044] removed it along with some
other simplifications. As a result, some of the keys are now fixed at compile time, simplifying APIs. The only tradeoff
is that with 2^20 farms, breaking shard rotation privacy (finding a preimage) now takes about 2^108 hashes instead of
2^128, since the keys are shared by all farms. Since this only reveals one rotation of one farm that the attacker can't
even choose, it is still completely impractical and well worth the reduced complexity.

[PR 1044]: https://github.com/nazar-pc/abundance/pull/1044

Looking at replotting next, I decided the grace period for replotting is not worth the complexity either and removed it
in [PR 1045]. The reason is that it complicates the API and worsens some parameters around farm size amplification,
while the only benefit is that the farmer doesn't lose a brief period of time auditing a sector that just expired. With
sectors expiring rarely and replotting individual sectors not taking that much time, it didn't justify baking such logic
into the consensus itself. While at it, I also removed entropy from the replot schedule. With only 32 replotting periods
ever, each larger than the previous one, that randomness barely did anything anyway.

[PR 1045]: https://github.com/nazar-pc/abundance/pull/1045

## Revising parameters

[PR 1050] changed a bunch of parameters, including increasing the target block time from 10 seconds to 12 seconds and
deepening confirmations. While unfortunate from the user experience point of view, it seems unavoidable for security
reasons. BTW, for security the target is at least 70% of all plotted space globally being honest (not per shard, despite
the sharded protocol!) and at most ~2.8 seconds block propagation time. We'll see how it works out in the end. The max
number of pieces in a sector also became a fixed consensus constant instead of a potentially variable parameter, which
was not worth the complexity either.

[PR 1050]: https://github.com/nazar-pc/abundance/pull/1050

Now there is a whole [section about security of the protocol] in the book, with specific attacks, numbers and
methodology behind them. Please take a look and let me know if you find any holes Claude and I have missed so far.

[section about security of the protocol]: https://abundance.build/book/Consensus/Putting_it_together/Security.html

The section also has concrete numbers for the amount of space the network needs to sustain a specific number of shards,
or the number of shards as a function of space if you want to look at it that way.

## Next steps

With consensus documentation in place, I'll probably spend more time on sharding implementation now. It is a big lift
with a lot of moving parts, so don't be surprised if I get bored and do some fun things in the meantime to distract
myself. Either way I'll be working on something potentially useful for the wider community.

If sharded consensus is something that interests you, [Zulip] is a good place to discuss it. With that, I'll be writing
about new developments again some time soon.

[Zulip]: https://abundance.zulipchat.com/
