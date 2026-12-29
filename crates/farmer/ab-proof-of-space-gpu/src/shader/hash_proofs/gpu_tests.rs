use crate::host::BoundComputePipeline;
use crate::shader::constants::NUM_CHUNKS;
use crate::shader::hash_proofs::WORKGROUP_SIZE;
use crate::shader::select_shader_features_limits;
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pos::PosProof;
use cast_as::CastFrom;
use chacha20::ChaCha8Rng;
use futures::executor::block_on;
use rand::prelude::*;
use std::slice;
use wgpu::util::{BufferInitDescriptor, DeviceExt};
use wgpu::{
    Adapter, BackendOptions, Backends, BufferAddress, BufferDescriptor, BufferUsages,
    CommandEncoderDescriptor, ComputePassDescriptor, DeviceDescriptor, Instance,
    InstanceDescriptor, InstanceFlags, MapMode, MemoryBudgetThresholds, PollType,
};

#[test]
fn hash_proofs_gpu() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());

    let mut proofs = vec![PosProof::default(); NUM_CHUNKS];
    for proof in &mut proofs {
        rng.fill_bytes(proof.as_mut_slice());
    }

    let Some(actual_proof_hashes) = block_on(hash_proofs(&proofs)) else {
        panic!("No compatible device detected, can't run tests");
    };

    assert_eq!(proofs.len(), actual_proof_hashes.len());
    for (index, (proof, actual)) in proofs.iter().zip(&actual_proof_hashes).enumerate() {
        assert_eq!(proof.hash(), *actual, "index={index}");
    }
}

async fn hash_proofs(proofs: &[PosProof]) -> Option<Vec<Blake3Hash>> {
    let backends = Backends::from_env().unwrap_or(Backends::METAL | Backends::VULKAN);
    let instance = Instance::new(InstanceDescriptor {
        backends,
        flags: InstanceFlags::GPU_BASED_VALIDATION.with_env(),
        memory_budget_thresholds: MemoryBudgetThresholds::default(),
        backend_options: BackendOptions::from_env_or_default(),
        display: None,
    });

    let adapters = instance.enumerate_adapters(backends).await;
    let mut result = None;

    for adapter in adapters {
        println!("Testing adapter {:?}", adapter.get_info());

        let Some(adapter_result) = hash_proofs_adapter(proofs, adapter).await else {
            continue;
        };

        match &result {
            Some(result) => {
                assert!(result == &adapter_result);
            }
            None => {
                result.replace(adapter_result);
            }
        }
    }

    result
}

async fn hash_proofs_adapter(proofs: &[PosProof], adapter: Adapter) -> Option<Vec<Blake3Hash>> {
    let (shader, required_features, required_limits) = select_shader_features_limits(&adapter)?;

    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: None,
            required_features,
            required_limits,
            ..DeviceDescriptor::default()
        })
        .await
        .unwrap();

    let module = device.create_shader_module(shader);

    let proofs_gpu = device.create_buffer_init(&BufferInitDescriptor {
        label: None,
        // SAFETY: Initialized bytes of the correct length
        contents: unsafe {
            slice::from_raw_parts(proofs.as_ptr().cast::<u8>(), size_of_val(proofs))
        },
        usage: BufferUsages::STORAGE,
    });

    let proof_hashes_host = device.create_buffer(&BufferDescriptor {
        label: None,
        size: BufferAddress::cast_from(size_of::<[Blake3Hash; NUM_CHUNKS]>()),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let proof_hashes_gpu = device.create_buffer(&BufferDescriptor {
        label: None,
        size: proof_hashes_host.size(),
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });

    let compute_pipeline = BoundComputePipeline::new(
        &device,
        &module,
        "hash_proofs",
        false,
        &[&proofs_gpu, &proof_hashes_gpu],
    );

    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor { label: None });

    {
        let mut cpass = encoder.begin_compute_pass(&ComputePassDescriptor::default());
        compute_pipeline.dispatch(
            &mut cpass,
            u32::try_from(NUM_CHUNKS).unwrap() / WORKGROUP_SIZE,
        );
    }

    encoder.copy_buffer_to_buffer(
        &proof_hashes_gpu,
        0,
        &proof_hashes_host,
        0,
        proof_hashes_host.size(),
    );
    encoder.map_buffer_on_submit(&proof_hashes_host, MapMode::Read, .., |r| r.unwrap());

    queue.submit([encoder.finish()]);

    device.poll(PollType::wait_indefinitely()).unwrap();

    let proof_hashes = {
        let proof_hashes_host_ptr = proof_hashes_host
            .get_mapped_range(..)
            .unwrap()
            .as_ptr()
            .cast::<[Blake3Hash; NUM_CHUNKS]>();
        // SAFETY: The pointer points to correctly initialized and aligned memory
        unsafe { &*proof_hashes_host_ptr }.to_vec()
    };
    proof_hashes_host.unmap();

    Some(proof_hashes)
}
