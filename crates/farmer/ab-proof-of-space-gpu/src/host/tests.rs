use crate::Device;
use crate::host::encode_record;
use crate::shader::constants::NUM_S_BUCKETS;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::Record;
use ab_core_primitives::pos::PosProof;
use ab_core_primitives::sectors::{SectorId, SectorIndex};
use ab_core_primitives::segments::HistorySize;
use ab_core_primitives::solutions::ShardCommitmentHash;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::plotting::{CpuRecordsEncoder, RecordsEncoder};
use ab_farmer_components::sector::FoundProofs;
use ab_proof_of_space::chia::ChiaTable;
use ab_proof_of_space::{PosProofs, Table};
use chacha20::ChaCha8Rng;
use futures::executor::block_on;
use rand::prelude::*;
use std::num::NonZeroU8;
use std::simd::Simd;
use std::slice;
use std::sync::atomic::AtomicBool;
use triomphe::Arc;

#[test]
fn basic() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());

    let erasure_coding = ErasureCoding::new();
    let global_mutex = Arc::default();
    let abort_early = AtomicBool::new(false);

    let chia_table_generator = ChiaTable::generator();
    let mut cpu_records_encoder = CpuRecordsEncoder::<ChiaTable>::new(
        slice::from_ref(&chia_table_generator),
        &erasure_coding,
        &global_mutex,
    );

    let public_key_hash = Blake3Hash::from([1; _]);
    let shard_commitments_root = &ShardCommitmentHash::default();
    let sector_index = SectorIndex::from(1);
    let history_size = HistorySize::ONE;
    let sector_id = SectorId::new(
        &public_key_hash,
        shard_commitments_root,
        sector_index,
        history_size,
    );

    let source_records = {
        let mut records = Record::new_zero_vec(1);
        for record in &mut records {
            rng.fill_bytes(record.as_flattened_mut());
        }
        records
    };

    let mut expected_encoded_records = source_records.clone();
    let expected_sector_contents_map = cpu_records_encoder
        .encode_records(&sector_id, &mut expected_encoded_records, &abort_early)
        .unwrap();

    let devices = block_on(Device::enumerate(|_| NonZeroU8::MIN));
    for device in devices {
        let mut device_instance = device
            .instantiate(erasure_coding.clone(), Arc::default())
            .unwrap();

        let mut actual_encoded_records = source_records.clone();

        let actual_sector_contents_map = device_instance
            .encode_records(&sector_id, &mut actual_encoded_records, &abort_early)
            .unwrap();

        for (
            piece_offset,
            (
                (expected_found_proofs, actual_found_proofs),
                (expected_encoded_record, actual_encoded_record),
            ),
        ) in expected_sector_contents_map
            .iter_record_chunks_used()
            .iter()
            .zip(actual_sector_contents_map.iter_record_chunks_used())
            .zip(expected_encoded_records.iter().zip(&actual_encoded_records))
            .enumerate()
        {
            for (byte_index, (expected, actual)) in expected_found_proofs
                .iter()
                .zip(actual_found_proofs)
                .enumerate()
            {
                assert_eq!(
                    expected, actual,
                    "piece_offset = {piece_offset}, byte_index={byte_index}, \
                    expected={expected:#b}, actual={actual:#b}, device: {device:?}",
                );
            }

            for (chunk_index, (expected, actual)) in expected_encoded_record
                .iter()
                .zip(actual_encoded_record.iter())
                .enumerate()
            {
                assert_eq!(
                    expected, actual,
                    "piece_offset = {piece_offset}, chunk_index={chunk_index}, device: {device:?}",
                );
            }
        }
    }
}

/// With fewer proofs than record chunks, the first s-buckets without a proof must be used with a
/// placeholder proof, the same way as on CPU
#[test]
fn placeholder_proofs() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());
    let erasure_coding = ErasureCoding::new();

    let mut records = Record::new_zero_vec(3);
    let [source_record, record, parity_record_chunks] = records.as_mut_slice() else {
        unreachable!("Three records were allocated; qed");
    };
    rng.fill_bytes(source_record.as_flattened_mut());
    *record = *source_record;
    erasure_coding
        .extend(source_record, parity_record_chunks)
        .unwrap();

    // Proofs only for every fourth s-bucket, which is fewer than the number of record chunks. Other
    // proofs are random too, like on GPU they are not zero, to make sure they are not used.
    let mut found_proofs: FoundProofs = [0; _];
    let mut proofs = vec![PosProof::default(); Record::NUM_S_BUCKETS];
    for proof in &mut proofs {
        rng.fill_bytes(proof.as_mut_slice());
    }
    for s_bucket in (0..Record::NUM_S_BUCKETS).step_by(4) {
        found_proofs[s_bucket / u8::BITS as usize] |= 1 << (s_bucket % u8::BITS as usize);
    }
    let proofs = <&[PosProof; NUM_S_BUCKETS]>::try_from(proofs.as_slice()).unwrap();

    let mut record_chunks_used: FoundProofs = [0; _];
    encode_record(
        record,
        parity_record_chunks,
        &found_proofs,
        proofs,
        &mut record_chunks_used,
    );

    let mut num_placeholders = Record::NUM_CHUNKS - Record::NUM_S_BUCKETS / 4;
    let mut num_used_proofs = 0;
    for s_bucket in 0..Record::NUM_S_BUCKETS {
        let used = record_chunks_used[s_bucket / u8::BITS as usize]
            & (1 << (s_bucket % u8::BITS as usize))
            != 0;
        let proof = if s_bucket % 4 == 0 {
            proofs[s_bucket]
        } else if num_placeholders > 0 {
            num_placeholders -= 1;
            PosProof::from(PosProofs::PLACEHOLDER_PROOF)
        } else {
            assert!(!used, "s-bucket {s_bucket}");
            continue;
        };
        assert!(used, "s-bucket {s_bucket}");

        let record_chunk = if s_bucket < Record::NUM_CHUNKS {
            source_record[s_bucket]
        } else {
            parity_record_chunks[s_bucket - Record::NUM_CHUNKS]
        };
        assert_eq!(
            record[num_used_proofs],
            (Simd::from(record_chunk) ^ Simd::from(*proof.hash())).to_array(),
            "s-bucket {s_bucket}"
        );
        num_used_proofs += 1;
    }
    assert_eq!(num_used_proofs, Record::NUM_CHUNKS);
}
