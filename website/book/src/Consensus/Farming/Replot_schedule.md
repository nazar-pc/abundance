# Replot schedule

A sector holds pieces selected from history as it was at one history size, the sector's history size (see
[Plotting]). History keeps growing, so a sector that is never replotted never holds any newer history. The replot
schedule is the consensus rule that says at which history size a sector may be plotted. A solution from a sector that
doesn't follow the schedule is invalid.

[Plotting]: Plotting.md

For a given farm, sector index and current history size, exactly one history size is valid. So the farmer has no
choice of history size, and a farm never has more than one valid sector per sector index.

## What the schedule has to achieve

Plots are the only place where all of history is kept. Nodes keep only recent blocks (see [Retrieval and storage]).
So how well history is retained depends on how sectors are replotted. Each time a sector is replotted, it selects its
pieces from the history of that time. The schedule is shaped by these requirements:

- **Old and new history stay replicated.** Sectors must be replotted as history grows, otherwise new history ends up in
  few sectors. No farm may be able to keep only a fixed subset of history, or only old history, for long.
- **No replotting spikes.** A large part of the network, or a large part of one plot, must never have to replot at the
  same time. The total amount of replotting across all farms stays smooth.
- **Not too often.** Replotting a sector costs as much as plotting it. The target is about half of a plot each time
  history doubles.
- **A fixed farm size.** A farm can't hold more valid sectors than it has sector indices.

[Retrieval and storage]: ../Archival_history/Retrieval_and_storage.md

## Farms of fixed size

The sector ID is derived from the farm commitments root, the sector index and the history size (see [Plotting]). The
sector index is a 16-bit number ([`SectorIndex`]), so a farm has at most \\(2^{16} \\) sector indices, and its size is
bounded by \\(2^{16} \\) times `max_pieces_in_sector` records. A sector of 1000 records takes about 1 GiB, so
\\(2^{16} \\) sectors take about 64 TiB. A farm that stores more chunks per record than plotting prescribes has larger
sectors, up to about 123 TiB in all (see [Choosing among proofs]).

[`SectorIndex`]: /rust-docs/ab_core_primitives/sectors/struct.SectorIndex.html
[Choosing among proofs]: ../Putting_it_together/Security.md#choosing-among-proofs

Without a rule, the same sector index could be plotted at many history sizes, and every one of these sectors would be
valid. The space behind one farm commitments root would then grow with history. The schedule allows one history size
per sector index at a time, so the maximum size of a farm is fixed, however long history gets.

A fixed size matters because a farm is assigned to a shard as a whole. Its size caps how much space one shard
assignment can move into a shard, which keeps farming power balanced between shards (see the box at the end of this
page).

## Replot periods

History sizes are grouped into replot periods that grow by a factor of 4. The period with index \\(p \\)
([`ReplotPeriodIndex`]) covers history sizes from \\(4^p \\) up to but not including \\(4^{p+1} \\). Period 0 covers
history sizes 1 to 3, period 1 covers 4 to 15, period 2 covers 16 to 63, and so on. History size is a 64-bit number,
so there are 32 periods. The last one starts at history size \\(4^{31} = 2^{62} \\).

[`ReplotPeriodIndex`]: /rust-docs/ab_core_primitives/replot_schedule/struct.ReplotPeriodIndex.html

Periods are the same for all farms. Within each period, every sector index of a farm has one replot point: a history
size inside the period, at the index's own position. For example, three sector indices of one farm could have these
replot points:

| Sector index | Period 1 (4 to 15) | Period 2 (16 to 63) | Period 3 (64 to 255) |
|--------------|--------------------|---------------------|----------------------|
| 0            | 5                  | 22                  | 230                  |
| 1            | 13                 | 17                  | 90                   |
| 2            | 7                  | 50                  | 66                   |

A sector of index 1 plotted at history size 13 stays valid until history reaches 17, and is then replotted at 17. So
a sector lives from one point of its index to the next, while history grows by a factor between 1 and 16, with a
median of 4. Since every index has its own positions, the replots of a farm are spread over each period.

## Replot points

The replot point of a sector index in the period with index \\(p \\) is derived like this:

1. Compute a keyed BLAKE3 hash of the sector index (2 bytes, little-endian) and the period index (1 byte). The key is
   derived from the farm commitments root ([`ReplotPositionKey`]).
2. Read the first 4 bytes of the hash as a little-endian number. This is the position of the sector index in the
   period, a 32-bit number.
3. Divide the position by \\(2^{32} \\). This gives a fraction \\(f \\), at least 0 and below 1.
4. The replot point is \\(4^{p + f} \\), rounded down. It is computed with integers, as described below.

[`ReplotPositionKey`]: /rust-docs/ab_core_primitives/replot_schedule/struct.ReplotPositionKey.html

Since \\(4^{p+f} = 4^p \cdot 4^f \\) and \\(4^f \\) is at least 1 and below 4, the point is always inside the
period. The fraction is uniform, so the points of many sector indices are spread evenly over the period on a
logarithmic scale. For example, half of all indices have their point in the first half of the period on that scale,
from \\(4^p \\) to \\(2 \cdot 4^p \\).

Every farm gets its own positions, because the key comes from its farm commitments root. The period index makes the
positions of one index independent from period to period. The key is derived once per farm, and the rest of the input
fits into a single BLAKE3 block, so each position costs one compression. The farm commitments root is bound to the
genesis block (see [Farm commitments]), so no replot point of any farm can be known before the chain starts.

[Farm commitments]: Farm_commitments.md

### Computing the point with integers

Every node must get exactly the same replot point, so the point is computed with integers only. Write the 32 bits of the
position as \\(b_1 \\) to \\(b_{32} \\), with \\(b_1 \\) the most significant. Bit \\(b_i \\) is worth
\\(2^{-i} \\) of the fraction. So \\(4^f \\) is the product of the factors \\(4^{2^{-i}} \\) of all set bits. The
first factor is \\(4^{1/2} = 2 \\), and each next one is the square root of the one before it.

The computation uses fixed-point numbers with 62 fractional bits: an integer that stands for itself divided by
\\(2^{62} \\). In the reference form:

1. The first factor is \\(2 \cdot 2^{62} \\). Each next factor is the integer square root of the previous factor
   shifted left by 62 bits. This gives 32 factors.
2. Start with the product \\(2^{62} \\), which stands for 1.
3. Go through the bits from \\(b_1 \\) to \\(b_{32} \\). For each set bit, multiply the product by the factor of that
   bit as 128-bit integers and shift the result right by 62 bits.
4. Shift the product right by \\(62 - 2p \\) bits. The result is the replot point.

Every shift right rounds down, and the rounding is part of the rule. So the order of the steps is fixed, and every
implementation has to follow it exactly. The product is never above the exact value of \\(4^f \\), and its relative
error is at most \\(2^{-55} \\). 62 fractional bits is the largest precision at which values between 1 and 4 fit into
64 bits and the product of two of them fits into 128 bits. The factors don't depend on the input, so they can be
computed once in advance.

## When a sector is valid

A sector is valid while its history size is the latest replot point of its index that history has reached
([`ReplotPositionKey::latest_replot_point()`]). That is the index's point in the period of the current history size if
history has reached it, and otherwise its point in the previous period. Once history reaches the next point, the sector
is no longer valid, and it never becomes valid again.

[`ReplotPositionKey::latest_replot_point()`]: /rust-docs/ab_core_primitives/replot_schedule/struct.ReplotPositionKey.html#method.latest_replot_point

Period 0 needs an exception. At genesis the history size is 1, but the points of period 0 are 1, 2 or 3, so half of
the sector indices would have nothing to plot until history grows. So history size 1 is valid for an index until
history reaches its first point above 1. From there on, the index follows the same rule as any other.

Validity depends only on the farm commitments root, the sector index, the sector's history size and the current history
size. A solution carries the sector index and the history size. Block verification recomputes the farm commitments
root from the solution and the seal (see [Farm commitments]), and the current history size of a block comes from the
latest super segment created before it (see [Global history]). The check is in [`ReplotPositionKey::check_sector()`].
If it fails, the solution is invalid and so is the block (see [Block verification]).

[Global history]: ../Archival_history/Global_history.md
[`ReplotPositionKey::check_sector()`]: /rust-docs/ab_core_primitives/replot_schedule/struct.ReplotPositionKey.html#method.check_sector
[Block verification]: ../Blocks/Block_verification.md

## How the schedule spreads replotting

Replot points are spread evenly on a logarithmic scale, and each sector index has one point each time history grows by a
factor of 4. This gives the schedule its main properties:

- **Half a plot per doubling.** While history doubles, a sector index has on average half a replot point
  (\\(\log_4 2 = 1/2 \\)). So about half of a plot has to be replotted each time history doubles.
- **A smooth replot rate.** While history grows from \\(h \\) to \\(h + 1 \\) segments, a share of about
  \\(1 / (h \ln 4) \\) of all sectors reaches a replot point. This share changes smoothly with history size.
- **Period boundaries aren't events.** Positions in consecutive periods are independent, and each is uniform. So
  nothing happens at the start of a period that doesn't happen anywhere else in it.
- **No common moments between farms.** Every farm has its own positions. Farms replot at different history sizes even
  if they joined at the same time.
- **Late farms look like early ones.** A farm that starts partway through a period plots the indices whose point
  hasn't been reached yet at their points in the previous period. Its plot then holds the same mix of history sizes as
  the plots of farms that started earlier.

History doesn't grow one segment at a time. A super segment that adds `k` segments at history size \\(h \\) makes a
share of about \\(k / (h \ln 4) \\) of every plot reach a replot point at once. That share shrinks as history grows.

A farm knows the replot points of its sector indices for all periods in advance. A farm that doesn't use all of its
sector indices can choose which ones to use, for example indices whose current sectors live long. That doesn't get it
below one replot per sector index per period on average, and it doesn't change what a sector holds: every sector
selects its pieces from all of history at its history size.

## Recent history in every sector

The share of sectors that reaches a replot point with each new segment shrinks as history grows. With uniform
selection alone, new history would stay in few sectors for a long time. This is why a share of the pieces of every
sector comes from the newest segments below its history size (see [Plotting]).

When history grows by many segments at once, the sectors whose replot points lie in between are still plotted at those
points, not at the new history size. So the segments in between also get their share of recent pieces.

The share is half of every sector, the most that the odd piece offsets allow. Even so, new history is in fewer plots
than old history for a long time, because a segment is only in sectors plotted after it was archived. History survives
only if every segment does, so the minimum replication factor has to hold for the least replicated segment, and a
smaller share would need more space in total for the same safety.

<details>
<summary>How the share of recent history was chosen</summary>

With a replot point every time history grows 4 times, the newest segments are in about `recent_history_fraction / ln 4`
times the average number of copies. This is the number of copies of segments of different ages relative to the
average, simulated for sectors that follow the replot schedule at a history of 4096 segments:

| `recent_history_fraction` | 5 to 100 segments old | 25% of history old | Oldest segment |
|---------------------------|-----------------------|--------------------|----------------|
| 1/5                       | 0.14 to 0.16          | 0.37               | 1.73           |
| 1/3                       | 0.23 to 0.26          | 0.46               | 1.44           |
| 1/2                       | 0.34 to 0.38          | 0.57               | 1.08           |

So with 1/2, the average number of copies has to be about 3 times the minimum replication factor, and about 8 times
with 1/5. The copies move from the oldest history to the newest, the total stays the same. The cost is that new sectors
take half of their pieces from the newest segments, which are requested more often right after they are archived.

</details>

## Following the schedule

When its node reports a new super segment, the farmer checks every sector and replots those whose history size is no
longer the latest replot point of their index, at that point. Sectors whose latest point is the oldest go first. The
farmer waits a random delay before it acts on a new super segment (1 to 10 minutes in the reference implementation),
which gives the new pieces time to become available.

A sector can't be replotted before history reaches its next point, because it needs pieces of the newest segments up to
that point. So each sector stops farming once per lifetime, for the delay and the time it takes to replot it. Over a
lifetime in which history grows about 4 times, that is a small share, except in the earliest history. Points are spread
the same way for every farm, so all farms lose about the same share at the same time, and their relative farming power
doesn't change.

The node tells the farmer the history size of the block it builds in each slot. The farmer doesn't submit solutions from
sectors that aren't valid at that history size, since verification would reject them. If a new block grows history
before the slot is claimed, a sector can stop being valid in between, but that is rare.

> [!TIP]
> **With shards**
>
> The shard of a farm depends on its farm commitments root. The history size is an input of the sector ID, but it
> doesn't change the shard. So the schedule is what bounds the space that is assigned to a shard together to about 64
> TiB, or 123 TiB with more chunks per record (see [Farming on many chains] and [Shard assignment]).

[Farming on many chains]: ../Sharding/Farming_on_many_chains.md
[Shard assignment]: ../Sharding/Shard_assignment.md
