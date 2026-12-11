//! Sample the b7 and t7 descriptors bound to the first skin dispatch of a list.
use super::*;

const SOURCE: &str = r#"
cbuffer Skin : register(b0) { uint4 field[5]; };
ByteAddressBuffer records : register(t0);
ByteAddressBuffer firstView : register(t1);
ByteAddressBuffer secondView : register(t2);
RWByteAddressBuffer outputData : register(u0);
[RootSignature("DescriptorTable(CBV(b0)),DescriptorTable(SRV(t0)),UAV(u0),DescriptorTable(SRV(t1)),DescriptorTable(SRV(t2))")]
[numthreads(1,1,1)]
void main() {
    uint count; records.GetDimensions(count);
    uint row = field[3].w;
    uint value = 0;
    if (count >= 32 && row <= (count-32)/48) value = records.Load(row*48+28);
    outputData.Store4(0,uint4(row,field[4].xy,value));
    uint a,b; firstView.GetDimensions(a); secondView.GetDimensions(b);
    outputData.Store3(16,uint3(count,a,b));
}
"#;

pub(super) struct Sample {
    readback: ID3D12Resource,
    frame: u64,
    address: u64,
    cpu: [u32; 3],
    heap: usize,
    identities: [Option<[u64; 3]>;2],
}

pub(crate) fn record(
    list: &HostList,
    cbv: D3D12_GPU_DESCRIPTOR_HANDLE,
    srv: D3D12_GPU_DESCRIPTOR_HANDLE,
    address: u64,
    cpu: [u32; 3],
    heap_key: usize,
    heap: &crate::descriptor::host::HostHeap,
) -> Option<()> {
    if list.deferred().skin_readback.is_some() {
        return None;
    }
    let host = host()?;
    static PASS: OnceLock<Option<(ID3D12RootSignature, ID3D12PipelineState)>> = OnceLock::new();
    let (root, pso) = PASS
        .get_or_init(|| {
            let code = compile(
                SOURCE,
                windows::core::s!("main"),
                windows::core::s!("cs_5_1"),
            )
            .ok()?;
            unsafe {
                let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                };
                let pso = host.device.CreateComputePipelineState(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                Some((root, pso.ok()?))
            }
        })
        .as_ref()?;
    let indices = [cpu[1],cpu[2]];
    let identities = indices.map(|i| heap.probe_binding(i));
    let handles = indices.map(|i| heap.probe_raw_handle(i).unwrap_or(srv));
    let gpu = host.uav_buffer(28)?;
    let readback = host.read_back_buffer(28)?;
    unsafe {
        list.list.SetComputeRootSignature(root);
        list.list.SetPipelineState(pso);
        list.list.SetComputeRootDescriptorTable(0, cbv);
        list.list.SetComputeRootDescriptorTable(1, srv);
        list.list
            .SetComputeRootUnorderedAccessView(2, gpu.GetGPUVirtualAddress());
        list.list.SetComputeRootDescriptorTable(3, handles[0]);
        list.list.SetComputeRootDescriptorTable(4, handles[1]);
        list.list.Dispatch(1, 1, 1);
        list.list.ResourceBarrier(&[transition(
            &gpu,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyBufferRegion(&readback, 0, &gpu, 0, 28);
    }
    list.keep(&gpu);
    list.deferred().skin_readback = Some(Sample {
        readback,
        frame: crate::frame::current(),
        address,
        cpu,
        heap: heap_key,
        identities,
    });
    Some(())
}

impl Sample {
    pub(super) fn report(self, prefix: Option<(u64, usize)>) {
        // Called behind the list's own fence.
        let mut data = std::ptr::null_mut();
        unsafe {
            if self
                .readback
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 28 }), Some(&mut data))
                .is_err()
                || data.is_null()
            {
                return;
            }
            let [row, first, second, value, bytes, first_bytes, second_bytes] = data.cast::<[u32; 7]>().read_unaligned();
            self.readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            if let Some((sample,list)) = prefix {
                let end = crate::descriptor::with_heap(self.heap, |h| [first,second].map(|i| h.host()?.probe_binding(i))).unwrap_or([None;2]);
                let ids: [u64;2] = std::array::from_fn(|i| {
                    if self.cpu[i+1] != [first,second][i] || self.identities[i] != end[i] { return 0; }
                    end[i].map_or(0, |v| v[2])
                });
                tracing::info!(target:"victory_gpu::host",frame=self.frame,sample,list,first,second,first_bytes,second_bytes,one=ids[0],two=ids[1],"bin skin GPU descriptors");
            }
            tracing::info!(target:"victory_gpu::host",frame=self.frame,cb=self.address,cpu=?self.cpu,row,first,second,value,bytes,"skinning GPU inputs");
        }
    }
}
