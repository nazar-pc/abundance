use crate::host::BoundComputePipeline;
use crate::shader::constants::NUM_S_BUCKETS;
use crate::shader::mark_found_proofs::{S_BUCKETS_PER_INVOCATION, WORKGROUP_SIZE};
use crate::shader::select_shader_features_limits;
use cast_as::CastFrom;
use chacha20::ChaCha8Rng;
use futures::executor::block_on;
use rand::prelude::*;
use std::{array, slice};
use wgpu::util::{BufferInitDescriptor, DeviceExt};
use wgpu::{
    Adapter, BackendOptions, Backends, BufferAddress, BufferDescriptor, BufferUsages,
    CommandEncoderDescriptor, ComputePassDescriptor, DeviceDescriptor, Instance,
    InstanceDescriptor, InstanceFlags, MapMode, MemoryBudgetThresholds, PollType,
};

#[test]
fn mark_found_proofs_gpu() {
    let mut rng = ChaCha8Rng::from_seed(Default::default());

    // About a third of s-buckets are empty
    let bucket_sizes = Box::new(array::from_fn::<_, NUM_S_BUCKETS, _>(|_| {
        rng.random_range(0..3_u32)
    }));

    let Some(actual_found_proofs) = block_on(mark_found_proofs(&bucket_sizes)) else {
        panic!("No compatible device detected, can't run tests");
    };

    for (s_bucket, &bucket_size) in bucket_sizes.iter().enumerate() {
        let found_proof = actual_found_proofs[s_bucket / usize::cast_from(u8::BITS)]
            & (1 << (s_bucket % usize::cast_from(u8::BITS)));

        assert_eq!(found_proof != 0, bucket_size > 0, "s_bucket={s_bucket}");
    }
}

async fn mark_found_proofs(
    bucket_sizes: &[u32; NUM_S_BUCKETS],
) -> Option<Box<[u8; NUM_S_BUCKETS / usize::cast_from(u8::BITS)]>> {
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

        let Some(adapter_result) = mark_found_proofs_adapter(bucket_sizes, adapter).await else {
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

async fn mark_found_proofs_adapter(
    bucket_sizes: &[u32; NUM_S_BUCKETS],
    adapter: Adapter,
) -> Option<Box<[u8; NUM_S_BUCKETS / usize::cast_from(u8::BITS)]>> {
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

    let bucket_sizes_gpu = device.create_buffer_init(&BufferInitDescriptor {
        label: None,
        // SAFETY: Initialized bytes of the correct length
        contents: unsafe {
            slice::from_raw_parts(
                bucket_sizes.as_ptr().cast::<u8>(),
                size_of_val(bucket_sizes),
            )
        },
        usage: BufferUsages::STORAGE,
    });

    let found_proofs_host = device.create_buffer(&BufferDescriptor {
        label: None,
        size: BufferAddress::cast_from(
            size_of::<[u8; NUM_S_BUCKETS / usize::cast_from(u8::BITS)]>(),
        ),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    let found_proofs_gpu = device.create_buffer(&BufferDescriptor {
        label: None,
        size: found_proofs_host.size(),
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });

    let compute_pipeline = BoundComputePipeline::new(
        &device,
        &module,
        "mark_found_proofs",
        false,
        &[&bucket_sizes_gpu, &found_proofs_gpu],
    );

    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor { label: None });

    {
        let mut cpass = encoder.begin_compute_pass(&ComputePassDescriptor::default());
        compute_pipeline.dispatch(
            &mut cpass,
            u32::try_from(NUM_S_BUCKETS).unwrap() / (WORKGROUP_SIZE * S_BUCKETS_PER_INVOCATION),
        );
    }

    encoder.copy_buffer_to_buffer(
        &found_proofs_gpu,
        0,
        &found_proofs_host,
        0,
        found_proofs_host.size(),
    );
    encoder.map_buffer_on_submit(&found_proofs_host, MapMode::Read, .., |r| r.unwrap());

    queue.submit([encoder.finish()]);

    device.poll(PollType::wait_indefinitely()).unwrap();

    let found_proofs = {
        let found_proofs_host_ptr = found_proofs_host
            .get_mapped_range(..)
            .unwrap()
            .as_ptr()
            .cast::<[u8; NUM_S_BUCKETS / usize::cast_from(u8::BITS)]>();
        // SAFETY: The pointer points to correctly initialized and aligned memory
        Box::new(unsafe { *found_proofs_host_ptr })
    };
    found_proofs_host.unmap();

    Some(found_proofs)
}
