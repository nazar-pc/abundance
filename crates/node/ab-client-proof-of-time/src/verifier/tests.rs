use crate::PotNextSlotInput;
use crate::test_utils::{GENESIS_SEED, SLOT_ITERATIONS};
use crate::verifier::{CacheKey, CacheValue, PotVerifier};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pot::{PotParametersChange, PotSeed, SlotNumber};
use std::num::NonZeroU32;
use triomphe::Arc;

#[test]
fn test_basic() {
    let genesis_seed = PotSeed::from(GENESIS_SEED);
    let slot_iterations = SLOT_ITERATIONS;
    let checkpoints_1 = ab_proof_of_time::prove(genesis_seed, slot_iterations).unwrap();

    let verifier = PotVerifier::new(1000);

    // Expected to be valid
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations,
            seed: genesis_seed,
        },
        SlotNumber::ONE,
        checkpoints_1.output(),
        None
    ));
    assert!(verifier.verify_checkpoints(genesis_seed, slot_iterations, &checkpoints_1));

    // Invalid number of slots
    assert!(!verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations,
            seed: genesis_seed,
        },
        SlotNumber::from(2),
        checkpoints_1.output(),
        None
    ));
    // Invalid seed
    assert!(!verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations,
            seed: checkpoints_1.output().seed(),
        },
        SlotNumber::ONE,
        checkpoints_1.output(),
        None
    ));
    // Invalid number of iterations
    assert!(
        !verifier.verify_checkpoints(
            genesis_seed,
            slot_iterations
                .checked_mul(NonZeroU32::new(2).unwrap())
                .unwrap(),
            &checkpoints_1
        )
    );

    let seed_1 = checkpoints_1.output().seed();
    let checkpoints_2 = ab_proof_of_time::prove(seed_1, slot_iterations).unwrap();

    // Expected to be valid
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::from(2),
            slot_iterations,
            seed: seed_1,
        },
        SlotNumber::ONE,
        checkpoints_2.output(),
        None
    ));
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations,
            seed: genesis_seed,
        },
        SlotNumber::from(2),
        checkpoints_2.output(),
        None
    ));
    assert!(verifier.verify_checkpoints(seed_1, slot_iterations, &checkpoints_2));

    // Invalid number of slots
    assert!(!verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations,
            seed: seed_1,
        },
        SlotNumber::from(2),
        checkpoints_2.output(),
        None
    ));
    // Invalid seed
    assert!(!verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations,
            seed: seed_1,
        },
        SlotNumber::from(2),
        checkpoints_2.output(),
        None
    ));
    // Invalid number of iterations
    assert!(
        !verifier.is_output_valid(
            PotNextSlotInput {
                slot: SlotNumber::ONE,
                slot_iterations: slot_iterations
                    .checked_mul(NonZeroU32::new(2).unwrap())
                    .unwrap(),
                seed: genesis_seed,
            },
            SlotNumber::from(2),
            checkpoints_2.output(),
            None
        )
    );
}

#[test]
fn parameters_change() {
    let genesis_seed = PotSeed::from(GENESIS_SEED);
    let slot_iterations_1 = SLOT_ITERATIONS;
    let entropy = Blake3Hash::from([1; Blake3Hash::SIZE]);
    let checkpoints_1 = ab_proof_of_time::prove(genesis_seed, slot_iterations_1).unwrap();
    let slot_iterations_2 = slot_iterations_1.saturating_mul(NonZeroU32::new(2).unwrap());
    let checkpoints_2 = ab_proof_of_time::prove(
        checkpoints_1.output().seed_with_entropy(&entropy),
        slot_iterations_2,
    )
    .unwrap();
    let checkpoints_3 =
        ab_proof_of_time::prove(checkpoints_2.output().seed(), slot_iterations_2).unwrap();

    let verifier = PotVerifier::new(1000);

    // Changing parameters after first slot
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations: slot_iterations_1,
            seed: genesis_seed,
        },
        SlotNumber::ONE,
        checkpoints_1.output(),
        Some(PotParametersChange {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_2,
            entropy,
        })
    ));
    // Changing parameters in the middle
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations: slot_iterations_1,
            seed: genesis_seed,
        },
        SlotNumber::from(3),
        checkpoints_3.output(),
        Some(PotParametersChange {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_2,
            entropy,
        })
    ));
    // Changing parameters on last slot
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations: slot_iterations_1,
            seed: genesis_seed,
        },
        SlotNumber::from(2),
        checkpoints_2.output(),
        Some(PotParametersChange {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_2,
            entropy,
        })
    ));
    // Not changing parameters because changes apply to the very first slot that is verified
    assert!(verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_2,
            seed: checkpoints_1.output().seed_with_entropy(&entropy),
        },
        SlotNumber::from(2),
        checkpoints_3.output(),
        Some(PotParametersChange {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_2,
            entropy,
        })
    ));

    // Missing parameters change
    assert!(!verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::ONE,
            slot_iterations: slot_iterations_1,
            seed: genesis_seed,
        },
        SlotNumber::from(3),
        checkpoints_3.output(),
        None
    ));
    // Invalid slot
    assert!(!verifier.is_output_valid(
        PotNextSlotInput {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_1,
            seed: genesis_seed,
        },
        SlotNumber::from(3),
        checkpoints_3.output(),
        Some(PotParametersChange {
            slot: SlotNumber::from(2),
            slot_iterations: slot_iterations_2,
            entropy,
        })
    ));
}

#[test]
fn try_get_output_only_returns_known_outputs() {
    let seed = PotSeed::from(GENESIS_SEED);
    let slot_iterations = SLOT_ITERATIONS;
    let checkpoints_1 = ab_proof_of_time::prove(seed, slot_iterations).unwrap();
    let checkpoints_2 =
        ab_proof_of_time::prove(checkpoints_1.output().seed(), slot_iterations).unwrap();
    let verifier = PotVerifier::new(1000);
    let try_get_output = |slots: u64| {
        verifier.try_get_output(
            PotNextSlotInput {
                slot: SlotNumber::ONE,
                slot_iterations,
                seed,
            },
            SlotNumber::from(slots),
            None,
        )
    };

    // Not known and is not computed
    assert_eq!(try_get_output(1), None);

    // Being computed by something else, which holds the lock until it is done
    let cache_value = CacheValue {
        checkpoints: Arc::default(),
    };
    verifier.cache.lock().insert(
        CacheKey {
            seed,
            slot_iterations,
        },
        cache_value.clone(),
    );
    let mut pending_checkpoints = cache_value.checkpoints.lock();
    assert_eq!(try_get_output(1), None);

    pending_checkpoints.replace(checkpoints_1);
    drop(pending_checkpoints);
    assert_eq!(try_get_output(1), Some(checkpoints_1.output()));
    assert_eq!(try_get_output(2), None);

    verifier.inject_verified_checkpoints(
        checkpoints_1.output().seed(),
        slot_iterations,
        checkpoints_2,
    );
    assert_eq!(try_get_output(2), Some(checkpoints_2.output()));
}
