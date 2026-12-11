//! GFX10 image_store through the real decoder, translator, validator and
//! D3D12. Each DMASK writes a different, previously nonzero texel.
use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, SLOT_TABLE_STRIDES, VIEW_INTEGER, VIEW_SIGNED};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{ShaderError, dxbc, io, ir, resource, structure};
use windows::Win32::Graphics::Dxgi::Common::*;

fn shader(masks: &[u8], source: &[u32], d16: bool) -> Result<HostShader, ShaderError> {
    // Table at s0, one eight-dword image descriptor in s[8:15]; v0:v1
    // supply 2D coordinates and consecutive data registers start at v2.
    let mut code = vec![
        0xbe82_0300,
        0xbe83_0380,
        0xf40c_0201,
        0xfa00_0000,
        0x7e02_0280,
    ];
    for (index, word) in source.iter().enumerate() {
        code.extend([0x7e00_02ff | ((index as u32 + 2) << 17), *word]);
    }
    for &mask in masks {
        code.extend([
            0x7e00_0280 + u32::from(mask), // v_mov_b32 v0, mask
            0xf020_1008 | (u32::from(mask) << 8),
            0x0002_0200 | (u32::from(d16) << 31),
        ]);
    }
    code.push(0xbf81_0000);
    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
        layout: vec![RootParam {
            root: RootType::Table,
            table_offset_dwords: 0,
            sgprs: 1,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 8,
            user_data: 0,
            slot: 0,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 1 << 1,
            threads: [1, 1, 1],
        }),
        code: code.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let program = ir::build(&native.code, false, native.vgprs)?;
    let st = structure::structure(&program)?;
    let res = resource::track(&program, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&program, &native)?;
    let bytes = dxbc::build(&[]);
    super::emit(
        &dxbc::Container::parse(&bytes)?,
        &native,
        &program,
        &st,
        &io,
        &res,
    )
}

#[test]
fn image_store_empty_mask_is_not_a_red_store() {
    let error = shader(&[0], &[123], false).unwrap_err();
    assert!(
        error.to_string().contains("no enabled data component"),
        "{error}"
    );
}

fn dispatch(
    host: &Host,
    mut program: HostShader,
    format: DXGI_FORMAT,
    kind: u32,
    initial: &[u32],
) -> Vec<u32> {
    let previous = [0x4100_0000, 0x4140_0000, 0x4180_0000, 0x41a0_0000];
    assert_eq!(program.root_srvs, [SLOT_TABLE_STRIDES]);
    if let Ok(mut validator) =
        super::validator::Validator::load(super::validator::Validator::default_path().as_deref())
    {
        validator.validate(&mut program.dxil).unwrap();
    }
    let (root, pso) = host.compute_pipeline(&program).unwrap();
    let mut user_data = vec![0; program.user_data_dwords() as usize];
    for u in &program.user_data {
        assert_eq!(u.root, RootType::Table);
        user_data[u.index as usize] = 32; // second descriptor and second format word
    }
    let data = host
        .dispatch(
            &root,
            &pso,
            &Dispatch {
                roots: vec![
                    (0, Root::Constants(user_data)),
                    (
                        1,
                        Root::View {
                            srv: true,
                            data: vec![kind ^ VIEW_INTEGER, kind],
                        },
                    ),
                ],
                views: &[
                    View::SeededTextureUav(DXGI_FORMAT_R32G32B32A32_FLOAT, &previous),
                    View::SeededTextureUav(format, initial),
                ],
                samplers: &[],
                groups: [1, 1, 1],
            },
        )
        .unwrap();
    assert_eq!(data[0], previous);
    data.into_iter().nth(1).unwrap()
}

#[test]
fn image_store_masks_replace_packed_texels_on_warp() {
    let _locked = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let host = Host::new(true).expect("SM6.6 WARP");
    let previous = [0x4100_0000, 0x4140_0000, 0x4180_0000, 0x41a0_0000];
    let initial = [previous; 16];
    let masks: Vec<u8> = (1..15).collect();
    let f32s = [-1.5f32, 0.25, -2.5, 1.0].map(f32::to_bits);
    let f16s = [0xbe00u32, 0x3400, 0xc100, 0x3c00];
    let packed = [f16s[0] | f16s[1] << 16, f16s[2] | f16s[3] << 16];
    let raw = [0xffff_fedc, 0x1234_abcd, 0x7f87_6543, 0x8a00_0001];
    for (format, kind) in [
        (DXGI_FORMAT_R32G32B32A32_FLOAT, 0),
        (DXGI_FORMAT_R32G32B32A32_UINT, VIEW_INTEGER),
        (DXGI_FORMAT_R32G32B32A32_SINT, VIEW_INTEGER | VIEW_SIGNED),
    ] {
        for d16 in [false, true] {
            let source: &[u32] = if d16 {
                &packed
            } else if kind == 0 {
                &f32s
            } else {
                &raw
            };
            let reference = match (kind, d16) {
                (0, _) => f32s,
                (_, false) => raw,
                (VIEW_INTEGER, true) => f16s,
                (_, true) => f16s.map(|x| x as i16 as i32 as u32),
            };
            let data = dispatch(
                &host,
                shader(&masks, source, d16).unwrap(),
                format,
                kind,
                initial.as_flattened(),
            );
            let pixels: Vec<_> = data.chunks_exact(4).collect();
            assert_eq!(pixels.len(), 16);
            for (mask, pixel) in pixels.into_iter().enumerate() {
                let mut want = previous;
                if (1..15).contains(&mask) {
                    let mut enabled = reference.into_iter();
                    want = std::array::from_fn(|lane| {
                        if mask & (1 << lane) != 0 {
                            enabled.next().unwrap()
                        } else {
                            0
                        }
                    });
                }
                assert_eq!(pixel, want, "mask={mask:#x}, {format:?}, d16={d16}");
            }
        }
    }
}

#[test]
fn image_store_masks_convert_to_normalized_and_shorter_texels() {
    let _locked = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let host = Host::new(true).expect("SM6.6 WARP");
    let initial = [0x5555_5555; 16];
    let masks = [3u8, 6, 9];
    let input = [0x3800_3c00]; // packed f16 values 1.0 and 0.5
    for (format, expected) in [
        (
            DXGI_FORMAT_R8G8B8A8_UNORM,
            [0x0000_80ff, 0x0080_ff00, 0x8000_00ff],
        ),
        (
            DXGI_FORMAT_R16G16_FLOAT,
            [0x3800_3c00, 0x3c00_0000, 0x0000_3c00],
        ),
        (DXGI_FORMAT_R32_FLOAT, [1f32.to_bits(), 0, 1f32.to_bits()]),
    ] {
        let words = dispatch(
            &host,
            shader(&masks, &input, true).unwrap(),
            format,
            0,
            &initial,
        );
        let mut want = initial;
        for (&mask, value) in masks.iter().zip(expected) {
            want[usize::from(mask)] = value;
        }
        assert_eq!(words, want, "{format:?}");
    }
}
