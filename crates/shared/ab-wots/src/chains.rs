//! Walking of many hash chains at once

use crate::{ChainIndex, ChainPosition, ChainStep, HASH_BYTES, HashLen, NUM_LANES, WotsHasher};

/// Number of chains of `NUM` keys with `CHAINS` chains each, the length of an array of jobs of all
/// of them
pub(crate) const KEYS_CHAINS<const CHAINS: usize, const NUM: usize>: usize = CHAINS * NUM;

/// Chain to walk from `position` to `end`, `value` is the value at `position`
pub(crate) struct ChainJob<'a, KeyAddress, const N: HashLen> {
    pub(crate) key: &'a KeyAddress,
    pub(crate) chain: ChainIndex,
    pub(crate) position: ChainPosition,
    pub(crate) end: ChainPosition,
    pub(crate) value: [u8; HASH_BYTES::<N>],
}

impl<'a, KeyAddress, const N: HashLen> ChainJob<'a, KeyAddress, N> {
    /// Jobs for chains `0..CHAINS` of the key at `key`, each starting at `positions[i]` with
    /// `values[i]` and ending at `ends[i]`.
    ///
    /// Positions must not be after the corresponding ends.
    #[inline(always)]
    #[cfg_attr(feature = "no-panic", no_panic::no_panic)]
    pub(crate) fn for_key<const CHAINS: usize>(
        key: &'a KeyAddress,
        values: &[[u8; HASH_BYTES::<N>]; CHAINS],
        positions: &[ChainPosition; CHAINS],
        ends: &[ChainPosition; CHAINS],
    ) -> [Self; CHAINS] {
        const {
            assert!(
                CHAINS <= usize::from(u16::MAX) + 1,
                "Chain indices must fit into `u16`"
            );
        }

        let mut jobs = values.map(|value| Self {
            key,
            chain: ChainIndex::new(0),
            position: ChainPosition::START,
            end: ChainPosition::START,
            value,
        });
        for (index, (job, (&position, &end))) in
            jobs.iter_mut().zip(positions.iter().zip(ends)).enumerate()
        {
            job.chain = ChainIndex::new(
                u16::try_from(index)
                    .expect("Number of chains fits into `u16`, asserted above; qed"),
            );
            job.position = position;
            job.end = end;
        }
        jobs
    }

    /// Number of steps from `position` to `end`
    #[inline(always)]
    fn remaining_steps(&self) -> u8 {
        u8::from(self.end).saturating_sub(u8::from(self.position))
    }

    #[inline(always)]
    fn step(&self) -> ChainStep<'a, KeyAddress, N> {
        ChainStep {
            key: self.key,
            chain: self.chain,
            position: self.position,
            value: self.value,
        }
    }
}

/// Walks every chain of `jobs` from its position to its end, after which `value` of each job is the
/// value at its end.
///
/// Steps are hashed in batches of [`WotsHasher::LANES`], and a lane whose chain reached its end
/// continues with the next chain that didn't, such that lanes stay busy even though chains have
/// different lengths. Chains are started from the longest one, such that the shortest ones fill
/// lanes at the end, which takes close to the minimum number of batches. Hashers with a single lane
/// hash steps one by one with [`WotsHasher::chain_step()`].
#[inline]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
pub(crate) fn walk_chains<const N: HashLen, Hasher, const JOBS: usize>(
    hasher: &Hasher,
    jobs: [&mut ChainJob<'_, Hasher::KeyAddress, N>; JOBS],
) where
    Hasher: WotsHasher<N>,
{
    // Hashers without parallelism walk chains one by one, without the overhead of lanes
    if NUM_LANES::<N, Hasher> == 1 {
        for job in jobs {
            while job.position < job.end {
                job.value = hasher.chain_step(&job.step());
                job.position = job.position.next();
            }
        }
        return;
    }

    let mut pending = longest_first(jobs)
        .into_iter()
        .flatten()
        .filter(|job| job.position < job.end);
    let mut lanes = [const { None }; NUM_LANES::<N, Hasher>];
    for lane in &mut lanes {
        *lane = pending.next();
    }

    let Some(first_job) = lanes.iter().flatten().next() else {
        return;
    };
    // Steps stay in lanes between batches and values are copied from and to jobs only when lanes
    // switch chains. Lanes without a chain keep hashing their last step, whose values are ignored.
    let mut steps = [first_job.step(); NUM_LANES::<N, Hasher>];
    for (step, lane) in steps.iter_mut().zip(&lanes) {
        if let Some(job) = lane {
            *step = job.step();
        }
    }

    let mut scratch = Hasher::Scratch::default();
    while lanes.iter().any(Option::is_some) {
        hasher.chain_steps(&mut steps, &mut scratch);

        for (step, lane) in steps.iter_mut().zip(&mut lanes) {
            let Some(job) = lane else {
                continue;
            };
            let position = step.position.next();
            if position == job.end {
                job.value = step.value;
                job.position = position;

                // Without the next chain, the lane keeps hashing the last step at its last
                // position, such that hashers only ever see positions of real chain steps
                *lane = pending.next();
                if let Some(job) = lane {
                    *step = job.step();
                }
            } else {
                step.position = position;
            }
        }
    }
}

/// `jobs` ordered by the number of remaining steps, starting from the largest.
///
/// This is a counting sort, unlike sorting functions of `core` it can't panic.
#[inline(always)]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
fn longest_first<'a, 'k, KeyAddress, const N: HashLen, const JOBS: usize>(
    jobs: [&'a mut ChainJob<'k, KeyAddress, N>; JOBS],
) -> [Option<&'a mut ChainJob<'k, KeyAddress, N>>; JOBS] {
    // Number of jobs for each number of remaining steps, then turned into the offset of the first
    // job with that number of remaining steps in the output
    let mut offsets = [0_usize; usize::from(u8::MAX) + 1];
    for job in &jobs {
        *offsets
            .get_mut(usize::from(job.remaining_steps()))
            .expect("Any `u8` is a valid offset index; qed") += 1;
    }
    let mut next_offset = 0;
    for offset in offsets.iter_mut().rev() {
        let count = *offset;
        *offset = next_offset;
        next_offset += count;
    }

    let mut ordered = [const { None }; JOBS];
    for job in jobs {
        let offset = offsets
            .get_mut(usize::from(job.remaining_steps()))
            .expect("Any `u8` is a valid offset index; qed");
        // Offsets are always smaller than the number of jobs, but the compiler can't prove it, so
        // `if let` is used to avoid a panicking branch
        if let Some(slot) = ordered.get_mut(*offset) {
            *slot = Some(job);
        }
        *offset += 1;
    }
    ordered
}

/// Compress public keys of keys at `keys` with `chain_ends`, in batches of [`WotsHasher::LANES`]
/// keys where possible
#[inline]
#[cfg_attr(feature = "no-panic", no_panic::no_panic)]
pub(crate) fn compress_public_keys<
    const N: HashLen,
    Hasher,
    const CHAINS: usize,
    const NUM: usize,
>(
    hasher: &Hasher,
    keys: &[&Hasher::KeyAddress; NUM],
    chain_ends: &[[[u8; HASH_BYTES::<N>]; CHAINS]; NUM],
) -> [[u8; HASH_BYTES::<N>]; NUM]
where
    Hasher: WotsHasher<N>,
{
    let mut public_keys = [[0; HASH_BYTES::<N>]; NUM];

    let (public_key_batches, public_keys_rest) =
        public_keys.as_chunks_mut::<{ NUM_LANES::<N, Hasher> }>();
    let (key_batches, keys_rest) = keys.as_chunks::<{ NUM_LANES::<N, Hasher> }>();
    let (chain_ends_batches, chain_ends_rest) =
        chain_ends.as_chunks::<{ NUM_LANES::<N, Hasher> }>();

    let mut scratch = Hasher::Scratch::default();
    for ((public_key_batch, key_batch), chain_ends_batch) in public_key_batches
        .iter_mut()
        .zip(key_batches)
        .zip(chain_ends_batches)
    {
        *public_key_batch = hasher.compress_public_keys(key_batch, chain_ends_batch, &mut scratch);
    }
    for ((public_key, key), chain_ends) in public_keys_rest
        .iter_mut()
        .zip(keys_rest)
        .zip(chain_ends_rest)
    {
        *public_key = hasher.compress_public_key(key, chain_ends);
    }

    public_keys
}
