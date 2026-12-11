//! Optional async compute detiling for the background copy worker's BC7 uploads.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{StagedDigest, Staging, ahead::Job, bc7_detile, digest};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    Cpu,
    Gpu,
}

pub(super) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match victory_core::env::var("VICTORY_BC7_BATCH").as_deref() {
        Ok("cpu") => Mode::Cpu,
        Ok("gpu") => Mode::Gpu,
        _ => Mode::Off,
    })
}

pub(crate) fn trace_frame(frame: u64) -> bool {
    mode() != Mode::Off && (800..=1500).contains(&frame)
}

pub(super) fn eligible(staging: &Staging) -> bool {
    !staging.on_demand
        && staging.read != 0
        && !staging.footprints.is_empty()
        && staging
            .footprints
            .iter()
            .all(|f| matches!(f.Footprint.Format.0, 97..=99))
        && bc7_detile::supported(&staging.layout)
}

pub(super) struct Compute {
    queue: ID3D12CommandQueue,
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    frequency: u64,
    pc_frequency: u64,
}

impl Compute {
    pub(super) fn new(device: &ID3D12Device) -> Result<Self> {
        let (root, pipeline) = bc7_detile::pipeline(device)?;
        // SAFETY: ordinary queue creation and property queries.
        unsafe {
            let properties = device.GetCustomHeapProperties(0, D3D12_HEAP_TYPE_DEFAULT);
            ensure!(
                properties.MemoryPoolPreference == D3D12_MEMORY_POOL_L1,
                "BC7 batch needs device-local memory"
            );
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                    ..Default::default()
                })?;
            let frequency = queue.GetTimestampFrequency()?;
            let mut pc_frequency = 0i64;
            windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut pc_frequency);
            ensure!(
                frequency != 0 && pc_frequency > 0,
                "BC7 batch needs GPU and PC timestamps"
            );
            Ok(Self {
                queue,
                root,
                pipeline,
                frequency,
                pc_frequency: pc_frequency as u64,
            })
        }
    }
}

struct Scratch {
    upload: ID3D12Resource,
    upload_at: usize,
    upload_bytes: usize,
    raw: ID3D12Resource,
    raw_bytes: usize,
    output: ID3D12Resource,
    output_bytes: usize,
}

impl Scratch {
    fn new(host: &crate::host::Host, upload: usize, raw: usize, output: usize) -> Result<Self> {
        let (upload_bytes, raw_bytes, output_bytes) = (
            upload.next_power_of_two(),
            raw.next_power_of_two(),
            output.next_power_of_two(),
        );
        let (upload, upload_at) = host
            .upload_buffer(upload_bytes as u64)
            .context("BC7 batch upload buffer")?;
        let default = |bytes, flags| -> Result<ID3D12Resource> {
            let mut buffer = None;
            // SAFETY: creation descriptors and output are live through the call.
            unsafe {
                host.device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_DEFAULT,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: bytes as u64,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        Flags: flags,
                        ..Default::default()
                    },
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )?;
            }
            buffer.context("BC7 batch local buffer")
        };
        Ok(Self {
            upload,
            upload_at: upload_at as usize,
            upload_bytes,
            raw: default(raw_bytes, D3D12_RESOURCE_FLAG_NONE)?,
            raw_bytes,
            output: default(output_bytes, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)?,
            output_bytes,
        })
    }

    fn fits(&self, upload: usize, raw: usize, output: usize) -> bool {
        self.upload_bytes >= upload && self.raw_bytes >= raw && self.output_bytes >= output
    }
}

struct Entry {
    index: usize,
    raw: usize,
    output: usize,
    table: usize,
    plan: Arc<bc7_detile::Plan>,
}

#[derive(Clone, Copy)]
pub(super) struct Filled {
    pub offset: u64,
    pub digest: StagedDigest,
}

pub(super) struct Batch {
    pub output: ID3D12Resource,
    pub filled: Vec<Option<Filled>>,
    frame: u64,
    bytes: usize,
    count: usize,
    prepared_us: u64,
}

pub(super) struct Worker {
    compute: Arc<Compute>,
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    query: ID3D12QueryHeap,
    times: ID3D12Resource,
    scratch: Option<Scratch>,
    snapshot: Vec<u8>,
    plans: BTreeMap<[u32; 6], Arc<bc7_detile::Plan>>,
}

impl Worker {
    pub(super) fn new(host: &crate::host::Host, compute: Arc<Compute>) -> Result<Self> {
        let times = host.read_back_buffer(24).context("BC7 batch timestamps")?;
        // SAFETY: a worker owns its allocator, query heap and completion fence.
        unsafe {
            let device = &host.device;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                &allocator,
                &compute.pipeline,
            )?;
            list.Close()?;
            let mut query = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 3,
                    NodeMask: 0,
                },
                &mut query,
            )?;
            Ok(Self {
                compute,
                allocator,
                list,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                query: query.context("BC7 query heap")?,
                times,
                scratch: None,
                snapshot: Vec::new(),
                plans: BTreeMap::new(),
            })
        }
    }

    pub(super) fn prepare(&mut self, jobs: &[Arc<Job>]) -> Result<Option<Batch>> {
        if jobs
            .iter()
            .filter(|job| eligible(&job.staging))
            .take(2)
            .count()
            < 2
        {
            return Ok(None);
        }
        let started = Instant::now();
        let host = crate::host::host().context("missing render device")?;
        let mut entries = Vec::new();
        let (mut raw_bytes, mut output_bytes, mut table_bytes) = (0usize, 0usize, 0usize);
        for (index, job) in jobs
            .iter()
            .enumerate()
            .filter(|(_, job)| eligible(&job.staging))
        {
            let s = &job.staging;
            let d = s.layout.desc;
            // On a single adapter, these inputs determine the BC7 copy footprints.
            let key = [
                d.width,
                d.height,
                d.mips,
                s.first,
                s.footprints.len() as u32,
                d.swizzle.0,
            ];
            let plan = if let Some(plan) = self.plans.get(&key) {
                plan.clone()
            } else {
                let Ok(plan) = bc7_detile::Plan::new(
                    &s.layout,
                    s.first,
                    &s.footprints,
                    s.read,
                    s.bytes as usize,
                ) else {
                    continue;
                };
                let plan = Arc::new(plan);
                self.plans.insert(key, plan.clone());
                plan
            };
            let raw = raw_bytes.next_multiple_of(16);
            let output =
                output_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT as usize);
            let table = table_bytes;
            raw_bytes = raw + s.read;
            output_bytes = output + s.bytes as usize;
            table_bytes += plan.offsets.len() * size_of::<u32>();
            entries.push(Entry {
                index,
                raw,
                output,
                table,
                plan,
            });
        }
        if entries.len() < 2 {
            return Ok(None);
        }
        let table_start = raw_bytes.next_multiple_of(16);
        let upload_bytes = table_start + table_bytes;
        if self
            .scratch
            .as_ref()
            .is_none_or(|s| !s.fits(upload_bytes, raw_bytes, output_bytes))
        {
            if !crate::residency::allow_staging_growth(false) {
                return Ok(None);
            }
            self.scratch = Some(Scratch::new(host, upload_bytes, raw_bytes, output_bytes)?);
        }
        let scratch = self
            .scratch
            .as_ref()
            .context("missing BC7 scratch buffers")?;
        let mut filled = vec![None; jobs.len()];
        let mut count = 0;
        for entry in &entries {
            let staging = &jobs[entry.index].staging;
            self.snapshot.resize(staging.read, 0);
            if !crate::host::read_into(staging.memory, &mut self.snapshot) {
                continue;
            }
            // SAFETY: the entry's ranges are disjoint within the mapped upload resource.
            // The previous copy fence was waited for before reusing this worker's buffers.
            unsafe {
                let upload = scratch.upload_at as *mut u8;
                std::ptr::copy_nonoverlapping(
                    self.snapshot.as_ptr(),
                    upload.add(entry.raw),
                    staging.read,
                );
                std::ptr::copy_nonoverlapping(
                    entry.plan.offsets.as_ptr(),
                    upload.add(table_start + entry.table).cast(),
                    entry.plan.offsets.len(),
                );
            }
            filled[entry.index] = Some(Filled {
                offset: entry.output as u64,
                digest: StagedDigest::Whole(digest(&self.snapshot)),
            });
            count += 1;
        }
        if count < 2 {
            return Ok(None);
        }
        // SAFETY: the copy fence of the previous batch covered the compute work;
        // this worker owns the allocator and all buffers referenced by the list.
        unsafe {
            self.allocator.Reset()?;
            self.list.Reset(&self.allocator, &self.compute.pipeline)?;
            self.list
                .EndQuery(&self.query, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            self.list
                .CopyBufferRegion(&scratch.raw, 0, &scratch.upload, 0, raw_bytes as u64);
            self.list.ResourceBarrier(&[crate::host::transition(
                &scratch.raw,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            self.list.SetComputeRootSignature(&self.compute.root);
            let input = scratch.raw.GetGPUVirtualAddress();
            let output = scratch.output.GetGPUVirtualAddress();
            let tables = scratch.upload.GetGPUVirtualAddress() + table_start as u64;
            self.list
                .EndQuery(&self.query, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            for entry in entries.iter().filter(|e| filled[e.index].is_some()) {
                self.list
                    .SetComputeRootShaderResourceView(1, input + entry.raw as u64);
                self.list
                    .SetComputeRootShaderResourceView(2, tables + entry.table as u64);
                self.list
                    .SetComputeRootUnorderedAccessView(3, output + entry.output as u64);
                bc7_detile::dispatch(&self.list, &entry.plan.constants);
            }
            self.list
                .EndQuery(&self.query, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            self.list.ResourceBarrier(&[crate::host::transition(
                &scratch.output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
            self.list.ResolveQueryData(
                &self.query,
                D3D12_QUERY_TYPE_TIMESTAMP,
                0,
                3,
                &self.times,
                0,
            );
            self.list.Close()?;
        }
        Ok(Some(Batch {
            output: scratch.output.clone(),
            filled,
            frame: crate::frame::current(),
            bytes: raw_bytes,
            count,
            prepared_us: started.elapsed().as_micros() as u64,
        }))
    }

    /// Send compute work without a CPU wait. The copy queue can await the fence from its own timeline.
    pub(super) fn submit(&self, value: u64) -> windows::core::Result<()> {
        // SAFETY: the closed list retains its resources through the following copy fence.
        unsafe {
            crate::host::before_send(&self.compute.queue);
            self.compute
                .queue
                .ExecuteCommandLists(&[Some(self.list.cast()?)]);
            self.compute.queue.Signal(&self.fence, value)
        }
    }

    pub(super) fn wait_on(
        &self,
        copy: &ID3D12CommandQueue,
        value: u64,
    ) -> windows::core::Result<()> {
        // SAFETY: the compute queue signals this value independently of the copy queue.
        unsafe { copy.Wait(&self.fence, value) }
    }

    pub(super) fn wait(&self, value: u64) -> windows::core::Result<()> {
        // SAFETY: the compute queue has already been asked to signal value.
        unsafe {
            self.fence
                .SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())
        }
    }

    pub(super) fn report(&self, batch: &Batch) -> windows::core::Result<()> {
        let (mut card, mut pc) = (0, 0);
        let mut address = std::ptr::null_mut();
        // SAFETY: the copy fence has completed, so the query results are available.
        let [first, dispatch, end] = unsafe {
            self.compute.queue.GetClockCalibration(&mut card, &mut pc)?;
            self.times.Map(
                0,
                Some(&D3D12_RANGE { Begin: 0, End: 24 }),
                Some(&mut address),
            )?;
            let values = address.cast::<[u64; 3]>().read_unaligned();
            self.times.Unmap(0, Some(&D3D12_RANGE::default()));
            values
        };
        let clock = |tick| {
            (pc as f64
                + (tick as f64 - card as f64) * self.compute.pc_frequency as f64
                    / self.compute.frequency as f64) as u64
        };
        let micros = |ticks| ticks as f64 * 1e6 / self.compute.frequency as f64;
        if first > 0 && dispatch >= first && end > dispatch {
            tracing::info!(target: "victory_gpu::host", frame = batch.frame, textures = batch.count, bytes = batch.bytes,
                prep_us = batch.prepared_us, local_copy_us = micros(dispatch - first), dispatch_us = micros(end - dispatch),
                qpc_start = clock(dispatch), qpc_end = clock(end), "BC7 batch dispatch");
        }
        Ok(())
    }
}
