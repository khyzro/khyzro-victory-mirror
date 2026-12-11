//! Shared addressing and compute shader for BC7 detile measurements.

use anyhow::{Result, ensure};
use victory_formats::texture::{Dimension, Layout, Swizzle};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

const SHADER: &str = r#"
#define RS "RootConstants(num32BitConstants=7,b0),SRV(t0),SRV(t1),UAV(u0)"
cbuffer Mip : register(b0) { uint width, height, source, destination, pitch, columns, rows; }
ByteAddressBuffer tiled : register(t0);
ByteAddressBuffer offsets : register(t1);
RWByteAddressBuffer linearRows : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void detile(uint3 id : SV_DispatchThreadID) {
    if (id.x >= width || id.y >= height) return;
    uint at = source + offsets.Load(columns + 4 * id.x) + offsets.Load(rows + 4 * id.y);
    linearRows.Store4(destination + id.y * pitch + 16 * id.x, tiled.Load4(at));
}
"#;

pub(super) fn supported(layout: &Layout) -> bool {
    let d = layout.desc;
    d.dimension == Dimension::Tex2d
        && d.element_bytes == 16
        && d.block == 4
        && d.samples == 1
        && layout.slices == 1
        && layout.addressable()
        && d.swizzle != Swizzle::LINEAR
}

pub(super) struct Plan {
    pub offsets: Vec<u32>,
    pub constants: Vec<[u32; 7]>,
}

impl Plan {
    pub(super) fn new(
        layout: &Layout,
        first: u32,
        footprints: &[D3D12_PLACED_SUBRESOURCE_FOOTPRINT],
        input_bytes: usize,
        output_bytes: usize,
    ) -> Result<Self> {
        ensure!(supported(layout), "unsupported BC7 layout");
        let mut offsets = Vec::new();
        let mut constants = Vec::with_capacity(footprints.len());
        for (index, footprint) in footprints.iter().enumerate() {
            let mip = first + u32::try_from(index)?;
            let level = layout
                .mips
                .get(mip as usize)
                .ok_or_else(|| anyhow::anyhow!("missing BC7 mip {mip}"))?;
            let at = |x, y| {
                layout
                    .offset(mip, x, y, 0)
                    .map_err(|e| anyhow::anyhow!("layout offset: {e:?}"))
            };
            let origin = at(0, 0)?;
            let columns = u32::try_from(offsets.len() * 4)?;
            for x in 0..level.width {
                offsets.push(u32::try_from(at(x, 0)? - origin)?);
            }
            let rows = u32::try_from(offsets.len() * 4)?;
            for y in 0..level.height {
                offsets.push(u32::try_from(at(0, y)? - origin)?);
            }
            let pitch = footprint.Footprint.RowPitch;
            let row_bytes = 16 * level.width;
            ensure!(
                at(level.width - 1, level.height - 1)? + 16 <= input_bytes as u64,
                "tiled input is short"
            );
            ensure!(
                matches!(footprint.Footprint.Format.0, 97..=99)
                    && footprint.Footprint.Depth == 1
                    && u32::div_ceil(footprint.Footprint.Width, 4) == level.width
                    && u32::div_ceil(footprint.Footprint.Height, 4) == level.height
                    && pitch >= row_bytes
                    && footprint.Offset + u64::from((level.height - 1) * pitch + row_bytes)
                        <= output_bytes as u64,
                "invalid BC7 footprint at mip {mip}"
            );
            constants.push([
                level.width,
                level.height,
                u32::try_from(origin)?,
                u32::try_from(footprint.Offset)?,
                pitch,
                columns,
                rows,
            ]);
        }
        Ok(Self { offsets, constants })
    }
}

pub(super) fn pipeline(
    device: &ID3D12Device,
) -> windows::core::Result<(ID3D12RootSignature, ID3D12PipelineState)> {
    let code = crate::host::compile(SHADER, s!("detile"), s!("cs_5_1"))?;
    // SAFETY: the root and bytecode live through pipeline creation.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code)?;
        let state = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr().cast(),
                BytecodeLength: code.len(),
            },
            ..Default::default()
        })?;
        Ok((root, state))
    }
}

/// # Safety
/// The list is recording with the BC7 pipeline and bound buffers fit the plan.
pub(super) unsafe fn dispatch(list: &ID3D12GraphicsCommandList, constants: &[[u32; 7]]) {
    for mip in constants {
        unsafe {
            list.SetComputeRoot32BitConstants(0, mip.len() as u32, mip.as_ptr().cast(), 0);
            list.Dispatch(mip[0].div_ceil(8), mip[1].div_ceil(8), 1);
        }
    }
}
