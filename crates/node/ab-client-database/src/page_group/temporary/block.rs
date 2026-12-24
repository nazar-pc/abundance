use crate::storage_item::fields::{
    CountingFieldsWriter, FieldsReader, FieldsWriter, StorageItemFields, table_size,
};
use crate::storage_item::{StorageItemError, StorageItemPrefix};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_aligned_buffer::alignment::{Align16, Alignment};
use ab_client_api::ContractSlotState;
use ab_core_primitives::address::Address;
use ab_core_primitives::block::BlockNumber;
use ab_core_primitives::segments::SegmentRoot;
use ab_core_primitives::trees::BlockMerkleMountainRange;
use ab_io_type::trivial_type::TrivialType;
use ab_merkle_tree::mmr::MerkleMountainRangeBytes;
use triomphe::Arc;

#[derive(Debug, Copy, Clone, TrivialType)]
#[repr(C)]
struct SystemContractStatePrefix {
    owner: Address,
    contract: Address,
}

/// Block with its details.
///
/// Fields are the best block number, header, body, Merkle Mountain Range with the block, bits for
/// new shard segments, and then two fields for each system contract state: its owner with contract
/// and its contents. Header, body and contents of system contract states that were read reference
/// the memory of the storage item.
#[derive(Debug)]
pub(crate) struct StorageItemTemporaryBlock {
    /// The best block number when the block was written, or the one replayed when the database
    /// was opened if that is higher. It determines the blocks that were final then, see
    /// [`ClientDatabase::open()`].
    ///
    /// [`ClientDatabase::open()`]: crate::ClientDatabase::open
    pub(crate) best_number: BlockNumber,
    pub(crate) header: SharedAlignedBuffer,
    pub(crate) body: SharedAlignedBuffer,
    pub(crate) mmr_with_block: Arc<BlockMerkleMountainRange>,
    /// A bit for each shard segment root in the body of a beacon chain block, see
    /// [`BeaconChainBlockDetails::new_shard_segments_bits()`]. They depend on ancestors of the
    /// block, which may not be stored anymore when the database is opened.
    ///
    /// [`BeaconChainBlockDetails::new_shard_segments_bits()`]: crate::state::block_tree::BeaconChainBlockDetails::new_shard_segments_bits
    pub(crate) new_shard_segments_bits: Vec<u8>,
    pub(crate) system_contract_states: Arc<[ContractSlotState]>,
    // TODO: State, segment headers
}

impl StorageItemFields for StorageItemTemporaryBlock {
    #[inline(always)]
    fn write_fields<Writer>(&self, writer: &mut Writer) -> Result<(), Writer::Error>
    where
        Writer: FieldsWriter,
    {
        writer.write_trivial(&self.best_number)?;
        writer.write_field(self.header.as_slice())?;
        writer.write_field(self.body.as_slice())?;
        writer.write_field(self.mmr_with_block.as_bytes().as_slice())?;
        writer.write_field(&self.new_shard_segments_bits)?;
        for system_contract_state in self.system_contract_states.iter() {
            writer.write_trivial(&SystemContractStatePrefix {
                owner: system_contract_state.owner,
                contract: system_contract_state.contract,
            })?;
            writer.write_field(system_contract_state.contents.as_slice())?;
        }

        Ok(())
    }

    #[inline]
    fn read_fields(reader: &mut FieldsReader<'_>) -> Result<Self, StorageItemError> {
        let best_number = *reader.read_trivial()?;
        let header = reader.read_buffer()?;
        let body = reader.read_buffer()?;

        let mmr = {
            let mmr_raw_bytes = reader.read_bytes()?;
            let mut mmr_bytes = MerkleMountainRangeBytes::default();

            if mmr_bytes.len() != mmr_raw_bytes.len() {
                return Err(StorageItemError::InvalidDataLength {
                    data_type: "MerkleMountainRangeBytes",
                    expected: mmr_bytes.len(),
                    actual: mmr_raw_bytes.len(),
                });
            }

            mmr_bytes.copy_from_slice(mmr_raw_bytes);

            // SAFETY: Created using `BlockMerkleMountainRange::as_bytes()` and checked data
            // integrity
            *unsafe { BlockMerkleMountainRange::from_bytes(&mmr_bytes) }
        };

        let new_shard_segments_bits = reader.read_bytes()?.to_vec();

        // Every system contract state takes at least the size of its prefix, which limits the
        // capacity by the remaining bytes rather than by the number of fields, which may be empty
        let mut system_contract_states = Vec::with_capacity(
            (reader.num_remaining_fields() / 2)
                .min(reader.num_remaining_bytes() / size_of::<SystemContractStatePrefix>()),
        );
        while reader.num_remaining_fields() > 0 {
            let prefix = reader.read_trivial::<SystemContractStatePrefix>()?;
            let contents = reader.read_buffer()?;

            system_contract_states.push(ContractSlotState {
                owner: prefix.owner,
                contract: prefix.contract,
                contents,
            });
        }

        Ok(Self {
            best_number,
            header,
            body,
            mmr_with_block: Arc::new(mmr),
            new_shard_segments_bits,
            system_contract_states: Arc::from(system_contract_states),
        })
    }
}

impl StorageItemTemporaryBlock {
    /// The number of pages of the storage item, `None` if it is too large to be written
    pub(crate) fn num_pages(&self) -> Option<u32> {
        let mut writer = CountingFieldsWriter::default();
        self.write_fields(&mut writer).ok()?;

        writer.num_pages().ok()
    }

    /// The largest size in bytes of a block storage item without system contract states, whose
    /// header and body take `block_size` bytes together.
    ///
    /// It holds the prefix, the table of five fields, the best block number with padding after it,
    /// the header, the body and the MMR with up to 15 bytes of padding after each of them, and a
    /// bit for each shard segment root that fits into the block.
    // TODO: System contract states will become roots of changed contracts. Every transaction
    //  declares the slots it reads and writes, so they will be bounded by a multiple of the body
    //  size.
    pub(crate) fn max_size_without_system_contract_states(block_size: u32) -> u64 {
        let table_size = table_size(5).expect("Small number; qed");
        let best_number_size = <BlockNumber as TrivialType>::SIZE.next_multiple_of(Align16::ALIGN);
        // The MMR is written as its in-memory bytes
        let mmr_size = u64::try_from(size_of::<BlockMerkleMountainRange>())
            .expect("`usize` is at most 64 bits on supported platforms; qed");
        let max_new_shard_segments_bits_size =
            (block_size / <SegmentRoot as TrivialType>::SIZE).div_ceil(u8::BITS);

        // The size of the MMR fits into `isize`, so adding a few `u32` values can't overflow
        u64::from(StorageItemPrefix::SIZE + table_size + best_number_size)
            + u64::from(block_size)
            + 3 * u64::from(Align16::ALIGN - 1)
            + mmr_size
            + u64::from(max_new_shard_segments_bits_size)
    }
}
