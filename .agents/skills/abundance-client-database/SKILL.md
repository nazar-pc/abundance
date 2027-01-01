---
name: abundance-client-database
description: Design decisions and rejected proposals of the client database in this repository, and what is planned for it. Use when working on or reviewing `ab-client-database`, its storage format, crash recovery, freeing, size or shard instances, when changing how `ab-node` opens databases or runs shards, and before proposing a different design there or reporting that something in it is missing.
---

# Client database: decisions and plans

Read `CONTRIBUTING.md`, the crate documentation of `ab-client-database` and the documentation of
`ClientDatabaseOptions` first. They describe the format, recovery, the worker, shards and the size. This only adds why
things are the way they are, what was proposed and not taken up, and what is planned.

## Rejected proposals

### Writing and freeing

- Writing blocks that are still in memory on shutdown was implemented and dropped, the crate documentation has the
  reason.
- Waiting for all writes in flight before reusing a page group was rejected, nothing may slow down writes to make
  freeing safe. Free page groups remember the write that freed them instead.
- Tracking where segment headers after the last page were written last, to only write them again when needed, was
  implemented first. It was more complex and lost headers during Snap sync, so they are written again with every base
  block.
- Storage items that only commit permanent storage items were removed. There was one for each permanent page, so storing
  all headers first during Snap sync would have outgrown the size of the database.
- An empty temporary storage item that commits headers ending exactly at a page boundary was rejected as a waste. The
  next block commits them.
- Orphaned blocks were tracked by block root and by block number before they were counted for each page group. Both were
  more complex and had gaps after reopening.
- Removing blocks that became invalid in a beacon chain reorg from memory was implemented and dropped. They stay as a
  fork, otherwise they would be written again once the beacon chain switches back, which complicates writes and replay.
- `fsync` or another barrier isn't wanted, lost data is synced again.

### Format

- `DATABASE_VERSION` isn't bumped while the format is unreleased, even if a review asks for it.
- Constants for storage item variants next to an enum for each page group kind were rejected as fragile. One enum has
  all of them, so storage items of another kind fail to decode.
- Finding the next page group from links in page group headers would make next page group entries unnecessary. But a
  stale page group header in a free page group could then continue the log.
- Fitting more headers into a page by dropping the fixed number per page gains about 2% and makes page boundaries depend
  on history.

### Shards

- A single channel to the worker for all database instances needs explicit close messages, a guard for cancelled opening
  and a mutex around the sender, and isn't faster.
- A separate handle for opening shards was rejected. Opening them from their parent makes the types follow the
  hierarchy.
- There is no `stop()` for a shard. It stops when its database instance is dropped, and an instance that exists but
  can't be used is not wanted.
- Shards that were stopped or joined aren't recorded on disk. After a restart, page groups with data of a shard are the
  only source, and the node decides what to do with each shard.
- The order of closed shards is only approximate, an exact one needs a write when a shard closes or reading all logs on
  opening.
- Limits on the number of shards belong to the node. The database only refuses shards that don't fit.

### Size

- No safety factor is added to the minimum size, and nothing about it is recorded in the database.
- Slight overestimates are fine if they keep the formulas simple. `ShardIndex::MAX_SHARDS` is used on purpose, the real
  number of shards is only known from the chain, which needs the database first.

## Planned: state

Nothing of this is designed in detail yet:

- Nodes keep only roots of state entries in RAM. If there are too many, the lowest levels of the tree are dropped, and
  transactions carry longer proofs. How many levels are kept is an agreement between clients, not consensus.
- Transactions declare the slots they read and write, so the number of roots that a block changes is bounded by its
  size. Blocks will store these roots in place of `system_contract_states`.
- Recently used state entries will be cached in a third kind of page groups that are otherwise free. It is a cache that
  can be dropped at any time, not a log, and must not get in the way of shards that need the space.

## Testing

Writes finish in any order, so the most useful crash test loses a write in front of a later one that reached the disk.
`test_utils` has a storage backend that holds, tears and fails writes for this. Several bugs in recovery and
freeing had this shape.
