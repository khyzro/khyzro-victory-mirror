//! Native blit specialization with the HLSL compiler's original reflection.
//! The GPU packet specializes the vertex fetch and the pixel export; the other
//! instructions are translated from the code supplied to the deserializer.
use crate::native::StageIo;
use crate::{Container, FourCC, HwStage, NativeProgram, ShaderError, io, ir};

const NATIVE: FourCC = FourCC(*b"VSBP");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Pixel,
    Vertex,
}

struct Blit {
    code: &'static str,
    template: &'static str,
    file: &'static str,
    stage: Stage,
    hdr: bool,
    body: std::ops::Range<usize>,
}

const PROGRAMS: [Blit; 4] = [
    Blit {
        code: "d2ecc7e117617326e4ac15d9f4a25055d2d9c9485f60b91e7807b654238b9cb0",
        template: "618a9eb51df0501d540e59fe29778864597fa0aa141077d188980a2ffd911021",
        file: "lib_ps_00842.dxbc",
        stage: Stage::Pixel,
        hdr: false,
        body: 36..248,
    },
    Blit {
        code: "5c6e19099716e50d097398ca964cf584e3d09522ce87c1ec78a4fbd46eb4771f",
        template: "0299da0c995b17bed7eeecf4589bd53c7b9acc48bdab91ac2a9997164ab881d2",
        file: "lib_vs_00843.dxbc",
        stage: Stage::Vertex,
        hdr: false,
        body: 100..136,
    },
    Blit {
        code: "71649075c3ef1f45f2db3206b49b0564dbd6f2cef9c27f864bfd4e65edc2003f",
        template: "6cabb2ec53ed114d2d0e51dc822fb9f416404cc3fe72be8d3b6d033d507f435a",
        file: "lib_ps_00844.dxbc",
        stage: Stage::Pixel,
        hdr: true,
        body: 36..580,
    },
    Blit {
        code: "bbe9aff140291eeb0c7e25edd7868030ac3fd4e7ed32a9b634aad9c7559b1066",
        template: "45b63d812808c2a71a4f75f8ad8815cf5d200af293fb074e6781f4ceb1d341af",
        file: "lib_vs_00845.dxbc",
        stage: Stage::Vertex,
        hdr: true,
        body: 92..120,
    },
];

fn identified(raw: &[u8]) -> Option<&'static Blit> {
    let digest = blake3::hash(raw).to_hex();
    PROGRAMS.iter().find(|p| p.code == digest.as_str())
}

pub fn template_file(raw: &[u8]) -> Option<&'static str> {
    Some(identified(raw)?.file)
}

pub fn container(raw: &[u8], reflection: &[u8]) -> Option<Vec<u8>> {
    let entry = identified(raw)?;
    if blake3::hash(reflection).to_hex().as_str() != entry.template {
        return None;
    }
    let parsed = Container::parse(reflection).ok()?;
    let mut parts: Vec<_> = parsed.parts.iter().map(|p| (p.fourcc, p.data)).collect();
    parts.push((NATIVE, raw));
    Some(crate::dxbc::build(&parts))
}

pub fn programs(container: &Container<'_>) -> Result<Vec<NativeProgram>, ShaderError> {
    let dxil = container
        .part(FourCC::DXIL)
        .or(container.part(FourCC::ACCC))
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    let mut programs = crate::native_programs(dxil.data)?;
    let Some(part) = container.part(NATIVE) else {
        return Ok(programs);
    };
    let entry =
        identified(part.data).ok_or(ShaderError::Malformed("unknown serialized blit program"))?;
    let stage = if entry.stage == Stage::Vertex {
        HwStage::Vs
    } else {
        HwStage::Ps
    };
    let p = programs
        .iter_mut()
        .find(|p| p.stage == stage)
        .ok_or(ShaderError::Malformed("blit stage mismatch"))?;
    p.code = part.data[entry.body.clone()].to_vec();
    match &mut p.io {
        StageIo::Ps { patches, .. } => patches.clear(),
        StageIo::Vs { inputs, outputs } => {
            // D3D's input assembler does these exact three (HDR: two) fetches.
            // Both programs read POSITION.xyz first; HDR omits COLOR.
            if entry.hdr {
                inputs.retain(|input| input.row != 1);
                outputs.retain(|output| output.row == 2);
                for output in outputs {
                    output.param = 0;
                }
            }
            for input in inputs {
                input.vgpr = match (input.row, entry.hdr) {
                    (0, _) => 1,
                    (1, false) | (2, true) => 4,
                    (2, false) => 8,
                    _ => return Err(ShaderError::Malformed("unknown serialized vertex fetch")),
                };
            }
        }
        _ => return Err(ShaderError::Malformed("unknown serialized blit I/O")),
    }
    Ok(programs)
}

pub(crate) fn configure_io(c: &Container, p: &NativeProgram, ir: &ir::Program, io: &mut io::Io) {
    if c.part(NATIVE).is_none() {
        return;
    }
    match &p.io {
        StageIo::Ps { .. } => io.fp16_color_exports = 1,
        StageIo::Vs { inputs, .. } => {
            // Fetched POSITION.yz occupies v2/v3 after the guest fetch.
            // While running this suffix those registers no longer hold system IDs.
            for &(reg, value) in &ir.inputs {
                let ir::Reg::V(reg) = reg else { continue };
                let Some((input, channel)) = inputs.iter().find_map(|input| {
                    let channel = reg.checked_sub(input.vgpr)?;
                    (channel < 4 && input.mask & (1 << channel) != 0).then_some((input, channel))
                }) else {
                    continue;
                };
                io.inputs.retain(|&(v, _)| v != value);
                io.inputs.push((
                    value,
                    io::Input::Attribute {
                        row: input.row,
                        channel,
                    },
                ));
            }
        }
        _ => (),
    }
}
