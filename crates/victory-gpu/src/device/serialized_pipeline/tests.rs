use crate::object::{Iid, This};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use victory_shader::emit::host::{Dispatch, Host, Root, View};
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::*};
use windows::core::{IUnknown, Interface};

fn bytes<const N: usize>(archive: &mut File, at: u64) -> [u8; N] {
    let mut buf = [0; N];
    archive.seek(SeekFrom::Start(at)).unwrap();
    archive.read_exact(&mut buf).unwrap();
    buf
}

fn word(bytes: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()).into()
}

fn entry(archive: &mut File, index: u64, body: u64, record: u64) -> Vec<u8> {
    let row = bytes::<8>(archive, index + 8 * record);
    let size = word(&row, 4) as usize;
    assert!(size <= 1024);
    let mut output = vec![0; size];
    archive.seek(SeekFrom::Start(body + word(&row, 0))).unwrap();
    archive.read_exact(&mut output).unwrap();
    output
}

fn guest_root(table_slot: usize, srv: u32, uav: u32) -> IUnknown {
    table_root(table_slot, &[
        (D3D12_DESCRIPTOR_RANGE_TYPE_SRV, srv),
        (D3D12_DESCRIPTOR_RANGE_TYPE_UAV, uav),
    ], None)
}

fn table_root(table_slot: usize, ranges: &[(D3D12_DESCRIPTOR_RANGE_TYPE,u32)], trailing_constants: Option<(u32,u32)>) -> IUnknown {
    let ranges: Vec<_> = ranges
        .iter()
        .enumerate()
        .map(|(i, &(kind, register))| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: 1,
            BaseShaderRegister: register,
            OffsetInDescriptorsFromTableStart: i as u32,
            ..Default::default()
        })
        .collect();
    let mut parameters = Vec::new();
    if table_slot == 1 {
        parameters.push(D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    Num32BitValues: 1,
                    ..Default::default()
                },
            },
            ..Default::default()
        });
    }
    parameters.push(D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: ranges.len() as u32,
                pDescriptorRanges: ranges.as_ptr(),
            },
        },
        ..Default::default()
    });
    if let Some((register, count)) = trailing_constants {
        parameters.push(D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 { Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: register, Num32BitValues: count, ..Default::default()
            }},
            ..Default::default()
        });
    }
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        ..Default::default()
    };
    let mut blob = None;
    // SAFETY: both parameter ranges and the description outlive serialization.
    unsafe { D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None) }
        .unwrap();
    let blob = blob.unwrap();
    let mut root = std::ptr::null();
    let iid = (&ID3D12RootSignature::IID as *const windows::core::GUID).cast::<Iid>();
    let result = unsafe {
        crate::root::create(
            std::ptr::null(),
            0,
            blob.GetBufferPointer().cast(),
            blob.GetBufferSize(),
            iid,
            &mut root,
        )
    };
    assert_eq!(result, crate::object::S_OK);
    // The returned guest object's first three methods implement IUnknown.
    unsafe { IUnknown::from_raw(root.cast_mut().cast()) }
}

#[test]
#[ignore = "uses VICTORY_TEST_SERIALIZED_LIBRARY and runs two physical D3D12 copy kernels"]
fn serialized_texture_copies_match_cpu() {
    let mut archive =
        File::open(victory_core::env::var_os("VICTORY_TEST_SERIALIZED_LIBRARY").unwrap()).unwrap();
    let header = bytes::<128>(&mut archive, 0);
    assert_eq!(&header[..4], b"PS\0\x09");
    let compute = 128 + word(&header, 0x50) * 112;
    let blobs = compute + word(&header, 0x54) * 24;
    let programs = blobs + word(&header, 0x58) * 8;
    let body = programs + word(&header, 0x5c) * 8;
    let code = body + word(&header, 0x60);
    let host = Host {
        device: crate::host::host().expect("D3D12 host").device.clone(),
    };
    let luid = unsafe { host.device.GetAdapterLuid() };
    let factory: IDXGIFactory4 =
        unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.unwrap();
    let adapter: IDXGIAdapter1 = unsafe { factory.EnumAdapterByLuid(luid) }.unwrap();
    let info = unsafe { adapter.GetDesc1() }.unwrap();
    let end = info
        .Description
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(info.Description.len());
    let software = info.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
    assert!(!software);
    println!(
        "adapter={} luid={:08x}:{:08x} software={software}",
        String::from_utf16_lossy(&info.Description[..end]),
        luid.HighPart,
        luid.LowPart
    );
    for (record, extent, user, slot, srv, uav) in
        [(277, 8u32, 5usize, 1, 73, 6), (1280, 16, 4, 0, 81, 12)]
    {
        let row = bytes::<24>(&mut archive, compute + record * 24);
        let root = guest_root(slot, srv, uav);
        let parts = [
            entry(&mut archive, blobs, body, word(&row, 8)),
            entry(&mut archive, blobs, body, word(&row, 12)),
            entry(&mut archive, programs, code, word(&row, 16)),
            entry(&mut archive, blobs, body, word(&row, 20)),
        ];
        let mut description = vec![root.as_raw() as usize];
        for part in &parts {
            description.extend([part.as_ptr() as usize, part.len()]);
        }
        let mut object: This = std::ptr::null();
        let iid = (&ID3D12PipelineState::IID as *const windows::core::GUID).cast::<Iid>();
        let result = super::super::deserialize_pipeline::<0x218>(
            std::ptr::null(),
            description.as_ptr().cast(),
            iid,
            &mut object,
        );
        assert_eq!(result, crate::object::S_OK, "compute record {record}");
        let _owner = unsafe { IUnknown::from_raw(object.cast_mut().cast()) };
        if victory_core::env::var_os("VICTORY_SERIALIZED_COMPUTE").is_none() {
            // A same-size shader or layout with one changed byte must miss.
            for (i, part) in parts.iter().enumerate() {
                let mut altered = part.clone();
                let last = altered.last_mut().unwrap();
                *last ^= 1;
                let mut crossed = description.clone();
                crossed[1 + 2 * i] = altered.as_ptr() as usize;
                let mut rejected = std::ptr::null();
                let hr = super::super::deserialize_pipeline::<0x218>(
                    std::ptr::null(),
                    crossed.as_ptr().cast(),
                    iid,
                    &mut rejected,
                );
                assert_eq!(hr, crate::object::E_NOTIMPL);
                assert!(rejected.is_null());
            }
        }
        let host_pso = crate::pipeline::host_pipeline(object).expect("real host pipeline");
        let stage = &host_pso.stages[0];
        assert!(host_pso.compute);
        assert_eq!(stage.translated().threads, Some([extent, extent, 1]));
        let (param, width) = stage.user_data.expect("descriptor table root constants");
        assert!(user < width as usize);
        let mut words = vec![0; width as usize];
        // Place the real input at view 1. A failure to apply the table base reads the dummy.
        words[user] = 32;
        let (w, h) = (2 * extent, 3 * extent);
        let pixels: Vec<[f32; 4]> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                [x + 0.125, -y - 0.5, x * 17.0 + y, 0.625 - (i % 13) as f32]
            })
            .collect();
        let dummy = [[99., 98., 97., 96.]];
        let views = [
            View::Texture(1, 1, &dummy),
            View::Texture(w, h, &pixels),
            View::TextureUav(w, h),
        ];
        let dispatch = Dispatch {
            roots: vec![(param, Root::Constants(words))],
            views: &views,
            samplers: &[],
            groups: [2, 3, 1],
        };
        let readback = host
            .dispatch(&host_pso.root, &host_pso.pso, &dispatch)
            .unwrap();
        let expected: Vec<_> = pixels.iter().flat_map(|v| v.map(f32::to_bits)).collect();
        assert_eq!(readback.len(), 1);
        assert_eq!(readback[0].len(), expected.len());
        let wrong = readback[0].iter().zip(&expected).position(|(x, y)| x != y);
        assert!(
            wrong.is_none(),
            "record {record}: first bad word {wrong:?}, actual/expected {:?}",
            wrong.map(|i| (readback[0][i], expected[i]))
        );
        println!(
            "record={record} program={} groups=2x3 threads={extent}x{extent} dimensions={w}x{h} root_slot={slot} sgpr={user} equal_words={}",
            word(&row, 16),
            expected.len()
        );
    }
}

#[test]
#[ignore = "times the default gate against VICTORY_TEST_SERIALIZED_LIBRARY on a physical device"]
fn serialized_copy_filter_full_library() {
    use std::os::windows::io::AsRawHandle;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READONLY, UnmapViewOfFile,
    };
    // Only the directory and matched records are paged in.
    struct Mapping(MEMORY_MAPPED_VIEW_ADDRESS);
    impl Drop for Mapping {
        fn drop(&mut self) {
            unsafe {
                UnmapViewOfFile(self.0);
            }
        }
    }
    assert!(victory_core::env::var_os("VICTORY_SERIALIZED_COMPUTE").is_none());
    if let Some(path) = victory_core::env::var_os("VICTORY_TEST_SERIALIZED_CACHE") {
        let cache = std::path::PathBuf::from(path);
        assert!(cache.join("pipelines").is_dir() && cache.join("shaders").is_dir());
        crate::shader_cache::use_shader_cache(cache.join("shaders"));
        crate::pipeline::use_pipeline_cache(cache.join("pipelines"));
        println!("application_cache={}", cache.display());
    }
    let file = File::open(victory_core::env::var_os("VICTORY_TEST_SERIALIZED_LIBRARY").unwrap()).unwrap();
    let handle = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            std::ptr::null(),
            PAGE_READONLY,
            0,
            0,
            std::ptr::null(),
        )
    };
    assert!(!handle.is_null());
    let map = Mapping(unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0) });
    unsafe { CloseHandle(handle) };
    assert!(!map.0.Value.is_null());
    // SAFETY: a read-only file mapping, kept alive through the whole pass.
    let data = unsafe {
        std::slice::from_raw_parts(
            map.0.Value.cast::<u8>(),
            file.metadata().unwrap().len() as usize,
        )
    };
    let count = word(data, 0x54) as usize;
    let compute = 128 + word(data, 0x50) as usize * 112;
    let blob_table = compute + count * 24;
    let program_table = blob_table + word(data, 0x58) as usize * 8;
    let body = program_table + word(data, 0x5c) as usize * 8;
    let code = body + word(data, 0x60) as usize;
    let part = |table, body: usize, id: u64| {
        let at = table + id as usize * 8;
        let start = body + word(data, at) as usize;
        &data[start..start + word(data, at + 4) as usize]
    };
    let device = crate::host::host()
        .expect("physical test device")
        .device
        .clone();
    let luid = unsafe { device.GetAdapterLuid() };
    let roots = [guest_root(1, 73, 6), guest_root(0, 81, 12), table_root(0, &[
        (D3D12_DESCRIPTOR_RANGE_TYPE_SRV,79), (D3D12_DESCRIPTOR_RANGE_TYPE_UAV,13),
        (D3D12_DESCRIPTOR_RANGE_TYPE_UAV,8),
    ], Some((506,4)))];
    let mut descs = Vec::with_capacity(count);
    for i in 0..count {
        let at = compute + i * 24;
        let parts = [
            part(blob_table, body, word(data, at + 8)),
            part(blob_table, body, word(data, at + 12)),
            part(program_table, code, word(data, at + 16)),
            part(blob_table, body, word(data, at + 20)),
        ];
        let mut desc = [0usize; 9];
        desc[0] = roots[match i { 1280=>1, 668=>2, _=>0 }].as_raw() as usize;
        for (j, p) in parts.iter().enumerate() {
            desc[1 + 2 * j] = p.as_ptr() as usize;
            desc[2 + 2 * j] = p.len();
        }
        descs.push(desc);
    }
    let iid = (&ID3D12PipelineState::IID as *const windows::core::GUID).cast::<Iid>();
    for pass in 0..3 {
        let mut accepted = Vec::new();
        let mut hit_time = Duration::ZERO;
        let begin = Instant::now();
        for (record, desc) in descs.iter().enumerate() {
            let t = Instant::now();
            let mut object = std::ptr::null();
            let hr = super::super::deserialize_pipeline::<0x218>(
                std::ptr::null(),
                desc.as_ptr().cast(),
                iid,
                &mut object,
            );
            if hr == crate::object::S_OK {
                hit_time += t.elapsed();
                let _owner = unsafe { IUnknown::from_raw(object.cast_mut().cast()) };
                accepted.push(record);
            } else {
                assert_eq!(hr, crate::object::E_NOTIMPL);
                assert!(object.is_null());
            }
        }
        let total = begin.elapsed();
        let with_views = victory_shader::reflected_constants::index_hash().is_some()
            && victory_shader::reflected_resources::index_hash().is_some();
        let expected: &[usize] = if with_views { &[277,668,1280] } else { &[277,1280] };
        assert_eq!(accepted, expected);
        println!(
            "pass={pass} adapter_luid={:08x}:{:08x} processed={count} accepted={accepted:?} total_ms={:.3} accepted_ms={:.3} rest_ms={:.3}",
            luid.HighPart,
            luid.LowPart,
            total.as_secs_f64() * 1000.,
            hit_time.as_secs_f64() * 1000.,
            (total - hit_time).as_secs_f64() * 1000.
        );
    }
}
