use crate::storage_item::StorageItemError;
use crate::storage_item::fields::{FieldsReader, FieldsWriter, StorageItemFields};
use ab_aligned_buffer::SharedAlignedBuffer;
use ab_client_api::ContractSlotState;
use ab_core_primitives::address::Address;
use ab_core_primitives::block::BlockNumber;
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
/// Fields are the best block number, header, body, Merkle Mountain Range with the block, and
/// then two fields for each system contract state: its owner with contract and its contents.
/// Header, body and contents of system contract states that were read reference the memory of the
/// storage item.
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
            system_contract_states: Arc::from(system_contract_states),
        })
    }
}
