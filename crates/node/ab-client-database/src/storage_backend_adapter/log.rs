use crate::ClientDatabaseError;
use crate::page_group::next_page_group::StorageItemNextPageGroup;
use crate::page_group::page_group_header::{DatabaseParameters, StorageItemPageGroupHeader};
use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::temporary::StorageItemTemporary;
use crate::storage_backend::{ClientDatabaseStorageBackend, OwnedPages, SharedPages};
use crate::storage_backend_adapter::storage_item::{
    EncodedStorageItem, StorageItem, StorageItemContainer, StorageItemLink, UniqueStorageItem,
};
use crate::storage_backend_adapter::{
    DATABASE_VERSION, PageGroupKind, StorageItemHandlerArg, check_page_group_size,
};
use std::marker::PhantomData;
use std::mem;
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

/// Read `num_pages` pages at `offset` into `buffer`, replacing its contents
async fn read_pages<StorageBackend>(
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

/// Header of the first page group in `first_page` with the link to it and the number of its pages,
/// `None` if the storage backend is not formatted
pub(super) fn first_page_group_header(
    first_page: &SharedPages,
) -> Option<(StorageItemPageGroupHeader, StorageItemLink, u32)> {
    let storage_item = EncodedStorageItem::read_from_pages(first_page).ok()?;
    if !(storage_item.sequence_number == 0 && storage_item.previous_link == StorageItemLink::NONE) {
        return None;
    }

    let link = storage_item.link;
    let num_pages = storage_item.num_pages;
    if let StorageItemContainer {
        sequence_number: _,
        storage_item: StorageItemPermanent::PageGroupHeader(page_group_header),
    } = storage_item.decode().ok()?
    {
        Some((page_group_header, link, num_pages))
    } else {
        None
    }
}

/// Storage item of a single page at `page_offset`, `None` if there is no valid one there, reading
/// into `buffer`
pub(super) async fn read_storage_item_at<StorageBackend, SI>(
    storage_backend: &StorageBackend,
    buffer: &mut OwnedPages,
    page_offset: u32,
) -> Result<Option<StorageItemContainer<SI>>, ClientDatabaseError>
where
    StorageBackend: ClientDatabaseStorageBackend,
    SI: StorageItem,
{
    let page = read_pages(storage_backend, mem::take(buffer), 1, page_offset)
        .await?
        .into_shared();
    let maybe_container = EncodedStorageItem::read_from_pages(&page)
        .ok()
        .and_then(|encoded| encoded.decode().ok());
    *buffer = page.try_into_owned().unwrap_or_default();

    Ok(maybe_container)
}

/// Reads the log of a page group kind from its first page group, one page group at a time.
///
/// A storage item is accepted if it is complete, has the next sequence number and links to the
/// last accepted storage item, the log ends at the first one that isn't. Nothing is decoded before
/// it is accepted. Next page group entries are followed to the page group they name. That page
/// group enters the log only if its page group header is accepted and has the parameters of the
/// database and the page group kind of the log, otherwise the log ends in front of the next page
/// group entry.
#[derive(Debug)]
pub(super) struct LogStream<'a, StorageBackend, SI> {
    storage_backend: &'a StorageBackend,
    database_parameters: DatabaseParameters,
    num_page_groups: u32,
    /// Where the log continues after the last accepted storage item
    log_end: LogEnd,
    /// [`Self::log_end`] before the last call of [`Self::next()`], see
    /// [`Self::end_before_last_entry()`]
    log_end_before_last_entry: LogEnd,
    /// Pages of the page group of [`LogEnd::page_group_index`], `None` once the log ended
    maybe_pages: Option<SharedPages>,
    /// Indices of page groups of the log
    page_group_indices: Vec<u32>,
    storage_item: PhantomData<SI>,
}

impl<'a, StorageBackend> LogStream<'a, StorageBackend, StorageItemPermanent>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Check the header of the first page, which defines the database, then read the first page
    /// group
    pub(super) async fn new(
        storage_backend: &'a StorageBackend,
    ) -> Result<Self, ClientDatabaseError> {
        let first_page = read_pages(storage_backend, OwnedPages::EMPTY, 1, 0)
            .await?
            .into_shared();
        let (page_group_header, link, num_pages) =
            first_page_group_header(&first_page).ok_or(ClientDatabaseError::Unformatted)?;

        let database_parameters = page_group_header.database_parameters();
        if database_parameters.database_version != DATABASE_VERSION {
            return Err(ClientDatabaseError::UnsupportedDatabaseVersion {
                database_version: database_parameters.database_version,
            });
        }
        check_page_group_size(
            database_parameters.page_group_size,
            storage_backend.num_pages(),
        )
        .map_err(|error| ClientDatabaseError::InvalidPageGroupSize { error })?;
        if page_group_header.page_group_kind != PageGroupKind::Permanent {
            return Err(ClientDatabaseError::NonPermanentFirstPageGroup);
        }

        let mut log_stream = Self::new_unread(storage_backend, database_parameters);
        log_stream.log_end.next_sequence_number = 1;
        log_stream.log_end.last_link = link;
        log_stream.log_end.inner_next_page_offset = num_pages;
        log_stream.maybe_pages = Some(
            read_pages(
                storage_backend,
                first_page.try_into_owned().unwrap_or_default(),
                database_parameters.page_group_size,
                0,
            )
            .await?
            .into_shared(),
        );

        Ok(log_stream)
    }
}

impl<'a, StorageBackend> LogStream<'a, StorageBackend, StorageItemTemporary>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Read the first temporary page group of the database of `permanent_log_stream`
    pub(super) async fn new(
        permanent_log_stream: &LogStream<'a, StorageBackend, StorageItemPermanent>,
    ) -> Result<Self, ClientDatabaseError> {
        let mut log_stream = Self::new_unread(
            permanent_log_stream.storage_backend,
            permanent_log_stream.database_parameters,
        );
        // A storage backend with a single page group doesn't have the first temporary page group
        if log_stream.log_end.page_group_index < log_stream.num_page_groups {
            log_stream.maybe_pages = log_stream.read_page_group(OwnedPages::EMPTY).await?;
        }

        Ok(log_stream)
    }
}

impl<'a, StorageBackend, SI> LogStream<'a, StorageBackend, SI>
where
    StorageBackend: ClientDatabaseStorageBackend,
    SI: UniqueStorageItem,
{
    /// Create a stream of the log that starts in the first page group of its kind, without reading
    /// anything yet
    fn new_unread(
        storage_backend: &'a StorageBackend,
        database_parameters: DatabaseParameters,
    ) -> Self {
        let page_group_index = SI::PAGE_GROUP_KIND.first_page_group_index();
        let log_end = LogEnd {
            next_sequence_number: 0,
            last_link: StorageItemLink::NONE,
            page_group_index,
            inner_next_page_offset: 0,
        };

        Self {
            storage_backend,
            database_parameters,
            num_page_groups: storage_backend.num_pages() / database_parameters.page_group_size,
            log_end,
            log_end_before_last_entry: log_end,
            maybe_pages: None,
            page_group_indices: vec![page_group_index],
            storage_item: PhantomData,
        }
    }

    /// Parameters of the database the log belongs to
    pub(super) fn database_parameters(&self) -> DatabaseParameters {
        self.database_parameters
    }

    /// End of the log and indices of its page groups, including the one the end is in
    pub(super) fn finish(self) -> (LogEnd, Vec<u32>) {
        (self.log_end, self.page_group_indices)
    }

    /// End the log where it ended before the last call of [`Self::next()`]
    pub(super) fn end_before_last_entry(&mut self) {
        self.log_end = self.log_end_before_last_entry;
        let num_log_page_groups = self
            .page_group_indices
            .iter()
            .rposition(|&page_group_index| page_group_index == self.log_end.page_group_index)
            .expect("Page group of the log end is one of the page groups of the log; qed")
            + 1;
        self.page_group_indices.truncate(num_log_page_groups);
        self.maybe_pages = None;
    }

    /// Read the next storage item and return it with the link to it, `None` once the log ends
    pub(super) async fn next(
        &mut self,
    ) -> Result<Option<(StorageItemHandlerArg<SI>, StorageItemLink)>, ClientDatabaseError> {
        let page_group_size = self.database_parameters.page_group_size;
        self.log_end_before_last_entry = self.log_end;

        loop {
            let Some(pages) = self.maybe_pages.take() else {
                return Ok(None);
            };

            let sequence_number = self.log_end.next_sequence_number;
            let inner_page_offset = self.log_end.inner_next_page_offset;
            let page_offset = self.log_end.page_group_index * page_group_size + inner_page_offset;
            let Some((storage_item, link, num_pages)) =
                self.read_storage_item(&pages, inner_page_offset)?
            else {
                return Ok(None);
            };

            let log_end_in_front = self.log_end;
            self.log_end.next_sequence_number += 1;
            self.log_end.last_link = link;

            if let Some(&StorageItemNextPageGroup { page_group_index }) =
                storage_item.as_next_page_group()
            {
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

            // A header only starts a page group, and the last page of a page group is left for a
            // next page group entry
            if storage_item.as_page_group_header().is_some()
                || inner_page_offset + num_pages >= page_group_size
            {
                return Err(ClientDatabaseError::InvalidLogEntry {
                    sequence_number,
                    page_offset,
                });
            }
            self.log_end.inner_next_page_offset += num_pages;
            self.maybe_pages = Some(pages);

            return Ok(Some((
                StorageItemHandlerArg {
                    storage_item,
                    page_offset,
                    num_pages,
                },
                link,
            )));
        }
    }

    /// Read the page group of [`LogEnd::page_group_index`] into `buffer` and accept its header.
    ///
    /// Returns `None` if the header is not accepted, which ends the log.
    async fn read_page_group(
        &mut self,
        buffer: OwnedPages,
    ) -> Result<Option<SharedPages>, ClientDatabaseError> {
        let page_group_size = self.database_parameters.page_group_size;
        let page_offset = self.log_end.page_group_index * page_group_size;
        let pages = read_pages(self.storage_backend, buffer, page_group_size, page_offset)
            .await?
            .into_shared();

        let sequence_number = self.log_end.next_sequence_number;
        let Some((storage_item, link, num_pages)) = self.read_storage_item(&pages, 0)? else {
            return Ok(None);
        };
        let Some(page_group_header) = storage_item.as_page_group_header() else {
            return Err(ClientDatabaseError::InvalidLogEntry {
                sequence_number,
                page_offset,
            });
        };
        if !(page_group_header.database_parameters() == self.database_parameters
            && page_group_header.page_group_kind == SI::PAGE_GROUP_KIND)
        {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_group_index = self.log_end.page_group_index,
                "Page group header belongs to another database or page group kind, the log ends \
                here"
            );
            return Ok(None);
        }

        self.log_end.next_sequence_number += 1;
        self.log_end.last_link = link;
        self.log_end.inner_next_page_offset = num_pages;

        Ok(Some(pages))
    }

    /// Read the storage item at `inner_page_offset` of `pages` of the page group of
    /// [`LogEnd::page_group_index`] and decode it if it continues the log.
    ///
    /// Returns the storage item, the link to it and the number of its pages, or `None` if it
    /// doesn't continue the log.
    fn read_storage_item(
        &self,
        pages: &SharedPages,
        inner_page_offset: u32,
    ) -> Result<Option<(SI, StorageItemLink, u32)>, ClientDatabaseError> {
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
                return Ok(None);
            }
        };

        let sequence_number = storage_item.sequence_number;
        if !(sequence_number == self.log_end.next_sequence_number
            && storage_item.previous_link == self.log_end.last_link)
        {
            debug!(
                page_group_kind = ?SI::PAGE_GROUP_KIND,
                page_offset,
                sequence_number,
                "Storage item doesn't continue the log, the log ends here"
            );
            return Ok(None);
        }

        let link = storage_item.link;
        let num_pages = storage_item.num_pages;
        let storage_item = storage_item
            .decode::<SI>()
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
            })?
            .storage_item;

        Ok(Some((storage_item, link, num_pages)))
    }
}
