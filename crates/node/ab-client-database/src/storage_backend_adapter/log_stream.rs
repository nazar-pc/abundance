//! Reading the log of a page group kind from where it starts, one page group at a time

use crate::ClientDatabaseError;
use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{DatabaseParameters, StorageItemPageGroupHeader};
use crate::page_group::{PageGroupKind, StorageItemVariant, UniqueStorageItem};
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages, SharedPages};
use crate::storage_item::{EncodedStorageItem, StorageItem, StorageItemContainer, StorageItemLink};
use ab_core_primitives::shard::ShardIndex;
use std::collections::BTreeMap;
use std::marker::PhantomData;
use tracing::debug;

/// End of the log of a page group kind, where the next storage item is written
#[derive(Debug, Copy, Clone)]
pub(super) struct LogEnd {
    /// Next sequence number to use
    pub(super) next_sequence_number: u64,
    /// Link to the last storage item, which the next storage item links to
    pub(super) last_link: StorageItemLink,
    /// Index of the page group the next storage item is written to
    pub(super) page_group_index: u32,
    /// Next page offset within the page group, at `0` the page group header is written in front of
    /// the next storage item
    pub(super) inner_next_page_offset: u32,
}

#[derive(Debug)]
pub(crate) struct StorageItemHandlerArg<SI> {
    pub(crate) storage_item: SI,
    pub(crate) page_offset: u32,
    pub(crate) num_pages: u32,
}

/// Read `num_pages` pages at `offset` into `buffer`, replacing its contents
pub(super) async fn read_pages<StorageBackend>(
    storage_backend: &StorageBackend,
    buffer: OwnedPages,
    num_pages: u32,
    offset: u32,
) -> Result<OwnedPages, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    let (result, buffer) = storage_backend
        .read(buffer, num_pages, offset)
        .await
        .map_err(|_error| ClientDatabaseError::ReadRequestCancelled)?;
    result.map_err(|error| ClientDatabaseError::ReadError {
        error: error.into(),
    })?;

    Ok(buffer)
}

/// Reads the log of a page group kind from where it starts, one page group at a time.
///
/// A storage item is accepted if it is complete, has the next sequence number and links to the
/// last accepted storage item, the log ends at the first one that isn't. Nothing is decoded before
/// it is accepted. Next page group entries are followed to the page group they name. That page
/// group enters the log only if it is in `page_group_headers` and its page group header is
/// accepted. That header must have the database, the shard and the page group kind of the log.
/// Otherwise the log ends in front of the next page group entry.
#[derive(Debug)]
pub(super) struct LogStream<'a, StorageBackend, SI> {
    storage_backend: &'a StorageBackend,
    database_parameters: DatabaseParameters,
    shard_index: ShardIndex,
    /// Page group headers of the shard by page group index, the log only enters these page groups
    page_group_headers: &'a BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
    num_page_groups: u32,
    /// Where the log continues after the last accepted storage item
    log_end: LogEnd,
    /// Pages of the page group of [`LogEnd::page_group_index`], `None` once the log ended
    maybe_pages: Option<SharedPages>,
    /// Indices of page groups of the log
    page_group_indices: Vec<u32>,
    storage_item: PhantomData<SI>,
}

impl<'a, StorageBackend, SI> LogStream<'a, StorageBackend, SI>
where
    StorageBackend: ClientDatabaseStorageBackend,
    SI: UniqueStorageItem,
{
    /// Read page group `page_group_index`, where the log of `shard_index` starts after the page
    /// group header. The log only enters page groups of `page_group_headers`, which are page group
    /// headers of the shard by page group index.
    ///
    /// Returns `None` if the page group isn't one of them or doesn't start with a page group header
    /// of the database, the shard and the page group kind of the log. A permanent page group header
    /// must also have sequence number 0 and link to nothing, since the permanent log starts with
    /// it.
    pub(super) async fn new(
        storage_backend: &'a StorageBackend,
        database_parameters: DatabaseParameters,
        shard_index: ShardIndex,
        page_group_headers: &'a BTreeMap<u32, StorageItemContainer<StorageItemPageGroupHeader>>,
        page_group_index: u32,
    ) -> Result<Option<Self>, ClientDatabaseError> {
        if !page_group_headers.contains_key(&page_group_index) {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_group_index,
                "Log can't start in a page group it may not enter"
            );
            return Ok(None);
        }

        let page_group_size = database_parameters.page_group_size;
        let pages = read_pages(
            storage_backend,
            OwnedPages::EMPTY,
            page_group_size,
            page_group_index * page_group_size,
        )
        .await?
        .into_shared();
        let Ok(storage_item) = EncodedStorageItem::read_from_pages(&pages) else {
            return Ok(None);
        };
        let log_end = LogEnd {
            next_sequence_number: storage_item.sequence_number + 1,
            last_link: storage_item.link,
            page_group_index,
            inner_next_page_offset: storage_item.num_pages,
        };

        let starts_log = storage_item.sequence_number == 0
            && storage_item.previous_link == StorageItemLink::NONE;
        let is_accepted = storage_item
            .decode::<StorageItemPageGroupHeader>()
            .is_ok_and(|container| {
                container
                    .storage_item
                    .is_of(database_parameters, SI::PAGE_GROUP_KIND, shard_index)
                    && (SI::PAGE_GROUP_KIND == PageGroupKind::Temporary || starts_log)
            });
        if !is_accepted {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_group_index,
                "Log can't start in a page group without its page group header"
            );
            return Ok(None);
        }

        Ok(Some(Self {
            storage_backend,
            database_parameters,
            shard_index,
            page_group_headers,
            num_page_groups: storage_backend.num_pages() / page_group_size,
            log_end,
            maybe_pages: Some(pages),
            page_group_indices: vec![page_group_index],
            storage_item: PhantomData,
        }))
    }

    /// End of the log and indices of its page groups, including the one the end is in
    pub(super) fn finish(self) -> (LogEnd, Vec<u32>) {
        (self.log_end, self.page_group_indices)
    }

    /// Where the log continues after the last accepted storage item
    pub(super) fn log_end(&self) -> LogEnd {
        self.log_end
    }

    /// End the log at `log_end`, which [`Self::log_end()`] returned before
    pub(super) fn end_at(&mut self, log_end: LogEnd) {
        self.log_end = log_end;
        let num_log_page_groups = self
            .page_group_indices
            .iter()
            .rposition(|&page_group_index| page_group_index == self.log_end.page_group_index)
            .expect("Page group of the log end is one of the page groups of the log; qed")
            + 1;
        self.page_group_indices.truncate(num_log_page_groups);
        self.maybe_pages = None;
    }

    /// Read the next storage item and return it with its committed link (see
    /// [`EncodedStorageItem::committed_link`]), `None` once the log ends
    pub(super) async fn next(
        &mut self,
    ) -> Result<Option<(StorageItemHandlerArg<SI>, StorageItemLink)>, ClientDatabaseError> {
        let page_group_size = self.database_parameters.page_group_size;

        loop {
            let Some(pages) = self.maybe_pages.take() else {
                return Ok(None);
            };

            let sequence_number = self.log_end.next_sequence_number;
            let inner_page_offset = self.log_end.inner_next_page_offset;
            let page_offset = self.log_end.page_group_index * page_group_size + inner_page_offset;
            let Some(storage_item) = self.read_storage_item(&pages, inner_page_offset) else {
                return Ok(None);
            };
            let link = storage_item.link;
            let committed_link = storage_item.committed_link;
            let num_pages = storage_item.num_pages;

            let log_end_in_front = self.log_end;
            self.log_end.next_sequence_number += 1;
            self.log_end.last_link = link;

            if storage_item.variant == u8::from(StorageItemVariant::NextPageGroup) {
                let StorageItemNextPageGroup { page_group_index } =
                    Self::decode(storage_item, page_offset)?;
                if page_group_index >= self.num_page_groups {
                    return Err(ClientDatabaseError::InvalidLogEntry {
                        sequence_number,
                        page_offset,
                    });
                }
                self.log_end.page_group_index = page_group_index;
                self.log_end.inner_next_page_offset = 0;
                let Some(pages) = self
                    .read_page_group(pages.try_into_owned().unwrap_or_default())
                    .await?
                else {
                    // The log ends in front of the next page group entry
                    self.log_end = log_end_in_front;
                    return Ok(None);
                };
                self.page_group_indices.push(page_group_index);
                self.maybe_pages = Some(pages);
                continue;
            }

            // The last page of a page group is left for a next page group entry
            if inner_page_offset + num_pages >= page_group_size {
                return Err(ClientDatabaseError::InvalidLogEntry {
                    sequence_number,
                    page_offset,
                });
            }
            // A page group header only starts a page group, it is not one of `SI`, so decoding
            // rejects it
            let storage_item = Self::decode::<SI>(storage_item, page_offset)?;
            self.log_end.inner_next_page_offset += num_pages;
            self.maybe_pages = Some(pages);

            return Ok(Some((
                StorageItemHandlerArg {
                    storage_item,
                    page_offset,
                    num_pages,
                },
                committed_link,
            )));
        }
    }

    /// Read the page group of [`LogEnd::page_group_index`] into `buffer` and accept its header.
    ///
    /// Returns `None` if the log may not enter the page group or the header is not accepted, which
    /// ends the log.
    async fn read_page_group(
        &mut self,
        buffer: OwnedPages,
    ) -> Result<Option<SharedPages>, ClientDatabaseError> {
        let page_group_size = self.database_parameters.page_group_size;
        let page_offset = self.log_end.page_group_index * page_group_size;
        let pages = read_pages(self.storage_backend, buffer, page_group_size, page_offset)
            .await?
            .into_shared();

        let Some(storage_item) = self.read_storage_item(&pages, 0) else {
            return Ok(None);
        };
        let link = storage_item.link;
        let num_pages = storage_item.num_pages;
        let page_group_header =
            Self::decode::<StorageItemPageGroupHeader>(storage_item, page_offset)?;
        if !page_group_header.is_of(
            self.database_parameters,
            SI::PAGE_GROUP_KIND,
            self.shard_index,
        ) {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_group_index = self.log_end.page_group_index,
                "Page group header belongs to another database, shard or page group kind, the log \
                ends here"
            );
            return Ok(None);
        }
        if !self
            .page_group_headers
            .contains_key(&self.log_end.page_group_index)
        {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_group_index = self.log_end.page_group_index,
                "Log may not enter the page group, the log ends here"
            );
            return Ok(None);
        }

        self.log_end.next_sequence_number += 1;
        self.log_end.last_link = link;
        self.log_end.inner_next_page_offset = num_pages;

        Ok(Some(pages))
    }

    /// Read the storage item at `inner_page_offset` of `pages` of the page group of
    /// [`LogEnd::page_group_index`], `None` if it doesn't continue the log
    fn read_storage_item(
        &self,
        pages: &SharedPages,
        inner_page_offset: u32,
    ) -> Option<EncodedStorageItem> {
        let page_offset = self.log_end.page_group_index * self.database_parameters.page_group_size
            + inner_page_offset;
        let remaining_pages = pages
            .get_slice(inner_page_offset * SharedPages::ALIGN..)
            .and_then(|rest| rest.try_into_start_align().ok())
            .expect("Accepted storage items end at a page boundary within the page group; qed");
        let storage_item = match EncodedStorageItem::read_from_pages(&remaining_pages) {
            Ok(storage_item) => storage_item,
            Err(error) => {
                debug!(
                    page_group_kind = ?SI::PAGE_GROUP_KIND,
                    page_offset,
                    %error,
                    "Failed to read storage item, the log ends here"
                );
                return None;
            }
        };

        if !(storage_item.sequence_number == self.log_end.next_sequence_number
            && storage_item.previous_link == self.log_end.last_link)
        {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_offset,
                sequence_number = storage_item.sequence_number,
                "Storage item doesn't continue the log, the log ends here"
            );
            return None;
        }

        Some(storage_item)
    }

    /// Decode `storage_item` at `page_offset`, which continues the log, so failing to decode it is
    /// an error
    fn decode<Decoded>(
        storage_item: EncodedStorageItem,
        page_offset: u32,
    ) -> Result<Decoded, ClientDatabaseError>
    where
        Decoded: StorageItem,
    {
        let sequence_number = storage_item.sequence_number;

        storage_item
            .decode::<Decoded>()
            .map(|container| container.storage_item)
            .map_err(|error| {
                debug!(
                    page_group_kind = ?SI::PAGE_GROUP_KIND,
                    page_offset,
                    sequence_number,
                    %error,
                    "Failed to decode storage item"
                );

                ClientDatabaseError::InvalidLogEntry {
                    sequence_number,
                    page_offset,
                }
            })
    }
}
