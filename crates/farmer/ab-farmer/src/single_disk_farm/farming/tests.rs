use crate::farm::{FarmingError, FarmingNotification};
use crate::node_client::NodeClient;
use crate::single_disk_farm::Handlers;
use crate::single_disk_farm::farming::{FarmingOptions, NON_FATAL_ERROR_LIMIT, PlotAudit, farming};
use ab_aligned_buffer::OwnedAlignedBuffer;
use ab_aligned_buffer::alignment::Align1;
use ab_core_primitives::address::Address;
use ab_core_primitives::block::BlockRoot;
use ab_core_primitives::farm_commitments::ShardMembershipCommitmentsSeed;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{Piece, PieceIndex, Record};
use ab_core_primitives::pot::SlotNumber;
use ab_core_primitives::sectors::SectorIndex;
use ab_core_primitives::segments::{
    HistorySize, SegmentIndex, SuperSegmentHeader, SuperSegmentIndex,
};
use ab_core_primitives::solutions::{ShardRotationIndex, SolutionRange};
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealPublicKey;
use ab_direct_io_file::{IoBufError, OwnedPages};
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::auditing::AuditingError;
use ab_farmer_components::farm_commitments::{FarmCommitments, ShardMembershipCommitments};
use ab_farmer_components::sector::{SectorMetadata, SectorMetadataChecksummed, sector_size};
use ab_farmer_components::{FarmerProtocolInfo, ReadAtSync};
use ab_farmer_rpc_primitives::{
    BlockSealInfo, BlockSealResponse, FarmerAppInfo, FarmerShardMembershipInfo, SlotInfo,
    SolutionResponse,
};
use ab_proof_of_space::shim::ShimTable;
use async_lock::RwLock as AsyncRwLock;
use async_trait::async_trait;
use cast_as::CastFrom;
use futures::Stream;
use futures::channel::mpsc;
use futures::executor::block_on;
use parking_lot::Mutex;
use rayon::ThreadPoolBuilder;
use std::pin::Pin;
use std::sync::Arc as StdArc;
use std::time::Duration;
use std::{assert_matches, io};
use triomphe::Arc;

/// Sector with two pieces has as many chunks as there are s-buckets
const PIECES_IN_SECTOR: u16 = 2;
const SECTOR_COUNT: u16 = 3;

#[derive(Debug)]
struct MockNodeClient;

#[async_trait]
impl NodeClient for MockNodeClient {
    async fn farmer_app_info(&self) -> anyhow::Result<FarmerAppInfo> {
        // Only the timeout is used by farming
        Ok(FarmerAppInfo {
            genesis_root: BlockRoot::default(),
            dsn_bootstrap_nodes: Vec::new(),
            syncing: false,
            farming_timeout: Duration::MAX,
            protocol_info: FarmerProtocolInfo {
                history_size: HistorySize::ONE,
                max_pieces_in_sector: PIECES_IN_SECTOR,
                recent_segments: HistorySize::ONE,
                recent_history_fraction: (HistorySize::ONE, HistorySize::ONE),
            },
        })
    }

    async fn subscribe_slot_info(
        &self,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = SlotInfo> + Send + 'static>>> {
        unimplemented!()
    }

    async fn submit_solution_response(
        &self,
        _solution_response: SolutionResponse,
    ) -> anyhow::Result<()> {
        unimplemented!()
    }

    async fn subscribe_block_sealing(
        &self,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = BlockSealInfo> + Send + 'static>>> {
        unimplemented!()
    }

    async fn submit_block_seal(&self, _block_seal: BlockSealResponse) -> anyhow::Result<()> {
        unimplemented!()
    }

    async fn subscribe_new_super_segment_headers(
        &self,
    ) -> anyhow::Result<Pin<Box<dyn Stream<Item = SuperSegmentHeader> + Send + 'static>>> {
        unimplemented!()
    }

    async fn super_segment_headers(
        &self,
        _super_segment_indices: Vec<SuperSegmentIndex>,
    ) -> anyhow::Result<Vec<Option<SuperSegmentHeader>>> {
        unimplemented!()
    }

    async fn super_segment_header_for_segment_index(
        &self,
        _segment_index: SegmentIndex,
    ) -> anyhow::Result<Option<SuperSegmentHeader>> {
        unimplemented!()
    }

    async fn piece(&self, _piece_index: PieceIndex) -> anyhow::Result<Option<Piece>> {
        unimplemented!()
    }

    async fn update_shard_membership_info(
        &self,
        _info: FarmerShardMembershipInfo,
    ) -> anyhow::Result<()> {
        unimplemented!()
    }
}

/// Plot filled with zeroes, where some of the sectors can't be read
struct MockPlot {
    unreadable_sectors: &'static [u16],
}

impl ReadAtSync for MockPlot {
    fn read_at(
        &self,
        buffer: OwnedPages,
        len: u32,
        offset: u64,
    ) -> Result<OwnedAlignedBuffer<Align1>, IoBufError<OwnedPages>> {
        let sector_index =
            u16::try_from(offset / u64::cast_from(sector_size(PIECES_IN_SECTOR))).unwrap();
        if self.unreadable_sectors.contains(&sector_index) {
            return Err(IoBufError {
                error: io::Error::other("Unreadable").into(),
                buffer,
            });
        }

        vec![0; usize::cast_from(len)].read_at(buffer, len, 0)
    }
}

/// Farm `slots_count` slots, returns the result, sectors that were invalidated and the number of
/// notifications about non-fatal errors
fn farm_slots(
    plot: MockPlot,
    solution_range: SolutionRange,
    slots_count: usize,
) -> (Result<(), FarmingError>, Vec<u16>, usize) {
    let farm_commitments = FarmCommitments::new(
        ShardMembershipCommitments::new(
            &ShardMembershipCommitmentsSeed::new([0; _]),
            &BlockRoot::default(),
        ),
        &[0; WotsPlusCSealPublicKey::SIZE],
    );
    let sectors_metadata = (0..SECTOR_COUNT)
        .map(|sector_index| {
            Some(SectorMetadataChecksummed::from(SectorMetadata {
                sector_index: SectorIndex::from(sector_index),
                s_bucket_sizes: Box::new([1; Record::NUM_S_BUCKETS]),
                history_size: HistorySize::ONE,
            }))
        })
        .collect::<Box<[_]>>();
    let sectors_metadata = StdArc::new(AsyncRwLock::new(sectors_metadata));

    let handlers = Arc::new(Handlers::default());
    let non_fatal_errors = StdArc::<Mutex<usize>>::default();
    let _handler_id = handlers.farming_notification.add(StdArc::new({
        let non_fatal_errors = StdArc::clone(&non_fatal_errors);

        move |farming_notification| {
            if let FarmingNotification::NonFatalError(error) = farming_notification {
                assert!(!error.is_fatal());
                *non_fatal_errors.lock() += 1;
            }
        }
    }));

    // The sender is dropped, so farming stops after the last slot
    let slot_info_notifications = {
        let (mut slot_info_sender, slot_info_receiver) = mpsc::channel(slots_count);
        for _ in 0..slots_count {
            slot_info_sender
                .try_send(SlotInfo {
                    slot: SlotNumber::ONE,
                    global_challenge: Blake3Hash::default(),
                    solution_range,
                    shard_rotation_index: ShardRotationIndex::ZERO,
                    history_size: HistorySize::ONE,
                })
                .unwrap();
        }
        slot_info_receiver
    };

    let result = block_on(farming::<ShimTable, _, _>(FarmingOptions {
        farm_commitments: StdArc::new(farm_commitments),
        reward_address: Address::NULL,
        node_client: MockNodeClient,
        plot_audit: PlotAudit::new(plot),
        pieces_in_sector: PIECES_IN_SECTOR,
        sectors_metadata: StdArc::clone(&sectors_metadata),
        erasure_coding: ErasureCoding::new(),
        handlers,
        slot_info_notifications,
        thread_pool: ThreadPoolBuilder::new().num_threads(1).build().unwrap(),
        global_mutex: Arc::default(),
        metrics: None,
    }));

    let invalidated_sectors = sectors_metadata
        .read_blocking()
        .iter()
        .flatten()
        .filter(|sector_metadata| sector_metadata.is_invalidated())
        .map(|sector_metadata| u16::from(sector_metadata.sector_index))
        .collect();
    let non_fatal_errors = *non_fatal_errors.lock();

    (result, invalidated_sectors, non_fatal_errors)
}

#[test]
fn unreadable_sector_is_replotted() {
    let (result, invalidated_sectors, non_fatal_errors) = farm_slots(
        MockPlot {
            unreadable_sectors: &[1],
        },
        // No solution candidates
        SolutionRange::MIN,
        1,
    );

    result.unwrap();
    assert_eq!(invalidated_sectors, vec![1]);
    assert_eq!(non_fatal_errors, 1);
}

#[test]
fn unreadable_plot_is_fatal_if_persistent() {
    let unreadable_plot = || MockPlot {
        unreadable_sectors: &[0, 1, 2],
    };

    // Sectors are not replotted, since it is not clear that the problem is with them
    let (result, invalidated_sectors, non_fatal_errors) = farm_slots(
        unreadable_plot(),
        SolutionRange::MIN,
        NON_FATAL_ERROR_LIMIT - 1,
    );
    result.unwrap();
    assert!(invalidated_sectors.is_empty());
    assert_eq!(non_fatal_errors, NON_FATAL_ERROR_LIMIT - 1);

    let (result, invalidated_sectors, _non_fatal_errors) =
        farm_slots(unreadable_plot(), SolutionRange::MIN, NON_FATAL_ERROR_LIMIT);
    assert_matches!(
        result,
        Err(FarmingError::LowLevelAuditing(
            AuditingError::PlotReading { .. }
        ))
    );
    assert!(invalidated_sectors.is_empty());
}

#[test]
fn sector_with_corrupted_contents_map_is_replotted() {
    // Every chunk is a solution candidate, but sector contents map filled with zeroes has an
    // invalid checksum
    let (result, invalidated_sectors, non_fatal_errors) = farm_slots(
        MockPlot {
            unreadable_sectors: &[],
        },
        SolutionRange::MAX,
        1,
    );

    result.unwrap();
    assert_eq!(invalidated_sectors, vec![0, 1, 2]);
    assert_eq!(non_fatal_errors, 3);
}
