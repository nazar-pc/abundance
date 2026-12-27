use crate::page_group::{PageGroupKind, StorageItemVariant};
use crate::storage_item::fields::{FieldsReader, FieldsWriter};
use crate::storage_item::{StorageItem, StorageItemError};
use ab_core_primitives::shard::ShardIndex;
use ab_io_type::trivial_type::TrivialType;
use rand::TryRng;
use rand::rngs::{SysError, SysRng};
use std::ops::Deref;

/// Unique identifier for a database
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct DatabaseId([u8; 32]);

impl Deref for DatabaseId {
    type Target = [u8; 32];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[u8]> for DatabaseId {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl DatabaseId {
    #[inline(always)]
    pub(crate) const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

/// Parameters that define the database, set by formatting
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) struct DatabaseParameters {
    pub(crate) database_id: DatabaseId,
    pub(crate) database_version: u8,
    /// Page group size in pages
    pub(crate) page_group_size: u32,
}

/// Indices of the page groups both logs of a shard start in
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) struct LogStarts {
    pub(crate) permanent: u32,
    /// `0` for a permanent page group header
    pub(crate) temporary: u32,
}

/// The first storage item of every page group.
///
/// It records the shard whose log the page group is on and the global header index of the header.
/// It also records the page group the permanent log of the shard starts in (see
/// [`ClientDatabase::open()`]).
///
/// A temporary page group header records more: the page group the temporary log starts in, the
/// base block at the time it is written and the pages of orphaned blocks in the previous temporary
/// page group of the log.
///
/// [`ClientDatabase::open()`]: crate::ClientDatabase::open()
#[derive(Debug, Copy, Clone, Eq, PartialEq, TrivialType)]
#[repr(C)]
pub(crate) struct StorageItemPageGroupHeader {
    /// Database ID.
    ///
    /// Must be the same for all pages in a database.
    pub(crate) database_id: DatabaseId,
    /// Database version
    pub(crate) database_version: u8,
    /// The kind of page group
    pub(crate) page_group_kind: PageGroupKind,
    // Padding for data alignment
    pub(crate) padding: [u8; 2],
    /// The number of pages in a page group
    pub(crate) page_group_size: u32,
    /// Shard whose log the page group is on
    pub(crate) shard_index: ShardIndex,
    // Padding for data alignment
    pub(crate) padding2: [u8; 4],
    /// Position among the page group headers of all shards.
    ///
    /// Each page group header gets the next one, whatever its shard.
    pub(crate) global_header_index: u64,
    /// Random value, so that a header never repeats even when everything else in it does.
    ///
    /// Storage items left in a reused page group then link to a header that is not in front of
    /// them anymore.
    pub(crate) nonce: [u8; 16],
    /// Index of the page group the permanent log of the shard starts in
    pub(crate) permanent_log_start: u32,
    /// Index of the page group the temporary log of the shard starts in, `0` in a permanent page
    /// group header
    pub(crate) temporary_log_start: u32,
    /// Page offset of the base block, [`Self::NO_BASE_PAGE_OFFSET`] without one
    base_page_offset: u32,
    /// The number of pages of orphaned blocks in the previous temporary page group of the log, `0`
    /// without one (see the block lifecycle in [`ClientDatabaseOptions`])
    ///
    /// [`ClientDatabaseOptions`]: crate::ClientDatabaseOptions
    pub(crate) previous_page_group_orphaned_pages: u32,
}

impl StorageItem for StorageItemPageGroupHeader {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<u8, Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(self)?;

        Ok(u8::from(StorageItemVariant::PageGroupHeader))
    }

    #[inline(always)]
    fn read_fields(variant: u8, reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        match StorageItemVariant::try_from(variant)? {
            StorageItemVariant::PageGroupHeader => reader.read_trivial().copied(),
            _ => Err(StorageItemError::UnknownStorageItemVariant(variant)),
        }
    }
}

impl StorageItemPageGroupHeader {
    /// No storage item starts at this page offset, since a storage backend has at most `u32::MAX`
    /// pages
    const NO_BASE_PAGE_OFFSET: u32 = u32::MAX;

    /// Create a header of a page group of `page_group_kind` on a log of `shard_index` with
    /// `global_header_index` and a new random nonce. It records `log_starts`, the base block at
    /// `maybe_base_page_offset` and `previous_page_group_orphaned_pages`.
    pub(crate) fn new(
        database_parameters: DatabaseParameters,
        page_group_kind: PageGroupKind,
        shard_index: ShardIndex,
        global_header_index: u64,
        log_starts: LogStarts,
        maybe_base_page_offset: Option<u32>,
        previous_page_group_orphaned_pages: u32,
    ) -> Result<Self, SysError> {
        let DatabaseParameters {
            database_id,
            database_version,
            page_group_size,
        } = database_parameters;
        let mut nonce = [0; _];
        SysRng.try_fill_bytes(&mut nonce)?;

        Ok(Self {
            database_id,
            database_version,
            page_group_kind,
            padding: [0; _],
            page_group_size,
            shard_index,
            padding2: [0; _],
            global_header_index,
            nonce,
            permanent_log_start: log_starts.permanent,
            temporary_log_start: log_starts.temporary,
            base_page_offset: maybe_base_page_offset.unwrap_or(Self::NO_BASE_PAGE_OFFSET),
            previous_page_group_orphaned_pages,
        })
    }

    /// Parameters of the database this header belongs to
    pub(crate) fn database_parameters(&self) -> DatabaseParameters {
        DatabaseParameters {
            database_id: self.database_id,
            database_version: self.database_version,
            page_group_size: self.page_group_size,
        }
    }

    /// Page offset of the base block, `None` without one
    pub(crate) fn base_page_offset(&self) -> Option<u32> {
        (self.base_page_offset != Self::NO_BASE_PAGE_OFFSET).then_some(self.base_page_offset)
    }

    /// Whether this is the header of a page group in the database with `database_parameters`, of
    /// `page_group_kind` and on a log of `shard_index`
    pub(crate) fn is_of(
        &self,
        database_parameters: DatabaseParameters,
        page_group_kind: PageGroupKind,
        shard_index: ShardIndex,
    ) -> bool {
        self.database_parameters() == database_parameters
            && self.page_group_kind == page_group_kind
            && self.shard_index == shard_index
    }
}
