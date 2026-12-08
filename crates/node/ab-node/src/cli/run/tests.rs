use crate::cli::run::{ChainKind, DatabaseSizeOptions, RETAINED_SEGMENTS};
use crate::{DEV_PAGE_GROUP_SIZE, PAGE_GROUP_SIZE};
use ab_client_database::storage_backend::OwnedPages;
use ab_client_database::{ClientDatabase, ClientDatabaseOptions};
use ab_core_primitives::block::owned::OwnedBeaconChainBlock;
use bytesize::ByteSize;
use std::num::NonZeroU32;

#[test]
fn min_database_size_of_presets() {
    let min_size = |options: &ClientDatabaseOptions<(), ()>, page_group_size: NonZeroU32| {
        let min_num_pages =
            ClientDatabase::<OwnedBeaconChainBlock, ()>::min_num_pages(options, page_group_size)
                .unwrap();

        ByteSize::b(u64::from(min_num_pages) * u64::from(OwnedPages::ALIGN))
    };
    let mut database_size_options = DatabaseSizeOptions {
        upper_bound_history_size: None,
        upper_bound_global_history_size: None,
        orphaned_blocks_budget: None,
    };

    // Golden values with the dev chain's consensus constants and `RETAINED_SEGMENTS` of other
    // chains: 75 page groups of 256 MiB by default
    let options = ClientDatabaseOptions {
        retained_segments: RETAINED_SEGMENTS,
        ..database_size_options.client_database_options(ChainKind::Dev, (), ())
    };
    assert_eq!(min_size(&options, PAGE_GROUP_SIZE), ByteSize::mib(19200));
    // 55 page groups of 64 MiB in `--dev` mode on the dev chain
    database_size_options.set_dev_defaults();
    let options = database_size_options.client_database_options(ChainKind::Dev, (), ());
    assert_eq!(min_size(&options, DEV_PAGE_GROUP_SIZE), ByteSize::mib(3520));
}
