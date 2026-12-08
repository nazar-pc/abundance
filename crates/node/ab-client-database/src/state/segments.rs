//! Segment headers and super segment headers in memory, and the highest local segment index of each
//! shard

use crate::page_group::slice::StorageItemSlice;
use crate::page_group::temporary::shard_max_local_segment_indices::ShardMaxLocalSegmentIndex;
use ab_client_api::{PersistSegmentHeadersError, PersistSuperSegmentsError};
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::segments::{
    LocalSegmentIndex, SegmentHeader, SegmentIndex, ShardSegmentRootWithPosition, SuperSegment,
    SuperSegmentHeader, SuperSegmentIndex,
};
use ab_core_primitives::shard::ShardIndex;
use ab_io_type::unaligned::Unaligned;
use std::collections::BTreeMap;
use std::num::NonZeroU64;

#[derive(Debug, Default)]
pub(crate) struct SegmentHeadersCache {
    segment_headers_cache: Vec<SegmentHeader>,
}

impl SegmentHeadersCache {
    #[inline(always)]
    pub(crate) fn last_segment_header(&self) -> Option<SegmentHeader> {
        self.segment_headers_cache.last().copied()
    }

    #[inline(always)]
    pub(crate) fn max_local_segment_index(&self) -> Option<LocalSegmentIndex> {
        self.segment_headers_cache
            .last()
            .map(|segment_header| segment_header.index.as_inner())
    }

    #[inline(always)]
    pub(crate) fn get_segment_header(
        &self,
        local_segment_index: LocalSegmentIndex,
    ) -> Option<SegmentHeader> {
        self.segment_headers_cache
            .get(u64::from(local_segment_index) as usize)
            .copied()
    }

    /// Segment headers after the last full page
    #[inline(always)]
    pub(super) fn segment_headers_after_last_page(&self) -> &[SegmentHeader] {
        self.segment_headers_cache
            .as_chunks::<{ usize::from(StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE) }>()
            .1
    }

    /// Returns segment headers that [`Self::add_segment_headers()`] needs to add, skipping
    /// segment headers that are already present.
    ///
    /// Checks that segment indices of all of them follow the last segment header, without changing
    /// the cache.
    pub(super) fn segment_headers_to_add(
        &self,
        mut segment_headers: Vec<SegmentHeader>,
    ) -> Result<Vec<SegmentHeader>, PersistSegmentHeadersError> {
        let mut maybe_last_local_segment_index = self.max_local_segment_index();

        if let Some(last_segment_index) = maybe_last_local_segment_index {
            // Skip already stored segment headers
            segment_headers
                .retain(|segment_header| segment_header.index.as_inner() > last_segment_index);
        }

        for segment_header in &segment_headers {
            let local_segment_index = segment_header.index.as_inner();
            if let Some(last_local_segment_index) = maybe_last_local_segment_index {
                if local_segment_index != last_local_segment_index + LocalSegmentIndex::ONE {
                    return Err(PersistSegmentHeadersError::MustFollowLastSegmentIndex {
                        local_segment_index,
                        last_local_segment_index,
                    });
                }
            } else if local_segment_index != LocalSegmentIndex::ZERO {
                return Err(PersistSegmentHeadersError::FirstSegmentIndexZero {
                    local_segment_index,
                });
            }

            maybe_last_local_segment_index.replace(local_segment_index);
        }

        Ok(segment_headers)
    }

    /// Add segment headers returned by [`Self::segment_headers_to_add()`], without changes to the
    /// cache in between.
    ///
    /// Returns segment headers from the first one that wasn't in a full page yet, including the
    /// added ones.
    pub(super) fn add_segment_headers(
        &mut self,
        segment_headers: &[SegmentHeader],
    ) -> &[SegmentHeader] {
        let num_old_segment_headers = self.segment_headers_cache.len();
        self.segment_headers_cache
            .extend_from_slice(segment_headers);
        let num_segment_headers_per_page =
            usize::from(StorageItemSlice::<SegmentHeader>::NUM_ENTRIES_PER_PAGE);
        self.segment_headers_cache
            .get(
                num_old_segment_headers / num_segment_headers_per_page
                    * num_segment_headers_per_page..,
            )
            .expect("Starts at most at the number of old segment headers; qed")
    }

    /// The last archived block of the segment `retained_segments` segments before the one the
    /// archiver resumes from, which is the newest segment whose last archived block is at most
    /// `max_resume_block_number`. Blocks from the returned one on are enough to recreate the
    /// `retained_segments` segments up to that one.
    ///
    /// Returns block number `0` if there is no such segment, so that everything is kept.
    pub(super) fn retained_segments_start(
        &self,
        max_resume_block_number: BlockNumber,
        retained_segments: NonZeroU64,
    ) -> BlockNumber {
        // Usually the last segment header or the one before it
        let Some(resume_segment_position) =
            self.segment_headers_cache
                .iter()
                .rposition(|segment_header| {
                    segment_header.last_archived_block.number() <= max_resume_block_number
                })
        else {
            return BlockNumber::ZERO;
        };

        usize::try_from(retained_segments.get())
            .ok()
            .and_then(|num_segments_before| {
                resume_segment_position.checked_sub(num_segments_before)
            })
            .and_then(|position| self.segment_headers_cache.get(position))
            .map_or(BlockNumber::ZERO, |segment_header| {
                segment_header.last_archived_block.number()
            })
    }

    /// All segment headers
    #[cfg(test)]
    pub(crate) fn segment_headers(&self) -> &[SegmentHeader] {
        &self.segment_headers_cache
    }
}

#[derive(Debug, Default)]
pub(crate) struct SuperSegmentHeadersCache {
    super_segment_headers_cache: Vec<SuperSegmentHeader>,
}

impl SuperSegmentHeadersCache {
    #[inline(always)]
    pub(crate) fn last_super_segment_header(&self) -> Option<SuperSegmentHeader> {
        self.super_segment_headers_cache.last().copied()
    }

    #[inline]
    pub(crate) fn previous_super_segment_header(
        &self,
        target_block_number: BlockNumber,
    ) -> Option<SuperSegmentHeader> {
        let block_number = target_block_number.checked_sub(BlockNumber::ONE)?;
        let index = match self.super_segment_headers_cache.binary_search_by_key(
            &block_number,
            |super_segment_header| {
                super_segment_header
                    .target_beacon_chain_block_number
                    .as_inner()
            },
        ) {
            Ok(found_index) => found_index,
            Err(insert_index) => insert_index.checked_sub(1)?,
        };

        self.super_segment_headers_cache.get(index).copied()
    }

    #[inline(always)]
    pub(crate) fn get_super_segment_header(
        &self,
        local_segment_index: SuperSegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        self.super_segment_headers_cache
            .get(u64::from(local_segment_index) as usize)
            .copied()
    }

    #[inline(always)]
    pub(crate) fn get_super_segment_header_for_segment_index(
        &self,
        segment_index: SegmentIndex,
    ) -> Option<SuperSegmentHeader> {
        let index = self
            .super_segment_headers_cache
            .binary_search_by_key(&segment_index, |super_segment_header| {
                super_segment_header.max_segment_index.as_inner()
            })
            .unwrap_or_else(|insert_index| insert_index);

        let super_segment_header = self.super_segment_headers_cache.get(index).copied()?;

        super_segment_header
            .segment_position(segment_index)
            .is_some()
            .then_some(super_segment_header)
    }

    /// Super segment headers after the last full page
    #[inline(always)]
    pub(super) fn super_segment_headers_after_last_page(&self) -> &[SuperSegmentHeader] {
        self.super_segment_headers_cache
            .as_chunks::<{
                usize::from(StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE)
            }>()
            .1
    }

    /// Returns super segment headers that [`Self::add_super_segment_headers()`] needs to add,
    /// skipping super segment headers that are already present.
    ///
    /// Checks that super segment indices of all of them follow the last super segment header,
    /// without changing the cache.
    pub(super) fn super_segment_headers_to_add(
        &self,
        mut super_segment_headers: Vec<SuperSegmentHeader>,
    ) -> Result<Vec<SuperSegmentHeader>, PersistSuperSegmentsError> {
        let mut maybe_last_super_segment_index = self
            .super_segment_headers_cache
            .last()
            .map(|header| header.index.as_inner());

        if let Some(last_super_segment_index) = maybe_last_super_segment_index {
            // Skip already stored super segment headers
            super_segment_headers.retain(|super_segment_header| {
                super_segment_header.index.as_inner() > last_super_segment_index
            });
        }

        for super_segment_header in &super_segment_headers {
            let super_segment_index = super_segment_header.index.as_inner();
            if let Some(last_super_segment_index) = maybe_last_super_segment_index {
                if super_segment_index != last_super_segment_index + SuperSegmentIndex::ONE {
                    return Err(PersistSuperSegmentsError::MustFollowLastSegmentIndex {
                        super_segment_index,
                        last_super_segment_index,
                    });
                }
            } else if super_segment_index != SuperSegmentIndex::ZERO {
                return Err(PersistSuperSegmentsError::FirstSegmentIndexZero {
                    super_segment_index,
                });
            }

            maybe_last_super_segment_index.replace(super_segment_index);
        }

        Ok(super_segment_headers)
    }

    /// Add super segment headers returned by [`Self::super_segment_headers_to_add()`], without
    /// changes to the cache in between.
    ///
    /// Returns super segment headers from the first one that wasn't in a full page yet, including
    /// the added ones.
    pub(super) fn add_super_segment_headers(
        &mut self,
        super_segment_headers: &[SuperSegmentHeader],
    ) -> &[SuperSegmentHeader] {
        let num_old_super_segment_headers = self.super_segment_headers_cache.len();
        self.super_segment_headers_cache
            .extend_from_slice(super_segment_headers);
        let num_super_segment_headers_per_page =
            usize::from(StorageItemSlice::<SuperSegmentHeader>::NUM_ENTRIES_PER_PAGE);
        self.super_segment_headers_cache
            .get(
                num_old_super_segment_headers / num_super_segment_headers_per_page
                    * num_super_segment_headers_per_page..,
            )
            .expect("Starts at most at the number of old super segment headers; qed")
    }

    /// All super segment headers
    #[cfg(test)]
    pub(crate) fn super_segment_headers(&self) -> &[SuperSegmentHeader] {
        &self.super_segment_headers_cache
    }
}

/// The highest local segment index of a shard
#[derive(Debug, Copy, Clone)]
pub(crate) struct MaxLocalSegmentIndex {
    pub(crate) mut(self) local_segment_index: LocalSegmentIndex,
    /// Confirmed block number at the latest write of the entry, `None` if no block was confirmed
    /// yet, see [`State::new_base()`]
    ///
    /// [`State::new_base()`]: crate::state::State::new_base
    pub(crate) mut(self) maybe_confirmed_number: Option<BlockNumber>,
}

// TODO: These are consensus state that belongs to beacon chain state, which a snap-syncing node
//  will download and verify against the state root of a block. Beacon chain state doesn't exist
//  yet, so for now such a node has no verifiable way to get them.
/// The highest local segment index of each shard included in super segments.
///
/// The number of shards is bounded and entries only ever increase.
#[derive(Debug, Default)]
pub(crate) struct ShardMaxLocalSegmentIndices {
    max_local_segment_indices: BTreeMap<ShardIndex, MaxLocalSegmentIndex>,
}

impl ShardMaxLocalSegmentIndices {
    /// The highest local segment index of the shard with `shard_index`
    #[inline(always)]
    pub(crate) fn max_local_segment_index(
        &self,
        shard_index: ShardIndex,
    ) -> Option<LocalSegmentIndex> {
        self.max_local_segment_indices
            .get(&shard_index)
            .map(|max_local_segment_index| max_local_segment_index.local_segment_index)
    }

    /// Merge `entries` written at confirmed block number `maybe_confirmed_number`, keeping the
    /// highest local segment index of each shard
    pub(super) fn add_entries<Entries>(
        &mut self,
        entries: Entries,
        maybe_confirmed_number: Option<BlockNumber>,
    ) where
        Entries: IntoIterator<Item = (ShardIndex, LocalSegmentIndex)>,
    {
        for (shard_index, local_segment_index) in entries {
            let max_local_segment_index = self
                .max_local_segment_indices
                .entry(shard_index)
                .or_insert(MaxLocalSegmentIndex {
                    local_segment_index,
                    maybe_confirmed_number,
                });
            max_local_segment_index.local_segment_index = max_local_segment_index
                .local_segment_index
                .max(local_segment_index);
            max_local_segment_index.maybe_confirmed_number = maybe_confirmed_number;
        }
    }

    /// Record the highest local segment indices of shards in segment roots of `super_segments`,
    /// written at confirmed block number `maybe_confirmed_number`.
    ///
    /// Returns the entries that changed, `None` if none changed.
    pub(super) fn add_super_segments<'a, SuperSegments>(
        &mut self,
        super_segments: SuperSegments,
        maybe_confirmed_number: Option<BlockNumber>,
    ) -> Option<Vec<ShardMaxLocalSegmentIndex>>
    where
        SuperSegments: IntoIterator<Item = &'a SuperSegment>,
    {
        let mut changed_entries = BTreeMap::<ShardIndex, LocalSegmentIndex>::new();
        for super_segment in super_segments {
            for segment_root in super_segment.segment_roots.iter() {
                let ShardSegmentRootWithPosition {
                    shard_index,
                    segment_position: _,
                    local_segment_index,
                    segment_root: _,
                } = *segment_root;

                if self
                    .max_local_segment_index(shard_index)
                    .is_none_or(|max_local_segment_index| {
                        max_local_segment_index < local_segment_index
                    })
                {
                    let max_local_segment_index = changed_entries
                        .entry(shard_index)
                        .or_insert(local_segment_index);
                    *max_local_segment_index = (*max_local_segment_index).max(local_segment_index);
                }
            }
        }

        let maybe_shard_max_local_segment_indices = (!changed_entries.is_empty()).then(|| {
            changed_entries
                .iter()
                .map(
                    |(&shard_index, &local_segment_index)| ShardMaxLocalSegmentIndex {
                        shard_index,
                        local_segment_index: Unaligned::from(local_segment_index),
                    },
                )
                .collect()
        });

        self.add_entries(changed_entries, maybe_confirmed_number);

        maybe_shard_max_local_segment_indices
    }

    /// Record that entries last written at a confirmed block number below `base_number` are
    /// written again at confirmed block number `maybe_confirmed_number`, and return them
    pub(super) fn record_entries_written_again(
        &mut self,
        base_number: BlockNumber,
        maybe_confirmed_number: Option<BlockNumber>,
    ) -> Vec<ShardMaxLocalSegmentIndex> {
        let mut entries = Vec::new();
        for (&shard_index, max_local_segment_index) in &mut self.max_local_segment_indices {
            if max_local_segment_index.maybe_confirmed_number < Some(base_number) {
                max_local_segment_index.maybe_confirmed_number = maybe_confirmed_number;
                entries.push(ShardMaxLocalSegmentIndex {
                    shard_index,
                    local_segment_index: Unaligned::from(
                        max_local_segment_index.local_segment_index,
                    ),
                });
            }
        }

        entries
    }

    /// The highest local segment indices of all shards
    #[cfg(test)]
    pub(crate) fn max_local_segment_indices(&self) -> &BTreeMap<ShardIndex, MaxLocalSegmentIndex> {
        &self.max_local_segment_indices
    }
}
