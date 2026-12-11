//! Optional disocclusion guard for the Series S external upscaled color.
//! History and recurrent features remain owned by the title.

use crate::host::HostList;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

pub(crate) fn motion_edges() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_MOTION_EDGES").is_some_and(|v| v == "1"))
}

pub(crate) fn matches(hash: &str) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    (motion_edges() || *ON.get_or_init(|| victory_core::env::var_os("VICTORY_TEMPORAL_GUARD").is_some_and(|v| v == "1")))
        && hash == "fdce2a0a9fb1521a"
}

const FILTER: &str = r#"
Texture2D<float4> current : register(t0);
RWTexture2D<float4> outputImage : register(u0);
[RootSignature("DescriptorTable(SRV(t0)),DescriptorTable(UAV(u0))")]
[numthreads(8,8,1)]
void guardColor(uint3 id : SV_DispatchThreadID) {
    uint w,h,sw,sh;
    outputImage.GetDimensions(w,h); current.GetDimensions(sw,sh);
    if (id.x >= w || id.y >= h) return;
    int2 hiPixel = int2(sw,sh)-1;
    int2 p = int2(floor((float2(id.xy)+0.5)*float2(sw,sh)/float2(w,h)-0.5));
    float3 a=current.Load(int3(clamp(p,0,hiPixel),0)).rgb;
    float4 previous = outputImage[id.xy];
    // This interval lies inside the full envelope because a is one of
    // its four samples. Pixels already inside need no other texture reads.
    if (all(abs(previous.rgb - a) <= 0.0015 + 0.004 * a)) return;
    float3 b=current.Load(int3(clamp(p+int2(1,0),0,hiPixel),0)).rgb;
    float3 c=current.Load(int3(clamp(p+int2(0,1),0,hiPixel),0)).rgb;
    float3 d=current.Load(int3(clamp(p+int2(1,1),0,hiPixel),0)).rgb;
    float3 lo=min(min(a,b),min(c,d)), hi=max(max(a,b),max(c,d));
    // Allow sharpening and fine subpixel detail inside a generous envelope.
    float3 margin=0.0015 + 0.35 * (hi-lo) + 0.004 * hi;
    float3 limited = clamp(previous.rgb, max(0,lo-margin), hi+margin);
    if (any(previous.rgb != limited)) outputImage[id.xy]=float4(limited,previous.a);
}
"#;

const MOTION_FILTER: &str = include_str!("motion_edges.hlsl");

struct Pass(ID3D12RootSignature, ID3D12PipelineState, Option<ID3D12Resource>);

fn create(format: u32, w: u64, h: u32) -> windows::core::Result<Pass> {
    let device = &crate::host::host()
        .ok_or_else(windows::core::Error::empty)?
        .device;
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(format as i32),
        ..Default::default()
    };
    // SAFETY: the structure is exactly the size and type expected for this query.
    unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_FORMAT_SUPPORT,
            std::ptr::from_mut(&mut support).cast(),
            std::mem::size_of_val(&support) as u32,
        )?;
    }
    let required = D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 | D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE.0;
    if support.Support2.0 & required != required {
        tracing::info!(
            format,
            support = support.Support2.0,
            "temporal guard format lacks typed UAV load/store"
        );
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_NOTIMPL,
        ));
    }
    let history = if motion_edges() {
        Some(crate::host::host().and_then(|host| host.uav_buffer(w * u64::from(h) * 8))
            .ok_or_else(windows::core::Error::empty)?)
    } else { None };
    let code = if history.is_some() { MOTION_FILTER } else { FILTER };
    let bytes = crate::host::compile(code, s!("guardColor"), s!("cs_5_1"))?;
    // SAFETY: the compiled shader includes its root signature. The borrowed
    // root pointer in the pipeline descriptor lives through creation.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &bytes)?;
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        };
        let result = device.CreateComputePipelineState(&desc);
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        Ok(Pass(root, result?, history))
    }
}

pub(crate) fn run(
    list: &HostList,
    read: D3D12_GPU_DESCRIPTOR_HANDLE,
    write: D3D12_GPU_DESCRIPTOR_HANDLE,
    w: u64,
    h: u32,
    format: u32,
) -> bool {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    let Some(pass) = PASS.get_or_init(|| match create(format, w, h) {
        Ok(pass) => {
            tracing::info!(format, "temporal output guard enabled");
            Some(pass)
        }
        Err(error) => {
            tracing::warn!(%error,"could not create temporal output guard");
            None
        }
    }) else {
        return false;
    };
    if let Some(history) = &pass.2 { list.keep(history); }
    let l = &list.list;
    // SAFETY: both views were just used by the title dispatch and retained
    // in its bound heap. The guard reads/writes the same UAV one texel per lane.
    unsafe {
        crate::ambient::uav_barrier(l);
        l.SetComputeRootSignature(&pass.0);
        l.SetComputeRootDescriptorTable(0, read);
        l.SetComputeRootDescriptorTable(1, write);
        if let Some(history) = &pass.2 {
            use std::sync::atomic::{AtomicU64, Ordering};
            static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
            let frame = crate::queue::presented() + 1;
            let successive = LAST.swap(frame, Ordering::Relaxed).checked_add(1) == Some(frame);
            let words = [frame as u32, u32::from(successive)];
            l.SetComputeRootUnorderedAccessView(2, history.GetGPUVirtualAddress());
            l.SetComputeRoot32BitConstants(3, 2, words.as_ptr().cast(), 0);
        }
        l.SetPipelineState(&pass.1);
        l.Dispatch((w as u32).div_ceil(8), h.div_ceil(8), 1);
        crate::ambient::uav_barrier(l);
    }
    true
}
