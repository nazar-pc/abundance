pub(crate) mod page_group_header;
pub(crate) mod storage_item;
#[cfg(test)]
mod tests;

use crate::page_group::permanent::StorageItemPermanent;
use crate::page_group::permanent::chain_parameters::StorageItemPermanentChainParameters;
use crate::page_group::temporary::StorageItemTemporary;
use crate::storage_backend::{
    ClientDatabaseStorageBackend, OwnedPages, SharedPages, StorageBackendError,
};
use crate::storage_backend_adapter::storage_item::{
    EncodedStorageItem, SessionValue, StorageItem, StorageItemContainer, StorageItemError,
    StorageItemLayout, StorageItemLink, UniqueStorageItem,
};
use crate::{
    ClientDatabaseError, ClientDatabaseFormatError, ClientDatabaseFormatOptions, DatabaseId,
    PageGroupSizeError,
};
use ab_aligned_buffer::AllocationError;
use ab_io_type::trivial_type::TrivialType;
use enum_map::{EnumMap, enum_map};
use futures::FutureExt;
use futures::channel::oneshot;
use page_group_header::StorageItemPageGroupHeader;
use rand::TryRng;
use rand::rngs::SysRng;
use std::collections::VecDeque;
use std::task::Poll;
use std::{future, io, iter, mem};
use tracing::{Instrument, debug, info_span};

#[derive(Debug, Copy, Clone, TrivialType, enum_map::Enum)]
#[repr(u8)]
pub(crate) enum PageGroupKind {
    /// These pages are stored permanently and are never removed.
    ///
    /// The first storage item after the header of the first page group holds the chain parameters
    /// of the database, which the log of temporary storage items starts from.
    Permanent = 0,
    /// These pages are temporary and are freed over time as blocks become buried deeper in
    /// blockchain history
    Temporary = 1,
}

#[derive(Debug)]
struct PageGroup {
    /// Sequence number of the first storage item in this page group
    first_sequence_number: u64,
    /// Next page offset within the page group
    inner_next_page_offset: u32,
    /// Offset of the first page of this page group in the storage backend
    first_page_offset: u32,
}

/// Page group found by the scan of page group headers in [`StorageBackendAdapter::open()`]
#[derive(Debug)]
struct ScannedPageGroup {
    /// Page group with the page group header as its only storage item
    page_group: PageGroup,
    /// Link of the page group header to the last storage item of the previous page group of the
    /// same kind
    previous_link: StorageItemLink,
    /// Link to the page group header
    link: StorageItemLink,
}

impl ScannedPageGroup {
    /// Read the page group header at the start of `pages`, which are at `first_page_offset`
    fn read(
        pages: &SharedPages,
        first_page_offset: u32,
    ) -> Result<(Self, StorageItemPageGroupHeader), StorageItemError> {
        let storage_item = EncodedStorageItem::read_from_pages(pages)?;
        let previous_link = storage_item.previous_link;
        let link = storage_item.link;
        let num_pages = storage_item.num_pages;
        let container = storage_item.decode::<StorageItemPageGroupHeader>()?;

        let scanned_page_group = Self {
            page_group: PageGroup {
                first_sequence_number: container.sequence_number,
                inner_next_page_offset: num_pages,
                first_page_offset,
            },
            previous_link,
            link,
        };

        Ok((scanned_page_group, container.storage_item))
    }
}

#[derive(Debug)]
struct PageGroups {
    /// Next sequence number to use
    next_sequence_number: u64,
    /// Link to the last storage item, which the next storage item links to
    last_link: StorageItemLink,
    /// A list of page groups.
    ///
    /// The front page group is the active one, meaning it is being appended to, the back page
    /// group is the oldest one.
    ///
    /// Old page groups are freed from back to front without gaps.
    list: VecDeque<PageGroup>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct WriteLocation {
    pub(crate) page_offset: u32,
    pub(crate) num_pages: u32,
}

#[derive(Debug)]
enum WriteBufferEntry {
    /// Buffer that can be reused for the next write
    Free(OwnedPages),
    /// Write was submitted to the storage backend, but its result was not observed yet.
    ///
    /// Reads of the storage item are served from memory since the write may not have reached the
    /// storage backend yet.
    ///
    /// An entry stays occupied after its write failed or was aborted, since no further writes are
    /// allowed and its pages may not be in the storage backend.
    Occupied {
        /// Location of the storage item
        location: WriteLocation,
        /// Pages of the storage item
        item_pages: SharedPages,
        receiver: oneshot::Receiver<(Result<(), StorageBackendError>, SharedPages)>,
    },
}

#[derive(Debug)]
pub(crate) struct StorageItemHandlerArg<SI> {
    pub(crate) storage_item: SI,
    pub(crate) page_offset: u32,
    pub(crate) num_pages: u32,
}

/// Storage item handlers are called on every storage item, storage items are read in the same order
/// they are defined in this data structure.
///
/// Within each kind, storage items are read in the order of the log, which is the order they were
/// written in.
#[derive(Debug)]
pub(crate) struct StorageItemHandlers<P, T> {
    /// Handler for storage items in permanent storage groups
    pub(crate) permanent: P,
    /// Handler for storage items in temporary storage groups
    pub(crate) temporary: T,
}

#[derive(Debug)]
pub(crate) struct StorageBackendAdapter<StorageBackend> {
    database_id: DatabaseId,
    database_version: u8,
    /// Page group size in pages
    page_group_size: u32,
    storage_backend: StorageBackend,
    /// Entries are reused in the order they were occupied, from front to back, see
    /// [`Self::take_write_buffer_entry()`]
    write_buffer: VecDeque<WriteBufferEntry>,
    page_groups: EnumMap<PageGroupKind, PageGroups>,
    /// Offsets of the first pages that correspond to free page groups.
    ///
    /// Newly freed pages are added to the back, the oldest freed pages are pulled from the front.
    /// [`Self::open()`] puts them in page offset order, so page groups are reused from the start
    /// of the storage backend.
    free_page_groups: VecDeque<u32>,
    /// Session value of storage items written after [`Self::open()`]
    session_value: SessionValue,
    had_write_failure: bool,
}

impl<StorageBackend> StorageBackendAdapter<StorageBackend>
where
    StorageBackend: ClientDatabaseStorageBackend,
{
    /// Current database version
    const VERSION: u8 = 0;

    pub(crate) async fn open<SIHP, SIHT>(
        write_buffer_size: usize,
        mut storage_item_handlers: StorageItemHandlers<SIHP, SIHT>,
        storage_backend: StorageBackend,
    ) -> Result<Self, ClientDatabaseError>
    where
        SIHP: FnMut(StorageItemHandlerArg<StorageItemPermanent>) -> Result<(), ClientDatabaseError>,
        SIHT: FnMut(StorageItemHandlerArg<StorageItemTemporary>) -> Result<(), ClientDatabaseError>,
    {
        let database_id;
        let database_version;
        let page_group_size;
        let num_page_groups;

        let mut scanned_page_groups = enum_map! {
            _ => Vec::new(),
        };
        let mut free_page_groups = VecDeque::new();
        // A single buffer is used for all reads below, it grows as needed
        let mut buffer = OwnedPages::EMPTY;

        // Check the first page group. This could have been done in the loop below, but that makes
        // the code even more ugly than this copy-paste.
        {
            let pages = Self::read_pages(&storage_backend, buffer, 1, 0)
                .await?
                .into_shared();
            let maybe_scanned_page_group = ScannedPageGroup::read(&pages, 0);
            buffer = Self::reclaim_buffer(pages);

            let (scanned_page_group, page_group_header) = match maybe_scanned_page_group {
                Ok(result) => result,
                Err(_error) => {
                    // Page group header fit the first page, so any deciding error indicates it is
                    // not a valid page group header
                    return Err(ClientDatabaseError::Unformatted);
                }
            };

            if page_group_header.database_version != Self::VERSION {
                return Err(ClientDatabaseError::UnsupportedDatabaseVersion {
                    database_version: page_group_header.database_version,
                });
            }
            database_id = page_group_header.database_id;
            database_version = page_group_header.database_version;
            page_group_size = page_group_header.page_group_size;
            let num_pages = storage_backend.num_pages();
            Self::check_page_group_size(page_group_size, num_pages)
                .map_err(|error| ClientDatabaseError::InvalidPageGroupSize { error })?;
            num_page_groups = num_pages / page_group_size;

            match page_group_header.page_group_kind {
                PageGroupKind::Permanent => {
                    scanned_page_groups[PageGroupKind::Permanent].push(scanned_page_group);
                }
                PageGroupKind::Temporary => {
                    return Err(ClientDatabaseError::NonPermanentFirstPageGroup);
                }
            }
        }

        // Quick scan through the rest of page groups
        for page_group_index in 1..num_page_groups {
            let first_page_offset = page_group_index * page_group_size;
            let pages = Self::read_pages(&storage_backend, buffer, 1, first_page_offset)
                .await?
                .into_shared();
            let maybe_scanned_page_group = ScannedPageGroup::read(&pages, first_page_offset);
            buffer = Self::reclaim_buffer(pages);

            let (scanned_page_group, page_group_header) = match maybe_scanned_page_group {
                Ok(result) => result,
                Err(_error) => {
                    free_page_groups.push_back(first_page_offset);
                    continue;
                }
            };

            if !(page_group_header.database_id == database_id
                && page_group_header.database_version == database_version
                && page_group_header.page_group_size == page_group_size)
            {
                free_page_groups.push_back(first_page_offset);
                continue;
            }

            scanned_page_groups[page_group_header.page_group_kind].push(scanned_page_group);
        }

        // Sort page groups into the order of first sequence numbers, which is the order the log
        // goes through them in
        for scanned_page_groups in scanned_page_groups.values_mut() {
            scanned_page_groups.sort_by_key(|scanned_page_group| {
                scanned_page_group.page_group.first_sequence_number
            });
        }

        // TODO: Once temporary page groups are freed, their log starts with the oldest page group
        //  that is left, whose page group header links to a freed page group rather than to the
        //  chain parameters, and where the log starts has to be recorded
        let mut page_groups = enum_map! {
            _ => PageGroups {
                next_sequence_number: 0,
                last_link: StorageItemLink::NONE,
                list: VecDeque::new(),
            },
        };

        // Read all permanent storage groups
        let mut maybe_chain_parameters_link = None;
        buffer = StorageBackendAdapter::read_page_groups::<StorageItemPermanent, _>(
            &mut page_groups[PageGroupKind::Permanent],
            mem::take(&mut scanned_page_groups[PageGroupKind::Permanent]),
            page_group_size,
            &storage_backend,
            &mut free_page_groups,
            buffer,
            |arg, link| {
                match arg.storage_item {
                    StorageItemPermanent::ChainParameters(_) => {
                        maybe_chain_parameters_link.replace(link);
                    }
                }

                (storage_item_handlers.permanent)(arg)
            },
        )
        .instrument(info_span!("", page_group_kind = ?PageGroupKind::Permanent))
        .await?;

        if let Some(chain_parameters_link) = maybe_chain_parameters_link {
            // Temporary storage items are only written after the chain parameters, which their log
            // starts from. So the ones written after chain parameters that were lost don't continue
            // the log once the chain parameters are written again.
            page_groups[PageGroupKind::Temporary].last_link = chain_parameters_link;

            // Read all temporary storage groups
            let _: OwnedPages = StorageBackendAdapter::read_page_groups(
                &mut page_groups[PageGroupKind::Temporary],
                mem::take(&mut scanned_page_groups[PageGroupKind::Temporary]),
                page_group_size,
                &storage_backend,
                &mut free_page_groups,
                buffer,
                |arg, _link| (storage_item_handlers.temporary)(arg),
            )
            .instrument(info_span!("", page_group_kind = ?PageGroupKind::Temporary))
            .await?;
        } else {
            // A database without chain parameters is empty, whatever temporary page groups it has
            free_page_groups.extend(
                scanned_page_groups[PageGroupKind::Temporary]
                    .iter()
                    .map(|scanned_page_group| scanned_page_group.page_group.first_page_offset),
            );
        }

        free_page_groups.make_contiguous().sort_unstable();

        let session_value = SessionValue::random()
            .map_err(|error| ClientDatabaseError::FailedToGenerateSessionValue { error })?;

        Ok(Self {
            database_id,
            database_version,
            page_group_size,
            storage_backend,
            write_buffer: iter::repeat_with(|| WriteBufferEntry::Free(OwnedPages::EMPTY))
                .take(write_buffer_size)
                .collect(),
            page_groups,
            free_page_groups,
            session_value,
            had_write_failure: false,
        })
    }

    /// Check that a page group of `page_group_size` pages has space for a storage item after the
    /// page group header and fits into a storage backend of `num_pages` pages.
    ///
    /// A whole page group must also fit into a buffer, which is necessary for writing the page
    /// group header together with the largest storage item.
    #[cfg_attr(
        target_pointer_width = "64",
        expect(
            clippy::absurd_extreme_comparisons,
            reason = "Max capacity is only lower than `u32::MAX` on 32-bit platforms"
        )
    )]
    fn check_page_group_size(
        page_group_size: u32,
        num_pages: u32,
    ) -> Result<(), PageGroupSizeError> {
        // TODO: Check that the largest storage item fits into a page group and that the storage
        //  backend fits the upper bound of the database size, once both follow from chain
        //  parameters
        if page_group_size < 2 {
            return Err(PageGroupSizeError::TooSmall { page_group_size });
        }
        if page_group_size > num_pages {
            return Err(PageGroupSizeError::TooLarge {
                page_group_size,
                num_pages,
            });
        }
        if page_group_size
            .checked_mul(OwnedPages::ALIGN)
            .is_none_or(|capacity| capacity > OwnedPages::MAX_CAPACITY)
        {
            return Err(PageGroupSizeError::ExceedsBufferCapacity { page_group_size });
        }

        Ok(())
    }

    pub(crate) async fn format(
        storage_backend: &StorageBackend,
        options: ClientDatabaseFormatOptions,
    ) -> Result<(), ClientDatabaseFormatError> {
        let page_group_size = options.page_group_size.get();
        Self::check_page_group_size(page_group_size, storage_backend.num_pages())
            .map_err(|error| ClientDatabaseFormatError::InvalidPageGroupSize { error })?;

        let mut buffer = OwnedPages::EMPTY;

        if !options.force {
            let (result, read_buffer) = storage_backend
                .read(buffer, 1, 0)
                .await
                .map_err(|_error| ClientDatabaseFormatError::ReadRequestCancelled)?;
            result.map_err(|error| ClientDatabaseFormatError::ReadError {
                error: error.into(),
            })?;
            let pages = read_buffer.into_shared();

            if StorageItemContainer::<StorageItemPageGroupHeader>::read_from_pages(&pages).is_ok() {
                return Err(ClientDatabaseFormatError::AlreadyFormatted);
            }

            buffer = Self::reclaim_buffer(pages);
        }

        let container = StorageItemContainer {
            sequence_number: 0,
            storage_item: StorageItemPageGroupHeader::new(
                DatabaseId::new({
                    let mut id = [0; 32];
                    SysRng.try_fill_bytes(&mut id)?;
                    id
                }),
                Self::VERSION,
                PageGroupKind::Permanent,
                page_group_size,
            )?,
        };
        // Page group header always takes a single page, just like when it is written in front of
        // another storage item
        let layout = container.layout().map_err(io::Error::other)?;
        Self::write_pages_to_buffer(
            &container,
            layout,
            None,
            StorageItemLink::NONE,
            SessionValue::random().map_err(|error| {
                ClientDatabaseFormatError::FailedToGenerateSessionValue { error }
            })?,
            &mut buffer,
            0,
        )?;

        let (result, _buffer) = storage_backend
            .write(buffer.into_shared(), 0)
            .await
            .map_err(|_cancelled| ClientDatabaseFormatError::WriteRequestCancelled)?;
        result.map_err(io::Error::from)?;

        Ok(())
    }

    /// Read `num_pages` pages at `offset` into `buffer`, replacing its contents
    async fn read_pages(
        storage_backend: &StorageBackend,
        buffer: OwnedPages,
        num_pages: u32,
        offset: u32,
    ) -> Result<OwnedPages, ClientDatabaseError> {
        let (result, buffer) = storage_backend
            .read(buffer, num_pages, offset)
            .await
            .map_err(|_error| ClientDatabaseError::ReadRequestCancelled)?;
        result.map_err(|error| ClientDatabaseError::ReadError {
            error: error.into(),
        })?;

        Ok(buffer)
    }

    /// Reclaim the buffer of `pages` for further reads.
    ///
    /// Storage items are not supposed to keep references to the pages they were read from beyond
    /// the storage item handler, but if they do, the next read allocates a new buffer.
    fn reclaim_buffer(pages: SharedPages) -> OwnedPages {
        pages.try_into_owned().unwrap_or_else(|_pages| {
            debug!("Pages are still referenced, the next read allocates a new buffer");

            OwnedPages::EMPTY
        })
    }

    /// Follow the log of a page group kind that starts in `target_page_groups` through
    /// `scanned_page_groups`, which are sorted by first sequence number, and call the storage item
    /// handler for every storage item except page group headers, with the link to it.
    ///
    /// The log ends at the first storage item that is broken, doesn't have the next sequence number
    /// or doesn't link to the last storage item, unless that is the end of a page group and the
    /// page group whose header has the next sequence number and links to the last storage item
    /// follows. Page groups that don't continue the log, like the ones after its end, are added to
    /// `free_page_groups`.
    ///
    /// Of two page groups that both continue the log, the one with the lower page offset is chosen.
    async fn read_page_groups<SI, SIH>(
        target_page_groups: &mut PageGroups,
        scanned_page_groups: Vec<ScannedPageGroup>,
        page_group_size: u32,
        storage_backend: &StorageBackend,
        free_page_groups: &mut VecDeque<u32>,
        mut buffer: OwnedPages,
        mut storage_item_handler: SIH,
    ) -> Result<OwnedPages, ClientDatabaseError>
    where
        SI: StorageItem,
        SIH: FnMut(StorageItemHandlerArg<SI>, StorageItemLink) -> Result<(), ClientDatabaseError>,
    {
        for scanned_page_group in scanned_page_groups {
            if !(scanned_page_group.page_group.first_sequence_number
                == target_page_groups.next_sequence_number
                && scanned_page_group.previous_link == target_page_groups.last_link)
            {
                // Page groups that don't continue the log, like page groups left from before a
                // crash with the same first sequence number as the one in the log, are free, and
                // so are all page groups after the end of the log
                free_page_groups.push_back(scanned_page_group.page_group.first_page_offset);
                continue;
            }
            let ScannedPageGroup {
                mut page_group,
                previous_link: _,
                link,
            } = scanned_page_group;
            target_page_groups.next_sequence_number += 1;
            target_page_groups.last_link = link;

            buffer = Self::read_pages(
                storage_backend,
                buffer,
                // Substraction accounts for the page group header, which was already read
                page_group_size - page_group.inner_next_page_offset,
                page_group.first_page_offset + page_group.inner_next_page_offset,
            )
            .await?;

            let pages = buffer.into_shared();
            // Pages that were not read yet
            let mut remaining_pages = pages.clone();

            while !remaining_pages.is_empty() {
                let page_offset = page_group.first_page_offset + page_group.inner_next_page_offset;
                let storage_item = match EncodedStorageItem::read_from_pages(&remaining_pages) {
                    Ok(storage_item) => storage_item,
                    Err(error) => {
                        debug!(
                            page_offset,
                            %error,
                            "Failed to read storage item, the log ends here unless it continues in \
                            another page group"
                        );
                        break;
                    }
                };

                let sequence_number = storage_item.sequence_number;
                if !(sequence_number == target_page_groups.next_sequence_number
                    && storage_item.previous_link == target_page_groups.last_link)
                {
                    debug!(
                        page_offset,
                        sequence_number,
                        "Storage item doesn't continue the log, the log ends here unless it \
                        continues in another page group"
                    );
                    break;
                }

                let link = storage_item.link;
                let num_pages = storage_item.num_pages;
                let container = storage_item.decode::<SI>().map_err(|error| {
                    debug!(
                        page_offset,
                        sequence_number,
                        %error,
                        "Failed to decode storage item"
                    );

                    ClientDatabaseError::FailedToDecodeStorageItem {
                        sequence_number,
                        page_offset,
                    }
                })?;

                storage_item_handler(
                    StorageItemHandlerArg {
                        storage_item: container.storage_item,
                        page_offset,
                        num_pages,
                    },
                    link,
                )?;

                target_page_groups.next_sequence_number += 1;
                target_page_groups.last_link = link;
                remaining_pages = remaining_pages
                    .get_slice(num_pages * SharedPages::ALIGN..)
                    .and_then(|rest| rest.try_into_start_align().ok())
                    .expect(
                        "Storage item occupies whole pages among remaining pages, so the rest \
                        starts at a page boundary; qed",
                    );
                page_group.inner_next_page_offset += num_pages;
            }

            drop(remaining_pages);
            buffer = Self::reclaim_buffer(pages);
            target_page_groups.list.push_front(page_group);
        }

        Ok(buffer)
    }

    pub(super) async fn read_storage_item<SI>(
        &self,
        write_location: WriteLocation,
    ) -> io::Result<SI>
    where
        SI: UniqueStorageItem,
    {
        // The write may not have reached the storage backend yet
        if let Some(item_pages) = self.write_buffer.iter().find_map(|entry| {
            if let WriteBufferEntry::Occupied {
                location,
                item_pages,
                receiver: _,
            } = entry
                && *location == write_location
            {
                Some(item_pages)
            } else {
                None
            }
        }) {
            let (container, _num_pages) = StorageItemContainer::read_from_pages(item_pages)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

            return Ok(container.storage_item);
        }

        let WriteLocation {
            page_offset,
            num_pages,
        } = write_location;

        let (result, pages) = self
            .storage_backend
            .read(OwnedPages::EMPTY, num_pages, page_offset)
            .await
            .map_err(|_cancelled| {
                io::Error::new(
                    io::ErrorKind::Interrupted,
                    "Storage backend read was aborted",
                )
            })?;
        result?;

        let (container, _num_pages) =
            StorageItemContainer::read_from_pages(&pages.into_shared())
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        Ok(container.storage_item)
    }

    /// Write `chain_parameters` of the database that doesn't have them yet, which the log of
    /// temporary storage items starts from, so they must be written before temporary storage items
    pub(super) async fn write_chain_parameters(
        &mut self,
        chain_parameters: StorageItemPermanentChainParameters,
    ) -> io::Result<()> {
        self.write_storage_item(StorageItemPermanent::ChainParameters(chain_parameters))
            .await?;
        self.page_groups[PageGroupKind::Temporary].last_link =
            self.page_groups[PageGroupKind::Permanent].last_link;

        Ok(())
    }

    pub(super) async fn write_storage_item<SI>(
        &mut self,
        storage_item: SI,
    ) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
    {
        if self.had_write_failure {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Previous write operation failed, writes are not allowed until restart",
            ));
        }

        self.write_storage_item_inner(storage_item)
            .await
            .inspect_err(|_error| {
                self.had_write_failure = true;
            })
    }

    /// Write `storage_item` into the next free pages of its page group kind.
    ///
    /// Nothing that affects the log changes before a free write buffer entry is taken, the only
    /// await point before the write is submitted. So a future that is dropped while waiting for it
    /// leaves no gap in the log, which would end the log there and drop everything written after.
    async fn write_storage_item_inner<SI>(&mut self, storage_item: SI) -> io::Result<WriteLocation>
    where
        SI: UniqueStorageItem,
    {
        let page_group_kind = SI::PAGE_GROUP_KIND;
        let target_page_groups = &self.page_groups[page_group_kind];

        let sequence_number = target_page_groups.next_sequence_number;
        let previous_link = target_page_groups.last_link;

        let mut container = StorageItemContainer {
            sequence_number,
            storage_item,
        };

        let layout = container
            .layout()
            .map_err(|error| io::Error::new(io::ErrorKind::QuotaExceeded, error))?;
        let num_pages = layout.num_pages;
        // Ensure a storage item doesn't exceed page group size. `-1` accounts for the page group
        // header.
        if num_pages > (self.page_group_size - 1) {
            return Err(io::Error::new(
                io::ErrorKind::QuotaExceeded,
                format!(
                    "Storage item is too large: {num_pages} pages, max supported is {} pages",
                    self.page_group_size - 1
                ),
            ));
        }

        // Check if there is an active page group and whether it has enough free pages in it
        let maybe_page_group_header = if let Some(page_group) = target_page_groups.list.front()
            && let Some(remaining_pages_in_group) = self
                .page_group_size
                .checked_sub(page_group.inner_next_page_offset)
            && remaining_pages_in_group >= num_pages
        {
            None
        } else {
            // A new page group is needed
            if self.free_page_groups.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "No free pages available to write a new storage item",
                ));
            }

            // Adjust the sequence number since the previous value is reused by a new page group
            // header
            container.sequence_number += 1;

            Some(StorageItemContainer {
                sequence_number,
                storage_item: StorageItemPageGroupHeader::new(
                    self.database_id,
                    self.database_version,
                    page_group_kind,
                    self.page_group_size,
                )
                .map_err(io::Error::other)?,
            })
        };
        // Add a page that corresponds to the page group header
        let num_pages_to_write = num_pages + u32::from(maybe_page_group_header.is_some());

        // In case buffering is disabled, a buffer is allocated on demand below
        let maybe_buffer = if self.write_buffer.is_empty() {
            None
        } else {
            Some(self.take_write_buffer_entry().await?)
        };

        let target_page_groups = &mut self.page_groups[page_group_kind];
        let active_page_group = if maybe_page_group_header.is_some() {
            let first_page_offset = self
                .free_page_groups
                .pop_front()
                .expect("Checked above, waiting doesn't change page groups; qed");

            target_page_groups.list.push_front_mut(PageGroup {
                first_sequence_number: sequence_number,
                inner_next_page_offset: 0,
                first_page_offset,
            })
        } else {
            target_page_groups
                .list
                .front_mut()
                .expect("Checked above, waiting doesn't change page groups; qed")
        };
        let write_page_offset =
            active_page_group.first_page_offset + active_page_group.inner_next_page_offset;
        active_page_group.inner_next_page_offset += num_pages_to_write;
        target_page_groups.next_sequence_number = container.sequence_number + 1;

        // In case buffering is disabled, allocate a buffer on demand and wait for write to
        // finish
        let Some(mut buffer) = maybe_buffer else {
            let mut buffer = OwnedPages::EMPTY;

            let (page_offset, link) = Self::write_pages_to_buffer(
                &container,
                layout,
                maybe_page_group_header.as_ref(),
                previous_link,
                self.session_value,
                &mut buffer,
                write_page_offset,
            )?;
            self.page_groups[page_group_kind].last_link = link;

            let (result, _buffer) = self
                .storage_backend
                .write(buffer.into_shared(), write_page_offset)
                .await
                .map_err(|_cancelled| {
                    io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Storage backend write was aborted",
                    )
                })?;
            result?;

            return Ok(WriteLocation {
                page_offset,
                num_pages,
            });
        };

        let (page_offset, link) = match Self::write_pages_to_buffer(
            &container,
            layout,
            maybe_page_group_header.as_ref(),
            previous_link,
            self.session_value,
            &mut buffer,
            write_page_offset,
        ) {
            Ok(result) => result,
            Err(error) => {
                self.write_buffer.push_back(WriteBufferEntry::Free(buffer));
                return Err(error);
            }
        };
        self.page_groups[page_group_kind].last_link = link;

        let location = WriteLocation {
            page_offset,
            num_pages,
        };
        let buffer = buffer.into_shared();
        let item_pages = if maybe_page_group_header.is_some() {
            buffer
                .get_slice(SharedPages::ALIGN..)
                .and_then(|item_pages| item_pages.try_into_start_align().ok())
                .expect(
                    "Page group header page is in front of storage item pages, which start at a \
                    page boundary; qed",
                )
        } else {
            buffer.clone()
        };
        let receiver = self.storage_backend.write(buffer, write_page_offset);
        self.write_buffer.push_back(WriteBufferEntry::Occupied {
            location,
            item_pages,
            receiver,
        });

        Ok(location)
    }

    /// Wait for the first write buffer entry that is free or whose write finished, remove it and
    /// return its buffer.
    ///
    /// Entries in front of it are still in flight, so entries are reused in the order they were
    /// occupied, which bounds how long a finished write keeps its pages in memory.
    async fn take_write_buffer_entry(&mut self) -> io::Result<OwnedPages> {
        future::poll_fn(|cx| {
            for index in 0..self.write_buffer.len() {
                let written_buffer = match &mut self.write_buffer[index] {
                    WriteBufferEntry::Free(_buffer) => None,
                    WriteBufferEntry::Occupied {
                        location: _,
                        item_pages: _,
                        receiver,
                    } => match receiver.poll_unpin(cx) {
                        Poll::Ready(Ok((Ok(()), buffer))) => Some(buffer),
                        // Write failed, the entry stays occupied since its pages may not be in the
                        // storage backend
                        Poll::Ready(Ok((Err(error), _buffer))) => {
                            return Poll::Ready(Err(io::Error::from(error)));
                        }
                        Poll::Ready(Err(_cancelled)) => {
                            return Poll::Ready(Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "Storage backend write was aborted",
                            )));
                        }
                        Poll::Pending => {
                            continue;
                        }
                    },
                };

                // The entry is removed before the written buffer is reclaimed, since pages of the
                // storage item reference it. The buffer is reused unless it is still referenced
                // elsewhere (like by storage items that were read from it), in which case a new
                // one will be allocated.
                let buffer = match self.write_buffer.remove(index) {
                    Some(WriteBufferEntry::Free(buffer)) => buffer,
                    Some(WriteBufferEntry::Occupied {
                        location: _,
                        item_pages: _,
                        receiver: _,
                    })
                    | None => written_buffer
                        .and_then(|buffer| buffer.try_into_owned().ok())
                        .unwrap_or(OwnedPages::EMPTY),
                };
                return Poll::Ready(Ok(buffer));
            }

            Poll::Pending
        })
        .await
    }

    /// Write a storage item with `layout` with an optional page group header in front of it into
    /// `buffer`, replacing its contents.
    ///
    /// The first of them links to the storage item `previous_link` links to, both have
    /// `session_value`.
    ///
    /// Returns page offset at which an item is written based on `preliminary_page_offset` and the
    /// link to the storage item.
    #[inline(always)]
    fn write_pages_to_buffer<SI>(
        container: &StorageItemContainer<SI>,
        layout: StorageItemLayout,
        maybe_page_group_header: Option<&StorageItemContainer<StorageItemPageGroupHeader>>,
        previous_link: StorageItemLink,
        session_value: SessionValue,
        buffer: &mut OwnedPages,
        preliminary_page_offset: u32,
    ) -> io::Result<(u32, StorageItemLink)>
    where
        SI: StorageItem,
    {
        // Content is replaced, so nothing is copied if the buffer has to grow
        buffer.truncate(0);
        let num_pages_to_write = layout.num_pages + u32::from(maybe_page_group_header.is_some());
        num_pages_to_write
            .checked_mul(OwnedPages::ALIGN)
            .ok_or(AllocationError::CapacityOverflow)
            .and_then(|length| buffer.try_ensure_capacity(length))
            .map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;

        let (result, page_offset) = if let Some(page_group_header) = maybe_page_group_header {
            let page_group_header_layout = page_group_header.layout().map_err(io::Error::other)?;
            let result = page_group_header
                .write_to_pages(
                    page_group_header_layout,
                    previous_link,
                    session_value,
                    buffer,
                )
                .and_then(|page_group_header_link| {
                    container.write_to_pages(layout, page_group_header_link, session_value, buffer)
                });

            // +1 because the page header was written in front of the storage item
            (result, preliminary_page_offset + 1)
        } else {
            (
                container.write_to_pages(layout, previous_link, session_value, buffer),
                preliminary_page_offset,
            )
        };
        let link = result.map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;

        Ok((page_offset, link))
    }
}
