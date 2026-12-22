use crate::node_client::NodeClient;
use ab_core_primitives::block::header::OwnedBlockHeaderSeal;
use ab_core_primitives::solutions::ShardMembershipCommitment;
use ab_core_primitives::wots_plus_c_seal::WotsPlusCSealKeyIndex;
use ab_farmer_components::seal_keys::SealKeys;
use ab_farmer_rpc_primitives::{BlockSealInfo, BlockSealResponse};
use futures::StreamExt;
use std::future::Future;
use tracing::{info, warn};

pub(super) async fn block_sealing<NC>(
    node_client: NC,
    own_shard_membership_commitments_root: [u8; ShardMembershipCommitment::SIZE],
    mut seal_keys: SealKeys,
) -> anyhow::Result<impl Future<Output = ()>>
where
    NC: NodeClient,
{
    info!("Subscribing to block sealing notifications");

    let mut block_sealing_info_notifications = node_client.subscribe_block_sealing().await?;

    let block_sealing_fut = async move {
        while let Some(BlockSealInfo {
            pre_seal_hash,
            shard_membership_commitments_root,
        }) = block_sealing_info_notifications.next().await
        {
            // Multiple farms might have solved, only seal with the one whose shard membership
            // commitments root matches, which identifies the farm
            if shard_membership_commitments_root != own_shard_membership_commitments_root {
                continue;
            }

            let seal = match seal_keys.seal(&pre_seal_hash).await {
                Ok(seal) => seal,
                Err(error) => {
                    warn!(
                        %error,
                        "Failed to seal block pre-seal hash {}",
                        hex::encode(pre_seal_hash),
                    );
                    continue;
                }
            };

            let remaining_keys = WotsPlusCSealKeyIndex::NUM_KEYS
                .checked_sub(u32::from(seal.key_index))
                .and_then(|unused_keys| unused_keys.checked_sub(1))
                .expect("Key index is below the number of seal keys; qed");
            if remaining_keys < WotsPlusCSealKeyIndex::NUM_KEYS / 10 {
                warn!(
                    remaining_keys,
                    "Fewer than 10% of seal keys of the farm remain, once they are used up blocks \
                    can't be sealed anymore and the farm needs to be wiped"
                );
            }

            match node_client
                .submit_block_seal(BlockSealResponse {
                    pre_seal_hash,
                    seal: OwnedBlockHeaderSeal::WotsPlusC(seal),
                })
                .await
            {
                Ok(()) => {
                    info!(
                        "Successfully sealed block pre-seal hash {}",
                        hex::encode(pre_seal_hash)
                    );
                }
                Err(error) => {
                    warn!(
                        %error,
                        "Failed to send seal for block pre-seal hash {}",
                        hex::encode(pre_seal_hash),
                    );
                }
            }
        }
    };

    Ok(block_sealing_fut)
}
