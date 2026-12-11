//! One watched BC7 texture, with separate compute and graphics queues.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use victory_formats::texture::Layout;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_BC7_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;

use super::{Staging, bc7_detile};

pub(super) fn observe(staging: &Staging, tiled: &[u8]) {
    static ON: OnceLock<bool> = OnceLock::new();
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !*ON.get_or_init(|| crate::switch::on("VICTORY_BC7_DETILE_PROBE"))
        || STARTED.load(Ordering::Relaxed)
        || !staging
            .footprints
            .first()
            .is_some_and(|f| matches!(f.Footprint.Format.0, 97..=99))
        || !super::stream_trace::watched_texture(staging)
    {
        return;
    }
    let Some(host) = crate::host::host() else {
        return;
    };
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let (layout, bytes, device) = (staging.layout.clone(), tiled.to_vec(), host.device.clone());
    let (serial, frame) = (staging.serial, crate::frame::current());
    if let Err(error) = std::thread::Builder::new()
        .name("bc7-detile-probe".into())
        .spawn(move || {
            if let Err(error) = run(&device, &layout, &bytes, serial, frame) {
                tracing::error!(%error, serial, frame, "BC7 detile probe failed");
            }
        })
    {
        tracing::error!(%error, serial, frame, "BC7 detile probe could not start");
    }
}

struct UploadPlan {
    footprints: Vec<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>,
    offsets: Vec<u32>,
    constants: Vec<[u32; 7]>,
    bytes: usize,
}

impl UploadPlan {
    fn new(
        device: &ID3D12Device,
        desc: &D3D12_RESOURCE_DESC,
        layout: &Layout,
        input: usize,
    ) -> Result<Self> {
        let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); layout.mips.len()];
        let mut bytes = 0u64;
        // SAFETY: the array has one writable entry per subresource in desc.
        unsafe {
            device.GetCopyableFootprints(
                desc,
                0,
                desc.MipLevels.into(),
                0,
                Some(footprints.as_mut_ptr()),
                None,
                None,
                Some(&mut bytes),
            );
        }
        ensure!(
            bytes > 0 && bytes <= u64::from(u32::MAX),
            "invalid host footprints"
        );
        let bc7_detile::Plan { offsets, constants } =
            bc7_detile::Plan::new(layout, 0, &footprints, input, bytes as usize)?;
        Ok(Self {
            footprints,
            offsets,
            constants,
            bytes: bytes as usize,
        })
    }

    fn detile(&self, layout: &Layout, input: &[u8], output: &mut [u8]) -> Result<()> {
        for (mip, part) in self.constants.iter().enumerate() {
            let [_, height, _, start, pitch, ..] = part.map(|value| value as usize);
            let end = (start + pitch * height).min(output.len());
            layout
                .detile(
                    input,
                    mip as u32,
                    0,
                    &mut output[start..end],
                    pitch,
                    pitch * height,
                )
                .map_err(|e| anyhow::anyhow!("CPU detile failed at mip {mip}: {e:?}"))?;
        }
        Ok(())
    }

    fn verify(&self, cpu: &[u8], gpu: &[u8]) -> Result<(usize, blake3::Hash)> {
        let mut hash = blake3::Hasher::new();
        let mut bytes = 0;
        for (mip, part) in self.constants.iter().enumerate() {
            let [width, height, _, start, pitch, ..] = *part;
            for row in 0..height {
                let at = (start + row * pitch) as usize;
                let range = at..at + (width * 16) as usize;
                ensure!(
                    cpu[range.clone()] == gpu[range.clone()],
                    "BC7 mismatch at mip {mip}, row {row}"
                );
                bytes += range.len();
                hash.update(&gpu[range]);
            }
        }
        Ok((bytes, hash.finalize()))
    }
}

struct Queue {
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: HANDLE,
    next: u64,
}

impl Queue {
    fn new(device: &ID3D12Device, kind: D3D12_COMMAND_LIST_TYPE) -> Result<Self> {
        // SAFETY: all returned COM objects and the event are owned by this queue.
        unsafe {
            Ok(Self {
                queue: device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: kind,
                    ..Default::default()
                })?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                event: CreateEventW(None, false, false, None)?,
                next: 0,
            })
        }
    }

    fn submit(&mut self, list: &Option<ID3D12CommandList>) -> Result<()> {
        self.next += 1;
        // SAFETY: list has been closed and its resources remain alive until the fence.
        unsafe {
            self.queue.ExecuteCommandLists(std::slice::from_ref(list));
            self.queue.Signal(&self.fence, self.next)?;
        }
        Ok(())
    }

    fn wait(&self) -> Result<()> {
        // SAFETY: event belongs to this queue; its fence has been signaled for next.
        unsafe {
            self.fence.SetEventOnCompletion(self.next, self.event)?;
            ensure!(
                WaitForSingleObject(self.event, INFINITE) == WAIT_OBJECT_0,
                "probe fence wait failed"
            );
        }
        Ok(())
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        // SAFETY: the event was created by Queue::new and is uniquely owned.
        let _ = unsafe { CloseHandle(self.event) };
    }
}

fn resource(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    heap: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource> {
    let mut resource = None;
    // SAFETY: all inputs and the output slot live through the call.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            desc,
            state,
            None,
            &mut resource,
        )?;
    }
    resource.context("D3D12 resource missing")
}

fn buffer(
    device: &ID3D12Device,
    bytes: usize,
    heap: D3D12_HEAP_TYPE,
    state: D3D12_RESOURCE_STATES,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource> {
    let description = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    resource(device, &description, heap, state)
}

fn write(
    buffer: &ID3D12Resource,
    bytes: usize,
    fill: impl FnOnce(&mut [u8]) -> Result<()>,
) -> Result<()> {
    let mut address = std::ptr::null_mut();
    // SAFETY: length is within the caller's upload resource, whose GPU uses have completed.
    unsafe {
        buffer.Map(0, Some(&D3D12_RANGE::default()), Some(&mut address))?;
        let result = fill(std::slice::from_raw_parts_mut(address.cast(), bytes));
        buffer.Unmap(0, None);
        result
    }
}

fn read(buffer: &ID3D12Resource, bytes: usize) -> Result<Vec<u8>> {
    let mut address = std::ptr::null_mut();
    // SAFETY: length is within the readback resource and its fence has completed.
    unsafe {
        buffer.Map(
            0,
            Some(&D3D12_RANGE {
                Begin: 0,
                End: bytes,
            }),
            Some(&mut address),
        )?;
        let copy = std::slice::from_raw_parts::<u8>(address.cast(), bytes).to_vec();
        buffer.Unmap(0, Some(&D3D12_RANGE::default()));
        Ok(copy)
    }
}

fn subresource(resource: &ID3D12Resource, mip: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed resource. The location does not release it.
        pResource: unsafe { std::mem::transmute_copy(resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: mip,
        },
    }
}

fn rows(
    resource: &ID3D12Resource,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed resource. The location does not release it.
        pResource: unsafe { std::mem::transmute_copy(resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: footprint,
        },
    }
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    values[values.len() / 2]
}

fn run(
    device: &ID3D12Device,
    layout: &Layout,
    tiled: &[u8],
    serial: u64,
    frame: u64,
) -> Result<()> {
    let d = layout.desc;
    ensure!(
        bc7_detile::supported(layout),
        "unsupported BC7 probe layout: {d:?}"
    );
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: d.width.into(),
        Height: d.height,
        DepthOrArraySize: 1,
        MipLevels: u16::try_from(d.mips)?,
        Format: DXGI_FORMAT_BC7_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    let plan = UploadPlan::new(device, &desc, layout, tiled.len())?;
    let mut reference = vec![0u8; plan.bytes];
    plan.detile(layout, tiled, &mut reference)?;
    // SAFETY: node zero of the same device that runs the game.
    let default_pool =
        unsafe { device.GetCustomHeapProperties(0, D3D12_HEAP_TYPE_DEFAULT) }.MemoryPoolPreference;
    ensure!(
        default_pool == D3D12_MEMORY_POOL_L1,
        "BC7 probe requires a GPU-local heap"
    );
    let mut compute = Queue::new(device, D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
    let mut graphics = Queue::new(device, D3D12_COMMAND_LIST_TYPE_DIRECT)?;
    let upload = |bytes| {
        buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_RESOURCE_FLAG_NONE,
        )
    };
    let readback = |bytes| {
        buffer(
            device,
            bytes,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE,
        )
    };
    let raw = upload(tiled.len())?;
    let raw_local = buffer(
        device,
        tiled.len(),
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_FLAG_NONE,
    )?;
    let cpu = upload(plan.bytes)?;
    let lookup: Vec<u8> = plan
        .offsets
        .iter()
        .flat_map(|&offset| offset.to_le_bytes())
        .collect();
    let offsets = upload(lookup.len())?;
    write(&offsets, lookup.len(), |out| {
        out.copy_from_slice(&lookup);
        Ok(())
    })?;
    let output = buffer(
        device,
        plan.bytes,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;
    let ready = D3D12_RESOURCE_STATE_COPY_SOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let texture = resource(device, &desc, D3D12_HEAP_TYPE_DEFAULT, ready)?;
    let downloaded = readback(plan.bytes)?;
    let times = readback(24)?;
    let (root, pso) = bc7_detile::pipeline(device)?;
    let mut cpu_detile_us = Vec::new();
    let mut cpu_ready_us = Vec::new();
    let mut gpu_ready_us = [Vec::new(), Vec::new()];
    let mut gpu_dispatch_us = [Vec::new(), Vec::new()];
    let mut local_copy_us = Vec::new();
    let mut verified = [None, None];
    // SAFETY: each list has its queue's type, all resources remain alive, and
    // submissions that reuse an upload or destination wait for the previous fence.
    unsafe {
        let mut query: Option<ID3D12QueryHeap> = None;
        device.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: 3,
                NodeMask: 0,
            },
            &mut query,
        )?;
        let query = query.context("D3D12 timestamp heap missing")?;
        let compute_allocator: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE)?;
        let record_detile = |local: Option<&ID3D12Resource>| -> Result<Option<ID3D12CommandList>> {
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_COMPUTE,
                &compute_allocator,
                &pso,
            )?;
            list.EndQuery(&query, D3D12_QUERY_TYPE_TIMESTAMP, 0);
            if let Some(staging) = local {
                // Transfer the unmodified tiles before the shader reads them.
                // The buffer promotes to COPY_DEST and decays after execution.
                list.CopyBufferRegion(staging, 0, &raw, 0, tiled.len() as u64);
                list.ResourceBarrier(&[crate::host::transition(
                    staging,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
            list.SetComputeRootSignature(&root);
            list.SetComputeRootShaderResourceView(1, local.unwrap_or(&raw).GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, offsets.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, output.GetGPUVirtualAddress());
            list.EndQuery(&query, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            bc7_detile::dispatch(&list, &plan.constants);
            list.EndQuery(&query, D3D12_QUERY_TYPE_TIMESTAMP, 2);
            list.ResourceBarrier(&[crate::host::transition(
                &output,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            list.ResolveQueryData(&query, D3D12_QUERY_TYPE_TIMESTAMP, 0, 3, &times, 0);
            list.Close()?;
            Ok(Some(list.cast()?))
        };
        let dispatches = [record_detile(None)?, record_detile(Some(&raw_local))?];

        let graphics_allocator: ID3D12CommandAllocator =
            device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let copy = |source: &ID3D12Resource| -> Result<Option<ID3D12CommandList>> {
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &graphics_allocator,
                None,
            )?;
            list.ResourceBarrier(&[crate::host::transition(
                &texture,
                ready,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            for (mip, footprint) in plan.footprints.iter().copied().enumerate() {
                list.CopyTextureRegion(
                    &subresource(&texture, mip as u32),
                    0,
                    0,
                    0,
                    &rows(source, footprint),
                    None,
                );
            }
            list.ResourceBarrier(&[crate::host::transition(
                &texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                ready,
            )]);
            list.Close()?;
            Ok(Some(list.cast()?))
        };
        let cpu_copy = copy(&cpu)?;
        let gpu_copy = copy(&output)?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &graphics_allocator,
            None,
        )?;
        for (mip, footprint) in plan.footprints.iter().copied().enumerate() {
            list.CopyTextureRegion(
                &rows(&downloaded, footprint),
                0,
                0,
                0,
                &subresource(&texture, mip as u32),
                None,
            );
        }
        list.Close()?;
        let verify_copy = Some(list.cast()?);
        let frequency = compute.queue.GetTimestampFrequency()?;
        ensure!(frequency != 0, "compute queue has no timestamps");
        let micros = |ticks| ticks as f64 * 1e6 / frequency as f64;
        for trial in 0..8 {
            let started = Instant::now();
            write(&cpu, plan.bytes, |out| plan.detile(layout, tiled, out))?;
            let detile = started.elapsed().as_secs_f64() * 1e6;
            graphics.submit(&cpu_copy)?;
            graphics.wait()?;
            let cpu_ready = started.elapsed().as_secs_f64() * 1e6;

            if trial != 0 {
                cpu_detile_us.push(detile);
                cpu_ready_us.push(cpu_ready);
            }
            // Alternate the two GPU paths so neither always follows the other.
            for route in [trial % 2, 1 - trial % 2] {
                let started = Instant::now();
                write(&raw, tiled.len(), |out| {
                    out.copy_from_slice(tiled);
                    Ok(())
                })?;
                compute.submit(&dispatches[route])?;
                graphics.queue.Wait(&compute.fence, compute.next)?;
                graphics.submit(&gpu_copy)?;
                graphics.wait()?;
                let gpu_ready = started.elapsed().as_secs_f64() * 1e6;
                let words = read(&times, 24)?;
                let first = u64::from_le_bytes(words[..8].try_into()?);
                let begin = u64::from_le_bytes(words[8..16].try_into()?);
                let end = u64::from_le_bytes(words[16..].try_into()?);
                ensure!(end > begin && begin >= first, "invalid GPU timestamps");
                if trial != 0 {
                    gpu_ready_us[route].push(gpu_ready);
                    gpu_dispatch_us[route].push(micros(end - begin));
                    if route == 1 {
                        local_copy_us.push(micros(begin - first));
                    }
                }
                if trial == 7 {
                    graphics.submit(&verify_copy)?;
                    graphics.wait()?;
                    verified[route] =
                        Some(plan.verify(&reference, &read(&downloaded, plan.bytes)?)?);
                }
            }
        }
        device.GetDeviceRemovedReason()?;
    }
    let [Some((matched, hash)), Some((local_matched, local_hash))] = verified else {
        anyhow::bail!("one of the GPU results was not verified");
    };
    ensure!(
        matched == local_matched && hash == local_hash,
        "GPU routes disagree"
    );
    tracing::info!(target: "victory_gpu::host", serial, frame, finished_frame = crate::frame::current(),
        width = d.width, height = d.height, mips = d.mips, swizzle = d.swizzle.0, input_bytes = tiled.len(),
        matched_bytes = matched, input_hash = %blake3::hash(tiled), output_hash = %hash, trials = cpu_ready_us.len(),
        cpu_detile_us = median(&mut cpu_detile_us), cpu_ready_us = median(&mut cpu_ready_us),
        gpu_ready_us = median(&mut gpu_ready_us[0]), gpu_dispatch_us = median(&mut gpu_dispatch_us[0]),
        local_pool = default_pool.0, local_matched_bytes = local_matched, local_output_hash = %local_hash,
        local_copy_us = median(&mut local_copy_us), local_dispatch_us = median(&mut gpu_dispatch_us[1]),
        local_ready_us = median(&mut gpu_ready_us[1]),
        "BC7 detile probe verified");
    Ok(())
}
