//! The zero-selector pipeline query returns a blob whose first word is
//! the compute scratch size in KiB.
use super::{Shader, pipeline};
use crate::object::{E_NOTIMPL, E_POINTER, HRESULT, S_OK, This};
use std::sync::Arc;
use victory_shader::{
    Container, FourCC,
    native::{StageIo, fspx_program},
};
use windows::{Win32::Graphics::Direct3D::Fxc::D3DCreateBlob, core::Interface};

fn scratch_kib(shaders: &[Arc<Shader>]) -> Option<u32> {
    let [shader] = shaders else { return None };
    if shader.stage != "compute" {
        return None;
    }
    let container = Container::parse(&shader.container).ok()?;
    let part = container.part(FourCC::ACCC)?.data;
    if !part.starts_with(b"FSPX") {
        return None;
    }
    let program = fspx_program(part).ok()?;
    let StageIo::Cs(cs) = program.io else {
        return None;
    };
    // SCRATCH_EN tells us whether storage is used. It does not encode the size.
    (cs.rsrc2 & 1 == 0).then_some(0)
}

pub(super) extern "system" fn query(
    this: This,
    selector: u32,
    flags: u32,
    out: *mut This,
) -> HRESULT {
    let Some(out) = (unsafe { out.as_mut() }) else {
        return E_POINTER;
    };
    *out = std::ptr::null();
    if this.is_null() {
        return E_POINTER;
    }
    if selector != 0 || flags != 0 {
        return E_NOTIMPL;
    }
    let Some(size) = scratch_kib(&pipeline(this).shaders) else {
        return E_NOTIMPL;
    };
    // The caller owns the returned reference and reads a u32 through GetBufferPointer.
    unsafe {
        let blob = match D3DCreateBlob(size_of::<u32>()) {
            Ok(blob) => blob,
            Err(error) => return error.code().0,
        };
        blob.GetBufferPointer().cast::<u32>().write_unaligned(size);
        *out = blob.into_raw().cast();
    }
    S_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        object::slot,
        pipeline::{Bytecode, ComputeHead, PIPELINE_IIDS, create_compute, release},
    };
    use windows::Win32::Graphics::Direct3D::ID3DBlob;

    #[test]
    #[ignore = "requires VICTORY_TEST_FFX_MODULE pointing to an FSPX module"]
    fn known_compute_scratch_and_unknown_variants() {
        let bytes = std::fs::read(victory_core::env::var_os("VICTORY_TEST_FFX_MODULE").unwrap()).unwrap();
        let mut checked = 0;
        for (start, tag) in bytes.windows(4).enumerate() {
            if tag != b"DXBC" {
                continue;
            }
            let data = &bytes[start..];
            let Ok(container) = Container::parse(data) else {
                continue;
            };
            let Some(part) = container.part(FourCC::ACCC) else {
                continue;
            };
            if !part.data.starts_with(b"FSPX") {
                continue;
            }
            let size = u32::from_le_bytes(data[24..28].try_into().unwrap()) as usize;
            if checked == 0 {
                let packet = part.data[16..]
                    .chunks_exact(16)
                    .take(4)
                    .find(|entry| entry[..4] == 0u32.to_le_bytes())
                    .unwrap();
                let offset = u32::from_le_bytes(packet[4..8].try_into().unwrap()) as usize;
                let mut scratch_enabled = data[..size].to_vec();
                scratch_enabled[part.offset + 8 + offset + 0x18] |= 1;
                assert_eq!(
                    scratch_kib(&[crate::pipeline::shader("compute", &scratch_enabled)]),
                    None
                );
            }
            let desc = ComputeHead {
                root: std::ptr::null(),
                stage: Bytecode {
                    code: data.as_ptr(),
                    size,
                },
            };
            let mut p = std::ptr::null();
            assert_eq!(
                create_compute(std::ptr::null(), &desc, &PIPELINE_IIDS[0], &mut p),
                S_OK
            );
            let get = slot::<extern "system" fn(This, u32, u32, *mut This) -> HRESULT>(p, 0x58);
            let mut raw = std::ptr::null();
            assert_eq!(get(p, 0, 0, &mut raw), S_OK);
            unsafe {
                let blob = ID3DBlob::from_raw(raw.cast_mut().cast());
                assert_eq!(blob.GetBufferSize(), 4);
                assert_eq!(blob.GetBufferPointer().cast::<u32>().read_unaligned(), 0);
            }
            assert_eq!(get(p, 1, 0, &mut raw), E_NOTIMPL);
            assert!(raw.is_null());
            assert_eq!(get(p, 0, 0, std::ptr::null_mut()), E_POINTER);
            release(p);
            checked += 1;
        }
        assert!(checked > 0, "no FSPX shaders found");
        eprintln!("validated {checked} embedded FSPX compute pipelines");
    }
}
