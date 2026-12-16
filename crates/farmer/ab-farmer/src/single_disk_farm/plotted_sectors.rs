use crate::farm::{FarmError, PlottedSectors};
use ab_core_primitives::hashes::Blake3Hash;
use ab_farmer_components::FarmerProtocolInfo;
use ab_farmer_components::farm_commitments::FarmCommitments;
use ab_farmer_components::plotting::PlottedSector;
use ab_farmer_components::sector::SectorMetadataChecksummed;
use async_lock::RwLock as AsyncRwLock;
use async_trait::async_trait;
use futures::{Stream, StreamExt, stream};
use std::sync::Arc;

/// Getter for single disk plotted sectors
#[derive(Debug)]
pub struct SingleDiskPlottedSectors {
    pub(super) public_key_hash: Blake3Hash,
    pub(super) farm_commitments: Arc<FarmCommitments>,
    pub(super) pieces_in_sector: u16,
    pub(super) farmer_protocol_info: FarmerProtocolInfo,
    pub(super) sectors_metadata: Arc<AsyncRwLock<Box<[Option<SectorMetadataChecksummed>]>>>,
}

#[async_trait]
impl PlottedSectors for SingleDiskPlottedSectors {
    async fn get(
        &self,
    ) -> Result<
        Box<dyn Stream<Item = Result<PlottedSector, FarmError>> + Unpin + Send + '_>,
        FarmError,
    > {
        let num_sectors = self.sectors_metadata.read().await.len();
        // Sector metadata is cloned one at a time as the stream is consumed rather than all of it
        // upfront, sectors that are not plotted are skipped, and so are invalidated sectors, whose
        // pieces can't be read
        Ok(Box::new(Box::pin(stream::iter(0..num_sectors).filter_map(
            move |index| async move {
                let sector_metadata = self
                    .sectors_metadata
                    .read()
                    .await
                    .get(index)?
                    .as_ref()
                    .filter(|sector_metadata| !sector_metadata.is_invalidated())?
                    .clone();

                Some(Ok(PlottedSector::from_sector_metadata(
                    &self.public_key_hash,
                    &self.farm_commitments.farm_commitments_root(),
                    sector_metadata,
                    self.pieces_in_sector,
                    &self.farmer_protocol_info,
                )))
            },
        ))))
    }
}
