use super::host::GraphicsState;
use victory_shader::graphics_metadata::GraphicsMetadata;
use windows::{
    Win32::Graphics::{Direct3D12::*, Dxgi::Common::*},
    core::PCSTR,
};

/// Measured single-sample blits paired with their original declarations.
/// The same shader code can target RGBA8, RGB10A2, or FP16.
const BLIT_STATES: [(&str, &str); 4] = [
    (
        "c4608ff0180c7d2fb99a9a54ac5010a23e80b6f914c92e7ef1ce4deaa066961c",
        "4a97ba1d3623f5e31c04baa05098bd61a20ac517f8132d617355f20074f8ffc3",
    ),
    (
        "73eb7d06cf173ad807d159a2b045f2d4882701f3a78dc6b3119271f8b3405939",
        "d5dd2d588520c2b52c5c3cfaf8197ae6b9673a9b0661e1a71faccc8a58a2d512",
    ),
    (
        "8fbf3f72f8842e9c07f542d07fb640102eba69918e54098fdf6077feaef5c5e0",
        "8fe8d9cb1ad4d86dfb26c88c86a614af56d1b29ce191017d44e4e2bf18809032",
    ),
    (
        "0d2bad8f21c9801bce90e62e1803f086abd953997dcaef163e3d55b3ccc4ae4f",
        "126cf805cba9f719be9f52aad0264ee15d20d289424b2f98f80d3880d1644259",
    ),
];

pub(crate) fn serialized_blit_state(packet: &[u8], declaration: &[u8]) -> Option<GraphicsState> {
    if packet.len() != 388 || declaration.len() != 188 {
        return None;
    }
    let packet_id = blake3::hash(packet).to_hex();
    let decl_id = blake3::hash(declaration).to_hex();
    if !BLIT_STATES.contains(&(packet_id.as_str(), decl_id.as_str())) {
        return None;
    }
    let decl = GraphicsMetadata::parse(declaration)?;
    let mut state = GraphicsState::default();
    state.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(i32::from(decl.topology));
    state.sample_mask = decl.sample_mask;
    state.targets.NumRenderTargets = decl.target_formats.len() as u32;
    for (format, &source) in state.targets.RTFormats.iter_mut().zip(decl.target_formats) {
        *format = DXGI_FORMAT(crate::resource::target_format(crate::resource::pc_format(
            source.into(),
        )) as i32);
    }
    state.depth_format = DXGI_FORMAT(crate::resource::pc_format(decl.depth_format.into()) as i32);
    let register =
        |index: usize| u32::from_le_bytes(packet[index * 4..index * 4 + 4].try_into().unwrap());
    let raster = register(40); // PA_SU_SC_MODE_CNTL
    state.rasterizer.CullMode = match raster & 3 {
        0 => D3D12_CULL_MODE_NONE,
        1 => D3D12_CULL_MODE_FRONT,
        2 => D3D12_CULL_MODE_BACK,
        _ => return None,
    };
    state.rasterizer.FrontCounterClockwise = (raster & 4 == 0).into();
    let depth = register(46); // DB_DEPTH_CONTROL
    state.depth.DepthEnable = (depth & 2 != 0).into();
    state.depth.StencilEnable = (depth & 1 != 0).into();
    state.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK(i32::from(depth & 4 != 0));
    state.blend.RenderTarget[0].RenderTargetWriteMask = (register(51) & 15) as u8;
    // CB_BLEND0_CONTROL enables blending with bit 30. Both packets disable it.
    if register(52) & (1 << 30) != 0 {
        return None;
    }
    for input in decl.inputs {
        let name = input.name.to_owned();
        state.inputs.push(D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(name.as_ptr().cast()),
            SemanticIndex: input.semantic_index,
            Format: DXGI_FORMAT(crate::resource::pc_format(input.format) as i32),
            InputSlot: input.slot,
            AlignedByteOffset: input.offset,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION(input.classification as i32),
            InstanceDataStepRate: input.step,
        });
        state.names.push(name);
    }
    Some(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires VICTORY_TEST_GRAPHICS_STATES pointing to the archived state fixtures"]
    fn measured_blit_pairs_decode_and_reject_crossed_state() {
        let dir =
            std::path::PathBuf::from(victory_core::env::var_os("VICTORY_TEST_GRAPHICS_STATES").unwrap());
        let mut pairs = Vec::new();
        for (record, state, layout, target, cull) in [
            (8916, 11315, 11316, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_CULL_MODE_BACK),
            (8917, 11319, 11320, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_CULL_MODE_BACK),
            (11861, 21607, 21608, DXGI_FORMAT_R10G10B10A2_UNORM, D3D12_CULL_MODE_NONE),
            (25448, 54394, 54395, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_CULL_MODE_NONE),
        ] {
            let read =
                |suffix| std::fs::read(dir.join(format!("record{record}-{suffix}.bin"))).unwrap();
            let packet = read(format!("state-blob{state}"));
            let decl = read(format!("input_layout-blob{layout}"));
            let g = serialized_blit_state(&packet, &decl).expect("captured pair");
            assert_eq!(g.targets.NumRenderTargets, 1);
            assert_eq!(g.targets.RTFormats[0], target);
            assert_eq!(g.rasterizer.CullMode, cull);
            assert!(g.rasterizer.FrontCounterClockwise.as_bool());
            assert!(
                !g.depth.DepthEnable.as_bool() && !g.blend.RenderTarget[0].BlendEnable.as_bool()
            );
            assert_eq!(g.depth_format, DXGI_FORMAT_UNKNOWN);
            assert_eq!(g.samples.Count, 1);
            assert_eq!(g.topology, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE);
            assert_eq!(
                g.inputs
                    .iter()
                    .map(|e| (e.Format.0, e.AlignedByteOffset))
                    .collect::<Vec<_>>(),
                [(6, 0), (28, 12), (16, 16)]
            );
            assert_eq!(
                g.names
                    .iter()
                    .map(|n| n.to_str().unwrap())
                    .collect::<Vec<_>>(),
                ["POSITION", "COLOR", "TEXCOORD"]
            );
            pairs.push((packet, decl));
        }
        for (i, (packet, _)) in pairs.iter().enumerate() {
            for (j, (_, declaration)) in pairs.iter().enumerate() {
                assert_eq!(serialized_blit_state(packet, declaration).is_some(), i == j);
            }
        }
        assert!(serialized_blit_state(&pairs[0].0[..380], &pairs[0].1).is_none());
    }
}
