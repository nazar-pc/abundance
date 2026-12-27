#[cfg(all(test, not(miri)))]
mod tests;

use crate::shader::constants::{
    MAX_BUCKET_SIZE, NUM_BUCKETS, NUM_CHUNKS, NUM_MATCH_BUCKETS, NUM_S_BUCKETS,
    REDUCED_MATCHES_COUNT, TABLE_1_SIZE,
};
use crate::shader::find_matches_and_compute_f7::{NUM_ELEMENTS_PER_S_BUCKET, ProofTargets};
use crate::shader::find_proofs::PROOF_U32_WORDS;
use crate::shader::mark_found_proofs::FOUND_PROOFS_U32_WORDS;
use crate::shader::types::{Metadata, Position, PositionR};
use crate::shader::{
    compute_f1, find_proofs, hash_proofs, mark_found_proofs, select_proof_targets,
    select_shader_features_limits,
};
use ab_chacha8::{ChaCha8Block, ChaCha8State, block_to_bytes};
use ab_core_primitives::hashes::Blake3Hash;
use ab_core_primitives::pieces::{PieceOffset, Record};
use ab_core_primitives::pos::{PosProof, PosSeed};
use ab_core_primitives::sectors::SectorId;
use ab_erasure_coding::ErasureCoding;
use ab_farmer_components::plotting::RecordsEncoder;
use ab_farmer_components::sector::{FoundProofs, SectorContentsMap};
use ab_proof_of_space::PosProofs;
use async_lock::Mutex as AsyncMutex;
use cast_as::CastFrom;
use futures::stream::FuturesOrdered;
use futures::{StreamExt, TryStreamExt};
use parking_lot::Mutex;
use rayon::prelude::*;
use rayon::{ThreadPool, ThreadPoolBuilder};
use std::mem::offset_of;
use std::num::NonZeroU8;
use std::simd::Simd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{fmt, iter};
use tracing::{debug, warn};
use triomphe::Arc;
use wgpu::{
    AdapterInfo, Backend, BackendOptions, Backends, BindGroup, BindGroupDescriptor, BindGroupEntry,
    BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingType, Buffer, BufferAddress,
    BufferAsyncError, BufferBindingType, BufferDescriptor, BufferUsages, CommandEncoderDescriptor,
    ComputePassDescriptor, ComputePipeline, ComputePipelineDescriptor, DeviceDescriptor,
    DeviceType, Instance, InstanceDescriptor, InstanceFlags, MapMode, MapRangeError,
    MemoryBudgetThresholds, PipelineCompilationOptions, PipelineLayoutDescriptor, PollError,
    PollType, Queue, RequestDeviceError, ShaderModule, ShaderRuntimeChecks, ShaderStages,
};

/// Proof creation error
#[derive(Debug, thiserror::Error)]
enum RecordEncodingError {
    /// Too many records
    #[error("Too many records: {0}")]
    TooManyRecords(usize),
    /// Proof creation failed previously and the device is now considered broken
    #[error("Proof creation failed previously and the device is now considered broken")]
    DeviceBroken,
    /// Failed to map buffer
    #[error("Failed to map buffer: {0}")]
    BufferMapping(#[from] BufferAsyncError),
    /// Failed to get mapped buffer range
    #[error("Failed to get mapped buffer range: {0}")]
    MapRangeError(#[from] MapRangeError),
    /// Poll error
    #[error("Poll error: {0}")]
    DevicePoll(#[from] PollError),
}

/// Results of proof creation that are necessary to encode a record
#[derive(Debug)]
#[repr(C)]
struct ProofHashes {
    /// S-buckets at which proofs were found, there are usually more than [`Record::NUM_CHUNKS`] of
    /// them
    found_proofs: FoundProofs,
    /// Hashes of proofs for the first s-buckets that correspond to set bits of `found_proofs`,
    /// without gaps.
    ///
    /// If there are fewer set bits than hashes, then contents of the rest of hashes is arbitrary.
    hashes: [Blake3Hash; NUM_CHUNKS],
}

const {
    assert!(size_of::<FoundProofs>() == size_of::<[u32; FOUND_PROOFS_U32_WORDS]>());
    assert!(PosProof::SIZE == size_of::<[u32; PROOF_U32_WORDS]>());
}

struct ProofHashesWrapper<'a> {
    proof_hashes: &'a ProofHashes,
    proof_hashes_host: &'a Buffer,
}

impl Drop for ProofHashesWrapper<'_> {
    fn drop(&mut self) {
        self.proof_hashes_host.unmap();
    }
}

/// Wrapper data structure encapsulating a single compatible device
#[derive(Clone)]
pub struct Device {
    id: u32,
    devices: Vec<(wgpu::Device, Queue, ShaderModule)>,
    adapter_info: AdapterInfo,
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Device")
            .field("id", &self.id)
            .field("name", &self.adapter_info.name)
            .field("device_type", &self.adapter_info.device_type)
            .field("driver", &self.adapter_info.driver)
            .field("driver_info", &self.adapter_info.driver_info)
            .field("backend", &self.adapter_info.backend)
            .finish_non_exhaustive()
    }
}

impl Device {
    /// Returns [`Device`] for each available device
    pub async fn enumerate<NOQ>(number_of_queues: NOQ) -> Vec<Self>
    where
        NOQ: Fn(DeviceType) -> NonZeroU8,
    {
        let backends = Backends::from_env().unwrap_or(Backends::METAL | Backends::VULKAN);
        let instance = Instance::new(InstanceDescriptor {
            backends,
            flags: if cfg!(debug_assertions) {
                InstanceFlags::debugging().with_env()
            } else {
                InstanceFlags::from_env_or_default()
            },
            memory_budget_thresholds: MemoryBudgetThresholds::default(),
            backend_options: BackendOptions::from_env_or_default(),
            display: None,
        });

        let adapters = instance.enumerate_adapters(backends).await;
        let number_of_queues = &number_of_queues;

        adapters
            .into_iter()
            .zip(0..)
            .map(|(adapter, id)| async move {
                let adapter_info = adapter.get_info();

                let (shader, required_features, required_limits) =
                    if let Some((shader, required_features, required_limits)) =
                        select_shader_features_limits(&adapter)
                    {
                        debug!(
                            %id,
                            adapter_info = ?adapter_info,
                            "Compatible adapter found"
                        );

                        (shader, required_features, required_limits)
                    } else {
                        debug!(
                            %id,
                            adapter_info = ?adapter_info,
                            "Incompatible adapter found"
                        );

                        return None;
                    };

                // TODO: creation of multiple devices is a workaround for lack of support for
                //  multiple queues: https://github.com/gfx-rs/wgpu/issues/1066
                let devices = iter::repeat_with(|| async {
                    let (device, queue) = adapter
                        .request_device(&DeviceDescriptor {
                            label: None,
                            required_features,
                            required_limits: required_limits.clone(),
                            ..DeviceDescriptor::default()
                        })
                        .await
                        .inspect_err(|error| {
                            warn!(%id, ?adapter_info, %error, "Failed to request the device");
                        })?;
                    let module = if cfg!(debug_assertions) {
                        device.create_shader_module(shader.clone())
                    } else {
                        // SAFETY: The shader is trusted, individual tests include correctness
                        // checks and debug builds of this crate too only release version skips
                        // checks for better runtime performance
                        unsafe {
                            device.create_shader_module_trusted(
                                shader.clone(),
                                ShaderRuntimeChecks::unchecked(),
                            )
                        }
                    };

                    Ok::<_, RequestDeviceError>((device, queue, module))
                })
                .take(usize::from(
                    number_of_queues(adapter_info.device_type).get(),
                ))
                .collect::<FuturesOrdered<_>>()
                .try_collect::<Vec<_>>()
                .await
                .ok()?;

                Some(Self {
                    id,
                    devices,
                    adapter_info,
                })
            })
            .collect::<FuturesOrdered<_>>()
            .filter_map(|device| async move { device })
            .collect()
            .await
    }

    /// Gpu ID
    pub fn id(&self) -> u32 {
        self.id
    }

    /// Device name
    pub fn name(&self) -> &str {
        &self.adapter_info.name
    }

    /// Device type
    pub fn device_type(&self) -> DeviceType {
        self.adapter_info.device_type
    }

    /// Driver
    pub fn driver(&self) -> &str {
        &self.adapter_info.driver
    }

    /// Driver info
    pub fn driver_info(&self) -> &str {
        &self.adapter_info.driver_info
    }

    /// Backend
    pub fn backend(&self) -> Backend {
        self.adapter_info.backend
    }

    pub fn instantiate(
        &self,
        erasure_coding: ErasureCoding,
        global_mutex: Arc<AsyncMutex<()>>,
    ) -> anyhow::Result<GpuRecordsEncoder> {
        GpuRecordsEncoder::new(
            self.id,
            self.devices.clone(),
            self.adapter_info.clone(),
            erasure_coding,
            global_mutex,
        )
    }
}

pub struct GpuRecordsEncoder {
    id: u32,
    /// Encoder instances with a buffer for parity chunks of the record they are encoding, which is
    /// allocated just once since every record overwrites all parity chunks
    instances: Vec<Mutex<(GpuRecordsEncoderInstance, Box<Record>)>>,
    thread_pool: ThreadPool,
    adapter_info: AdapterInfo,
    erasure_coding: ErasureCoding,
    global_mutex: Arc<AsyncMutex<()>>,
}

impl fmt::Debug for GpuRecordsEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GpuRecordsEncoder")
            .field("id", &self.id)
            .field("name", &self.adapter_info.name)
            .field("device_type", &self.adapter_info.device_type)
            .field("driver", &self.adapter_info.driver)
            .field("driver_info", &self.adapter_info.driver_info)
            .field("backend", &self.adapter_info.backend)
            .finish_non_exhaustive()
    }
}

impl RecordsEncoder for GpuRecordsEncoder {
    // TODO: Run more than one encoding per device concurrently
    fn encode_records(
        &mut self,
        sector_id: &SectorId,
        records: &mut [Record],
        abort_early: &AtomicBool,
    ) -> anyhow::Result<SectorContentsMap> {
        let mut sector_contents_map = SectorContentsMap::new(
            u16::try_from(records.len())
                .map_err(|_error| RecordEncodingError::TooManyRecords(records.len()))?,
        );

        let maybe_error = self.thread_pool.install(|| {
            records
                .par_iter_mut()
                .zip(sector_contents_map.iter_record_chunks_used_mut())
                .enumerate()
                .find_map_any(|(piece_offset, (record, record_chunks_used))| {
                    // Take mutex briefly to make sure encoding is allowed right now
                    self.global_mutex.lock_blocking();

                    let thread_index = rayon::current_thread_index().unwrap_or_default();
                    let mut instance = self.instances[thread_index]
                        .try_lock()
                        .expect("1:1 mapping between threads and devices; qed");
                    let (encoder_instance, parity_record_chunks) = &mut *instance;

                    // TODO: Do erasure coding on the GPU
                    // Erasure code source record chunks
                    self.erasure_coding
                        .extend(record, parity_record_chunks)
                        .expect("Statically guaranteed valid inputs; qed");

                    if abort_early.load(Ordering::Relaxed) {
                        return None;
                    }
                    let seed = sector_id.derive_evaluation_seed(PieceOffset::from(
                        u16::try_from(piece_offset)
                            .expect("Number of records was checked to fit into `u16` above; qed"),
                    ));
                    let proof_hashes = match encoder_instance.create_proofs(&seed) {
                        Ok(proof_hashes) => proof_hashes,
                        Err(error) => {
                            return Some(error);
                        }
                    };
                    let proof_hashes = proof_hashes.proof_hashes;

                    encode_record(
                        record,
                        parity_record_chunks,
                        &proof_hashes.found_proofs,
                        &proof_hashes.hashes,
                        record_chunks_used,
                    );

                    None
                })
        });

        if let Some(error) = maybe_error {
            return Err(error.into());
        }

        Ok(sector_contents_map)
    }
}

/// Encode record chunks with proofs created on the GPU and store which s-buckets were used.
///
/// `proof_hashes` contains hashes of proofs for the first s-buckets that have them according to
/// `found_proofs`, without gaps. The first [`Record::NUM_CHUNKS`] are used. Very rarely there are
/// fewer, then the first s-buckets without a proof are used with [`PosProofs::PLACEHOLDER_PROOF`]
/// instead, the same way as on CPU.
// TODO: Record encoding on the GPU
fn encode_record(
    record: &mut Record,
    parity_record_chunks: &Record,
    found_proofs: &FoundProofs,
    proof_hashes: &[Blake3Hash; NUM_CHUNKS],
    record_chunks_used: &mut FoundProofs,
) {
    let num_found_proofs = found_proofs
        .iter()
        .map(|&found_proofs| usize::cast_from(found_proofs.count_ones()))
        .sum::<usize>();
    let mut num_placeholder_proofs = Record::NUM_CHUNKS.saturating_sub(num_found_proofs);

    *record_chunks_used = *found_proofs;

    let placeholder_proof_hash = PosProof::from(PosProofs::PLACEHOLDER_PROOF).hash();
    let mut proof_hashes = proof_hashes.iter();
    let mut num_used_proofs = 0_usize;
    for (s_buckets, record_chunks_used) in (0..Record::NUM_S_BUCKETS)
        .array_chunks::<{ usize::cast_from(u8::BITS) }>()
        .zip(record_chunks_used)
    {
        for (proof_offset, s_bucket) in s_buckets.into_iter().enumerate() {
            if num_used_proofs == Record::NUM_CHUNKS {
                // Enough proofs collected, clear the rest of the bits
                *record_chunks_used &= !(u8::MAX << proof_offset);
                break;
            }

            let proof_hash = if (*record_chunks_used & (1 << proof_offset)) != 0 {
                proof_hashes
                    .next()
                    .expect("There are as many proof hashes as record chunks; qed")
            } else if let Some(remaining) = num_placeholder_proofs.checked_sub(1) {
                num_placeholder_proofs = remaining;
                *record_chunks_used |= 1 << proof_offset;
                &placeholder_proof_hash
            } else {
                continue;
            };

            let record_chunk = if s_bucket < Record::NUM_CHUNKS {
                record[s_bucket]
            } else {
                parity_record_chunks[s_bucket - Record::NUM_CHUNKS]
            };

            record[num_used_proofs] =
                (Simd::from(record_chunk) ^ Simd::from(**proof_hash)).to_array();
            num_used_proofs += 1;
        }
    }
}

impl GpuRecordsEncoder {
    fn new(
        id: u32,
        devices: Vec<(wgpu::Device, Queue, ShaderModule)>,
        adapter_info: AdapterInfo,
        erasure_coding: ErasureCoding,
        global_mutex: Arc<AsyncMutex<()>>,
    ) -> anyhow::Result<Self> {
        let thread_pool = ThreadPoolBuilder::new()
            .thread_name(move |thread_index| format!("pos-gpu-{id}.{thread_index}"))
            .num_threads(devices.len())
            .build()?;

        Ok(Self {
            id,
            instances: devices
                .into_iter()
                .map(|(device, queue, module)| {
                    Mutex::new((
                        GpuRecordsEncoderInstance::new(device, queue, module),
                        Record::new_boxed(),
                    ))
                })
                .collect(),
            thread_pool,
            adapter_info,
            erasure_coding,
            global_mutex,
        })
    }
}

struct GpuRecordsEncoderInstance {
    device: wgpu::Device,
    queue: Queue,
    mapping_error: Arc<Mutex<Option<BufferAsyncError>>>,
    tainted: bool,
    initial_state_host: Buffer,
    initial_state_gpu: Buffer,
    found_proofs_gpu: Buffer,
    proof_hashes_gpu: Buffer,
    proof_hashes_host: Buffer,
    bind_group_compute_f1: BindGroup,
    compute_pipeline_compute_f1: ComputePipeline,
    bind_group_sort_buckets: BindGroup,
    compute_pipeline_sort_buckets: ComputePipeline,
    bind_group_find_matches_and_compute_f2: BindGroup,
    compute_pipeline_find_matches_and_compute_f2: ComputePipeline,
    bind_group_find_matches_and_compute_f3: BindGroup,
    compute_pipeline_find_matches_and_compute_f3: ComputePipeline,
    bind_group_find_matches_and_compute_f4: BindGroup,
    compute_pipeline_find_matches_and_compute_f4: ComputePipeline,
    bind_group_find_matches_and_compute_f5: BindGroup,
    compute_pipeline_find_matches_and_compute_f5: ComputePipeline,
    bind_group_find_matches_and_compute_f6: BindGroup,
    compute_pipeline_find_matches_and_compute_f6: ComputePipeline,
    bind_group_find_matches_and_compute_f7: BindGroup,
    compute_pipeline_find_matches_and_compute_f7: ComputePipeline,
    bind_group_mark_found_proofs: BindGroup,
    compute_pipeline_mark_found_proofs: ComputePipeline,
    bind_group_select_proof_targets: BindGroup,
    compute_pipeline_select_proof_targets: ComputePipeline,
    bind_group_find_proofs: BindGroup,
    compute_pipeline_find_proofs: ComputePipeline,
    bind_group_hash_proofs: BindGroup,
    compute_pipeline_hash_proofs: ComputePipeline,
}

impl GpuRecordsEncoderInstance {
    fn new(device: wgpu::Device, queue: Queue, module: ShaderModule) -> Self {
        let initial_state_host = device.create_buffer(&BufferDescriptor {
            label: Some("initial_state_host"),
            size: BufferAddress::cast_from(size_of::<ChaCha8Block>()),
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });

        let initial_state_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("initial_state_gpu"),
            size: initial_state_host.size(),
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bucket_sizes_gpu_buffer_size =
            BufferAddress::cast_from(size_of::<[u32; NUM_BUCKETS]>());
        let table_6_proof_targets_sizes_gpu_buffer_size =
            BufferAddress::cast_from(size_of::<[u32; NUM_S_BUCKETS]>());
        // TODO: Sizes are excessive, for `bucket_sizes_gpu` are less than `u16` and could use SWAR
        //  approach for storing bucket sizes. Similarly, `table_6_proof_targets_sizes_gpu` sizes
        //  are less than `u8` and could use SWAR too with even higher compression ratio
        let bucket_sizes_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("bucket_sizes_gpu"),
            size: bucket_sizes_gpu_buffer_size.max(table_6_proof_targets_sizes_gpu_buffer_size),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        // Reuse the same buffer as `bucket_sizes_gpu`, they are not overlapping in use
        let table_6_proof_targets_sizes_gpu = bucket_sizes_gpu.clone();

        let buckets_gpu_buffer_size =
            BufferAddress::cast_from(size_of::<[[PositionR; MAX_BUCKET_SIZE]; NUM_BUCKETS]>());
        let proofs_gpu_buffer_size =
            BufferAddress::cast_from(size_of::<[[u32; PROOF_U32_WORDS]; NUM_CHUNKS]>());
        let buckets_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("buckets_gpu"),
            size: buckets_gpu_buffer_size.max(proofs_gpu_buffer_size),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        // Reuse the same buffer as `buckets_gpu`, they are not overlapping in use
        let proofs_gpu = buckets_gpu.clone();

        let proof_hashes_gpu_buffer_size =
            BufferAddress::cast_from(size_of::<[Blake3Hash; NUM_CHUNKS]>());
        let sorted_buckets_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("sorted_buckets_gpu"),
            size: buckets_gpu_buffer_size.max(proof_hashes_gpu_buffer_size),
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        // Reuse the same buffer as `sorted_buckets_gpu`, they are not overlapping in use
        let proof_hashes_gpu = sorted_buckets_gpu.clone();

        let positions_f2_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("positions_f2_gpu"),
            size: BufferAddress::cast_from(size_of::<
                [[[Position; 2]; REDUCED_MATCHES_COUNT]; NUM_MATCH_BUCKETS],
            >()),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let positions_f3_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("positions_f3_gpu"),
            size: positions_f2_gpu.size(),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let positions_f4_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("positions_f4_gpu"),
            size: positions_f2_gpu.size(),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let positions_f5_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("positions_f5_gpu"),
            size: positions_f2_gpu.size(),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let positions_f6_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("positions_f6_gpu"),
            size: positions_f2_gpu.size(),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let metadatas_gpu_buffer_size = BufferAddress::cast_from(size_of::<
            [[Metadata; REDUCED_MATCHES_COUNT]; NUM_MATCH_BUCKETS],
        >());
        let table_6_proof_targets_gpu_buffer_size = BufferAddress::cast_from(size_of::<
            [[ProofTargets; NUM_ELEMENTS_PER_S_BUCKET]; NUM_S_BUCKETS],
        >());
        let metadatas_a_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("metadatas_a_gpu"),
            size: metadatas_gpu_buffer_size.max(table_6_proof_targets_gpu_buffer_size),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        // Reuse the same buffer as `metadatas_a_gpu`, they are not overlapping in use
        let table_6_proof_targets_gpu = metadatas_a_gpu.clone();

        let metadatas_b_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("metadatas_b_gpu"),
            size: metadatas_gpu_buffer_size,
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let found_proofs_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("found_proofs_gpu"),
            size: BufferAddress::cast_from(size_of::<FoundProofs>()),
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });

        let proof_hashes_host = device.create_buffer(&BufferDescriptor {
            label: Some("proof_hashes_host"),
            size: BufferAddress::cast_from(size_of::<ProofHashes>()),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (bind_group_compute_f1, compute_pipeline_compute_f1) =
            bind_group_and_pipeline_compute_f1(
                &device,
                &module,
                &initial_state_gpu,
                &bucket_sizes_gpu,
                &buckets_gpu,
            );
        let (bind_group_sort_buckets, compute_pipeline_sort_buckets) =
            bind_group_and_pipeline_sort_buckets(
                &device,
                &module,
                &bucket_sizes_gpu,
                &buckets_gpu,
                &sorted_buckets_gpu,
            );

        let (bind_group_find_matches_and_compute_f2, compute_pipeline_find_matches_and_compute_f2) =
            bind_group_and_pipeline_find_matches_and_compute_f2(
                &device,
                &module,
                &sorted_buckets_gpu,
                &bucket_sizes_gpu,
                &buckets_gpu,
                &positions_f2_gpu,
            );

        let (bind_group_find_matches_and_compute_f3, compute_pipeline_find_matches_and_compute_f3) =
            bind_group_and_pipeline_find_matches_and_compute_fn::<3>(
                &device,
                &module,
                &sorted_buckets_gpu,
                // Metadata of the second table is derived from its positions
                &positions_f2_gpu,
                &bucket_sizes_gpu,
                &buckets_gpu,
                &positions_f3_gpu,
                &metadatas_a_gpu,
            );

        let (bind_group_find_matches_and_compute_f4, compute_pipeline_find_matches_and_compute_f4) =
            bind_group_and_pipeline_find_matches_and_compute_fn::<4>(
                &device,
                &module,
                &sorted_buckets_gpu,
                &metadatas_a_gpu,
                &bucket_sizes_gpu,
                &buckets_gpu,
                &positions_f4_gpu,
                &metadatas_b_gpu,
            );

        let (bind_group_find_matches_and_compute_f5, compute_pipeline_find_matches_and_compute_f5) =
            bind_group_and_pipeline_find_matches_and_compute_fn::<5>(
                &device,
                &module,
                &sorted_buckets_gpu,
                &metadatas_b_gpu,
                &bucket_sizes_gpu,
                &buckets_gpu,
                &positions_f5_gpu,
                &metadatas_a_gpu,
            );

        let (bind_group_find_matches_and_compute_f6, compute_pipeline_find_matches_and_compute_f6) =
            bind_group_and_pipeline_find_matches_and_compute_fn::<6>(
                &device,
                &module,
                &sorted_buckets_gpu,
                &metadatas_a_gpu,
                &bucket_sizes_gpu,
                &buckets_gpu,
                &positions_f6_gpu,
                &metadatas_b_gpu,
            );

        let (bind_group_find_matches_and_compute_f7, compute_pipeline_find_matches_and_compute_f7) =
            bind_group_and_pipeline_find_matches_and_compute_f7(
                &device,
                &module,
                &sorted_buckets_gpu,
                &metadatas_b_gpu,
                &table_6_proof_targets_sizes_gpu,
                &table_6_proof_targets_gpu,
            );

        // Can't reuse other buffers, elements that are not overwritten must still have valid
        // positions
        let proof_targets_gpu = device.create_buffer(&BufferDescriptor {
            label: Some("proof_targets_gpu"),
            size: BufferAddress::cast_from(size_of::<[[Position; 2]; NUM_CHUNKS]>()),
            usage: BufferUsages::STORAGE,
            mapped_at_creation: false,
        });

        let (bind_group_mark_found_proofs, compute_pipeline_mark_found_proofs) =
            bind_group_and_pipeline_mark_found_proofs(
                &device,
                &module,
                &table_6_proof_targets_sizes_gpu,
                &found_proofs_gpu,
            );

        let (bind_group_select_proof_targets, compute_pipeline_select_proof_targets) =
            bind_group_and_pipeline_select_proof_targets(
                &device,
                &module,
                &table_6_proof_targets_sizes_gpu,
                &table_6_proof_targets_gpu,
                &found_proofs_gpu,
                &proof_targets_gpu,
            );

        let (bind_group_find_proofs, compute_pipeline_find_proofs) =
            bind_group_and_pipeline_find_proofs(
                &device,
                &module,
                &positions_f2_gpu,
                &positions_f3_gpu,
                &positions_f4_gpu,
                &positions_f5_gpu,
                &positions_f6_gpu,
                &proof_targets_gpu,
                &proofs_gpu,
            );

        let (bind_group_hash_proofs, compute_pipeline_hash_proofs) =
            bind_group_and_pipeline_hash_proofs(&device, &module, &proofs_gpu, &proof_hashes_gpu);

        Self {
            device,
            queue,
            mapping_error: Arc::new(Mutex::new(None)),
            tainted: false,
            initial_state_host,
            initial_state_gpu,
            found_proofs_gpu,
            proof_hashes_gpu,
            proof_hashes_host,
            bind_group_compute_f1,
            compute_pipeline_compute_f1,
            bind_group_sort_buckets,
            compute_pipeline_sort_buckets,
            bind_group_find_matches_and_compute_f2,
            compute_pipeline_find_matches_and_compute_f2,
            bind_group_find_matches_and_compute_f3,
            compute_pipeline_find_matches_and_compute_f3,
            bind_group_find_matches_and_compute_f4,
            compute_pipeline_find_matches_and_compute_f4,
            bind_group_find_matches_and_compute_f5,
            compute_pipeline_find_matches_and_compute_f5,
            bind_group_find_matches_and_compute_f6,
            compute_pipeline_find_matches_and_compute_f6,
            bind_group_find_matches_and_compute_f7,
            compute_pipeline_find_matches_and_compute_f7,
            bind_group_mark_found_proofs,
            compute_pipeline_mark_found_proofs,
            bind_group_select_proof_targets,
            compute_pipeline_select_proof_targets,
            bind_group_find_proofs,
            compute_pipeline_find_proofs,
            bind_group_hash_proofs,
            compute_pipeline_hash_proofs,
        }
    }

    fn create_proofs(
        &mut self,
        seed: &PosSeed,
    ) -> Result<ProofHashesWrapper<'_>, RecordEncodingError> {
        if self.tainted {
            return Err(RecordEncodingError::DeviceBroken);
        }
        self.tainted = true;

        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("create_proofs"),
            });

        // Mapped initially and re-mapped at the end of the computation
        self.initial_state_host
            .get_mapped_range_mut(..)?
            .copy_from_slice(&block_to_bytes(
                &ChaCha8State::init(seed, &[0; _]).to_repr(),
            ));
        self.initial_state_host.unmap();

        encoder.copy_buffer_to_buffer(
            &self.initial_state_host,
            0,
            &self.initial_state_gpu,
            0,
            self.initial_state_host.size(),
        );

        {
            let mut cpass = encoder.begin_compute_pass(&ComputePassDescriptor {
                label: Some("create_proofs"),
                timestamp_writes: None,
            });

            cpass.set_bind_group(0, &self.bind_group_compute_f1, &[]);
            cpass.set_pipeline(&self.compute_pipeline_compute_f1);
            cpass.dispatch_workgroups(
                TABLE_1_SIZE
                    .div_ceil(compute_f1::WORKGROUP_SIZE * compute_f1::ELEMENTS_PER_INVOCATION),
                1,
                1,
            );

            cpass.set_bind_group(0, &self.bind_group_sort_buckets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_sort_buckets);
            cpass.dispatch_workgroups(const { NUM_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_find_matches_and_compute_f2, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_matches_and_compute_f2);
            cpass.dispatch_workgroups(const { NUM_MATCH_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_sort_buckets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_sort_buckets);
            cpass.dispatch_workgroups(const { NUM_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_find_matches_and_compute_f3, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_matches_and_compute_f3);
            cpass.dispatch_workgroups(const { NUM_MATCH_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_sort_buckets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_sort_buckets);
            cpass.dispatch_workgroups(const { NUM_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_find_matches_and_compute_f4, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_matches_and_compute_f4);
            cpass.dispatch_workgroups(const { NUM_MATCH_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_sort_buckets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_sort_buckets);
            cpass.dispatch_workgroups(const { NUM_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_find_matches_and_compute_f5, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_matches_and_compute_f5);
            cpass.dispatch_workgroups(const { NUM_MATCH_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_sort_buckets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_sort_buckets);
            cpass.dispatch_workgroups(const { NUM_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_find_matches_and_compute_f6, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_matches_and_compute_f6);
            cpass.dispatch_workgroups(const { NUM_MATCH_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_sort_buckets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_sort_buckets);
            cpass.dispatch_workgroups(const { NUM_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_find_matches_and_compute_f7, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_matches_and_compute_f7);
            cpass.dispatch_workgroups(const { NUM_MATCH_BUCKETS.strict_cast() }, 1, 1);

            cpass.set_bind_group(0, &self.bind_group_mark_found_proofs, &[]);
            cpass.set_pipeline(&self.compute_pipeline_mark_found_proofs);
            cpass.dispatch_workgroups(
                const { NUM_S_BUCKETS.strict_cast::<u32>() }
                    / (mark_found_proofs::WORKGROUP_SIZE
                        * mark_found_proofs::S_BUCKETS_PER_INVOCATION),
                1,
                1,
            );

            cpass.set_bind_group(0, &self.bind_group_select_proof_targets, &[]);
            cpass.set_pipeline(&self.compute_pipeline_select_proof_targets);
            cpass.dispatch_workgroups(
                const { NUM_S_BUCKETS.strict_cast::<u32>() } / select_proof_targets::WORKGROUP_SIZE,
                1,
                1,
            );

            cpass.set_bind_group(0, &self.bind_group_find_proofs, &[]);
            cpass.set_pipeline(&self.compute_pipeline_find_proofs);
            cpass.dispatch_workgroups(
                const { NUM_CHUNKS.strict_cast::<u32>() } / find_proofs::WORKGROUP_SIZE,
                1,
                1,
            );

            cpass.set_bind_group(0, &self.bind_group_hash_proofs, &[]);
            cpass.set_pipeline(&self.compute_pipeline_hash_proofs);
            cpass.dispatch_workgroups(
                const { NUM_CHUNKS.strict_cast::<u32>() } / hash_proofs::WORKGROUP_SIZE,
                1,
                1,
            );
        }

        encoder.copy_buffer_to_buffer(
            &self.found_proofs_gpu,
            0,
            &self.proof_hashes_host,
            BufferAddress::cast_from(offset_of!(ProofHashes, found_proofs)),
            self.found_proofs_gpu.size(),
        );
        encoder.copy_buffer_to_buffer(
            &self.proof_hashes_gpu,
            0,
            &self.proof_hashes_host,
            BufferAddress::cast_from(offset_of!(ProofHashes, hashes)),
            BufferAddress::cast_from(size_of::<[Blake3Hash; NUM_CHUNKS]>()),
        );

        // Map initial state for writes for the next iteration
        encoder.map_buffer_on_submit(&self.initial_state_host, MapMode::Write, .., {
            let mapping_error = Arc::clone(&self.mapping_error);

            move |r| {
                if let Err(error) = r {
                    mapping_error.lock().replace(error);
                }
            }
        });
        encoder.map_buffer_on_submit(&self.proof_hashes_host, MapMode::Read, .., {
            let mapping_error = Arc::clone(&self.mapping_error);

            move |r| {
                if let Err(error) = r {
                    mapping_error.lock().replace(error);
                }
            }
        });

        let submission_index = self.queue.submit([encoder.finish()]);

        self.device.poll(PollType::Wait {
            submission_index,
            timeout: None,
        })?;

        if let Some(error) = self.mapping_error.lock().take() {
            return Err(RecordEncodingError::BufferMapping(error));
        }

        let proof_hashes = {
            let proof_hashes_host_ptr = self
                .proof_hashes_host
                .get_mapped_range(..)?
                .as_ptr()
                .cast::<ProofHashes>();
            // SAFETY: Initialized on the GPU
            unsafe { &*proof_hashes_host_ptr }
        };

        self.tainted = false;

        Ok(ProofHashesWrapper {
            proof_hashes,
            proof_hashes_host: &self.proof_hashes_host,
        })
    }
}

fn bind_group_and_pipeline_compute_f1(
    device: &wgpu::Device,
    module: &ShaderModule,
    initial_state_gpu: &Buffer,
    bucket_sizes_gpu: &Buffer,
    buckets_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("compute_f1"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Uniform,
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("compute_f1"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: false,
        },
        cache: None,
        label: Some("compute_f1"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("compute_f1"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("compute_f1"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: initial_state_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: bucket_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: buckets_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

fn bind_group_and_pipeline_sort_buckets(
    device: &wgpu::Device,
    module: &ShaderModule,
    bucket_sizes_gpu: &Buffer,
    buckets_gpu: &Buffer,
    sorted_buckets_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("sort_buckets"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("sort_buckets"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: false,
        },
        cache: None,
        label: Some("sort_buckets"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("sort_buckets"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("sort_buckets"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: bucket_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: sorted_buckets_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

fn bind_group_and_pipeline_find_matches_and_compute_f2(
    device: &wgpu::Device,
    module: &ShaderModule,
    parent_buckets_gpu: &Buffer,
    bucket_sizes_gpu: &Buffer,
    buckets_gpu: &Buffer,
    positions_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("find_matches_and_compute_f2"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 3,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("find_matches_and_compute_f2"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: true,
        },
        cache: None,
        label: Some("find_matches_and_compute_f2"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("find_matches_and_compute_f2"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("find_matches_and_compute_f2"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: parent_buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: bucket_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 3,
                resource: positions_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Both I/O and Vulkan stuff together take a lot of arguments"
)]
fn bind_group_and_pipeline_find_matches_and_compute_fn<const TABLE_NUMBER: u8>(
    device: &wgpu::Device,
    module: &ShaderModule,
    parent_buckets_gpu: &Buffer,
    parent_metadatas_gpu: &Buffer,
    bucket_sizes_gpu: &Buffer,
    buckets_gpu: &Buffer,
    positions_gpu: &Buffer,
    metadatas_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let label = format!("find_matches_and_compute_f{TABLE_NUMBER}");
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some(&label),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 3,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 4,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 5,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some(&label),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: true,
        },
        cache: None,
        label: Some(&label),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some(&format!("find_matches_and_compute_f{TABLE_NUMBER}")),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some(&label),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: parent_buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: parent_metadatas_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: bucket_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 3,
                resource: buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 4,
                resource: positions_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 5,
                resource: metadatas_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

fn bind_group_and_pipeline_find_matches_and_compute_f7(
    device: &wgpu::Device,
    module: &ShaderModule,
    parent_buckets_gpu: &Buffer,
    parent_metadatas_gpu: &Buffer,
    table_6_proof_targets_sizes_gpu: &Buffer,
    table_6_proof_targets_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("find_matches_and_compute_f7"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 3,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("find_matches_and_compute_f7"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: true,
        },
        cache: None,
        label: Some("find_matches_and_compute_f7"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("find_matches_and_compute_f7"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("find_matches_and_compute_f7"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: parent_buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: parent_metadatas_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: table_6_proof_targets_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 3,
                resource: table_6_proof_targets_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

fn bind_group_and_pipeline_mark_found_proofs(
    device: &wgpu::Device,
    module: &ShaderModule,
    bucket_sizes_gpu: &Buffer,
    found_proofs_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("mark_found_proofs"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("mark_found_proofs"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: false,
        },
        cache: None,
        label: Some("mark_found_proofs"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("mark_found_proofs"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("mark_found_proofs"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: bucket_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: found_proofs_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

fn bind_group_and_pipeline_select_proof_targets(
    device: &wgpu::Device,
    module: &ShaderModule,
    bucket_sizes_gpu: &Buffer,
    buckets_gpu: &Buffer,
    found_proofs_gpu: &Buffer,
    proof_targets_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("select_proof_targets"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 3,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("select_proof_targets"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: true,
        },
        cache: None,
        label: Some("select_proof_targets"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("select_proof_targets"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("select_proof_targets"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: bucket_sizes_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: buckets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: found_proofs_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 3,
                resource: proof_targets_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Both I/O and Vulkan stuff together take a lot of arguments"
)]
fn bind_group_and_pipeline_find_proofs(
    device: &wgpu::Device,
    module: &ShaderModule,
    table_2_positions_gpu: &Buffer,
    table_3_positions_gpu: &Buffer,
    table_4_positions_gpu: &Buffer,
    table_5_positions_gpu: &Buffer,
    table_6_positions_gpu: &Buffer,
    proof_targets_gpu: &Buffer,
    proofs_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("find_proofs"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 2,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 3,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 4,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 5,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 6,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("find_proofs"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: false,
        },
        cache: None,
        label: Some("find_proofs"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("find_proofs"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("find_proofs"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: table_2_positions_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: table_3_positions_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 2,
                resource: table_4_positions_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 3,
                resource: table_5_positions_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 4,
                resource: table_6_positions_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 5,
                resource: proof_targets_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 6,
                resource: proofs_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}

fn bind_group_and_pipeline_hash_proofs(
    device: &wgpu::Device,
    module: &ShaderModule,
    proofs_gpu: &Buffer,
    proof_hashes_gpu: &Buffer,
) -> (BindGroup, ComputePipeline) {
    let bind_group_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: Some("hash_proofs"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: true },
                },
            },
            BindGroupLayoutEntry {
                binding: 1,
                count: None,
                visibility: ShaderStages::COMPUTE,
                ty: BindingType::Buffer {
                    has_dynamic_offset: false,
                    min_binding_size: None,
                    ty: BufferBindingType::Storage { read_only: false },
                },
            },
        ],
    });

    let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("hash_proofs"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });

    let compute_pipeline = device.create_compute_pipeline(&ComputePipelineDescriptor {
        compilation_options: PipelineCompilationOptions {
            constants: &[],
            zero_initialize_workgroup_memory: false,
        },
        cache: None,
        label: Some("hash_proofs"),
        layout: Some(&pipeline_layout),
        module,
        entry_point: Some("hash_proofs"),
    });

    let bind_group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("hash_proofs"),
        layout: &bind_group_layout,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: proofs_gpu.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: proof_hashes_gpu.as_entire_binding(),
            },
        ],
    });

    (bind_group, compute_pipeline)
}
