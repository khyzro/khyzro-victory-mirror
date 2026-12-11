//! Read the descriptors actually bound by the tree dispatch, including its relocated index table.
use super::*;

const WORDS: usize = 12;
const SOURCE: &str = r#"
ByteAddressBuffer indices : register(t0);
ByteAddressBuffer heap : register(t1);
RWByteAddressBuffer result : register(u0);
cbuffer Configuration : register(b0) { uint groups; };
[RootSignature("DescriptorTable(SRV(t0)),DescriptorTable(SRV(t1)),UAV(u0),RootConstants(num32BitConstants=1,b0)")]
[numthreads(64,1,1)]
void readTree(uint3 tid : SV_DispatchThreadID) {
    uint id = tid.x;
    if (id >= groups) return;
    uint address = indices.Load(id * 4);
    uint output = id * 48;
    uint indexSize, heapSize;
    indices.GetDimensions(indexSize);
    heap.GetDimensions(heapSize);
    result.Store4(output, uint4(address, indexSize, heapSize, id));
    result.Store4(output+16, uint4(heap.Load(address), heap.Load(address+8),
                                   heap.Load(address+40), heap.Load(address+44)));
    result.Store4(output+32, uint4(heap.Load(address+60), heap.Load(address+64),
                                   heap.Load(address+68), heap.Load(address+76)));
}
"#;

struct Program(ID3D12RootSignature, ID3D12PipelineState);

fn program() -> Option<&'static Program> {
    static PASS: OnceLock<Option<Program>> = OnceLock::new();
    PASS.get_or_init(|| {
        let device = &made_host()?.device;
        let code = compile(
            SOURCE,
            windows::core::s!("readTree"),
            windows::core::s!("cs_5_1"),
        )
        .ok()?;
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).ok()?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            let pipeline = device.CreateComputePipelineState(&desc);
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            Some(Program(root, pipeline.ok()?))
        }
    })
    .as_ref()
}

pub(crate) fn read_bound_headers(
    list: &HostList,
    heap: &crate::descriptor::Heap,
    user: &[u32],
) -> Option<()> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_TREE_BOUND").is_some_and(|v| v == "1")) {
        return None;
    }
    let heap = heap.host()?;
    // These indices reproduce the two raw SRV accesses in the measured shader.
    let indices = heap.probe_raw_handle((user.get(5)? >> 5).min(0x1fffff))?;
    let data = heap.probe_raw_handle((user.get(4)?.wrapping_add(2752) >> 5).min(0x1fffff))?;
    let pass = program()?;
    let host = made_host()?;
    let groups = list.deferred().tree_jobs.last()?.count;
    let size = (groups * WORDS * 4) as u64;
    let gpu = host.uav_buffer(size)?;
    let readback = host.read_back_buffer(size)?;
    let l = &list.list;
    // The caller invalidates the root signature and PSO so the next original
    // dispatch will rebind them. The title's heap and input resources stay bound.
    unsafe {
        l.SetComputeRootSignature(&pass.0);
        l.SetPipelineState(&pass.1);
        l.SetComputeRootDescriptorTable(0, indices);
        l.SetComputeRootDescriptorTable(1, data);
        l.SetComputeRootUnorderedAccessView(2, gpu.GetGPUVirtualAddress());
        l.SetComputeRoot32BitConstant(3, groups as u32, 0);
        l.Dispatch((groups as u32).div_ceil(64), 1, 1);
        l.ResourceBarrier(&[transition(
            &gpu,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        l.CopyBufferRegion(&readback, 0, &gpu, 0, size);
    }
    list.keep(&gpu);
    list.deferred().tree_jobs.last_mut().unwrap().bound_headers = Some(readback);
    Some(())
}

pub(super) fn write(job: &Jobs, source: &ID3D12Resource, out: &mut impl Write) {
    let size = job.count * WORDS * 4;
    let mut data = std::ptr::null_mut();
    unsafe {
        if source
            .Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: size,
                }),
                Some(&mut data),
            )
            .is_err()
            || data.is_null()
        {
            return;
        }
        let rows = std::slice::from_raw_parts(data.cast::<u32>(), job.count * WORDS);
        for words in rows.chunks_exact(WORDS) {
            let _ = write!(
                out,
                "G\t{}\t{}\t{}\t{:x}\t{}",
                job.frame, job.ms, job.fence, job.base, job.first_lane
            );
            for w in words {
                let _ = write!(out, "\t{w:x}");
            }
            let _ = writeln!(out);
        }
        source.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
    }
}
