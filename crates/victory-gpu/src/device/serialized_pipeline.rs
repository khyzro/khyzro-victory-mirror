//! Bounded observations of the title's serialized graphics and compute PSOs.
#[cfg(test)]
mod tests;
use crate::object::{HRESULT, Iid, This};
use std::sync::OnceLock;

// FSPX packet, packet metadata, instructions and program metadata.
// Hardware-verified programs: the 8x8 and 16x16 texture copies, and the
// indexed atomic accumulation with its reflected buffer strides (record 668).
const VERIFIED_PROGRAMS: [[&str; 4]; 3] = [
    [
        "22a54dc72efc73239a64fcc29b6dfd5cb322e747f6875f97839a19bfb7ef9dbc",
        "5ac3c7ab8e775433d1214322fa9a9260be34506abc4e411911773dfa99e524b7",
        "efeb157537104fccd86764130e94af0900d53e2b05e2a24025444d3e1222bb43",
        "fbd3ef35a25291a05a08dec8d2ee4a337c7c095e322203b25de667266103241f",
    ],
    [
        "2762cca494377710e0e3320ba0e013993cc8fdf417727603f0cf1315e273802d",
        "973349bcb7e2a1eb72db7cdf86609db44619bcfd71902aa3b17f36d244fd4985",
        "656fc1ee8cdfbc452054deb7c80c4a6962ab2e128f0dbd0a95e6ee6fbfecdae5",
        "065275b61a2d4f66acb1647923d3ca42de2222fd4fac81c56aa8a1f4fe0e87d0",
    ],
    [
        "47354e50492218388c9172496a083c9f433807c17b7962ff039ff4091e3adfcc",
        "2e201fa6068205090babb57693e4e330d93228e60f62042c8f5a451f9499ba2c",
        "9238536a3394e4715d555fc6d6a42da664e9787fe544360804e019401906f377",
        "e4aec77de3917f776ab7a10955af0e44a080030b98e8ab2ee4454029be6c4128",
    ],
];

enum ComputeMode {
    Off,
    Verified,
    Sample,
    All,
}

pub(super) fn compute(
    desc: *const u8,
    iid: *const Iid,
    out: *mut This,
    call: u32,
) -> Option<HRESULT> {
    static MODE: OnceLock<ComputeMode> = OnceLock::new();
    let mode = MODE.get_or_init(
        || match victory_core::env::var("VICTORY_SERIALIZED_COMPUTE").as_deref() {
            Ok("1") => ComputeMode::All,
            Ok("sample") => ComputeMode::Sample,
            Ok("0") => ComputeMode::Off,
            _ => ComputeMode::Verified,
        },
    );
    if matches!(mode, ComputeMode::Off)
        || (matches!(mode, ComputeMode::Sample) && call > 16)
        || desc.is_null()
        || iid.is_null()
        || out.is_null()
    {
        return None;
    }
    let mut header = [0u8; 72];
    if !crate::host::read_into(desc, &mut header) {
        return None;
    }
    let parts: [(usize, usize); 4] = std::array::from_fn(|index| {
        let at = 8 + 16 * index;
        (
            usize::from_le_bytes(header[at..at + 8].try_into().unwrap()),
            usize::from_le_bytes(header[at + 8..at + 16].try_into().unwrap()),
        )
    });
    let verified = matches!(mode, ComputeMode::Verified);
    if verified && !matches!((parts[2].1, parts[3].1), (320, 184) | (448, 280)) {
        return None;
    }
    // This variant uses the FSPX compute packet and shader records. Other
    // serializer versions stay on the title's fallback path.
    if parts[0].1 != 28
        || parts[1].1 != 20
        || !(4..=4 * 1024 * 1024).contains(&parts[2].1)
        || parts[2].1 % 4 != 0
        || !(24..=128 * 1024).contains(&parts[3].1)
        || parts
            .iter()
            .any(|&(at, size)| at == 0 || at.checked_add(size).is_none())
    {
        return None;
    }
    let mut payload = vec![0; 16 + 4 * 16];
    payload[..4].copy_from_slice(b"FSPX");
    payload[4..8].copy_from_slice(&1u32.to_le_bytes());
    payload[8..12].copy_from_slice(&4u32.to_le_bytes());
    let mut expected = None;
    for (i, ((at, size), kind)) in parts.into_iter().zip([0u32, 1, 6, 7]).enumerate() {
        let base = payload.len();
        payload.resize(base + size, 0);
        if !crate::host::read_into(at as *const u8, &mut payload[base..]) {
            return None;
        }
        if verified {
            let fingerprint = blake3::hash(&payload[base..]).to_hex();
            if i == 0 {
                expected = Some(
                    VERIFIED_PROGRAMS
                        .iter()
                        .find(|row| row[0] == fingerprint.as_str())?,
                );
            } else if expected?[i] != fingerprint.as_str() {
                return None;
            }
        }
        if kind == 7
            && (payload[base..base + 4] != 0x403u32.to_le_bytes()
                || u32::from_le_bytes(payload[base + 4..base + 8].try_into().unwrap()) as usize
                    != size - 20)
        {
            return None;
        }
        let entry = 16 + i * 16;
        payload[entry..entry + 4].copy_from_slice(&kind.to_le_bytes());
        payload[entry + 4..entry + 8].copy_from_slice(&(base as u32).to_le_bytes());
        payload[entry + 8..entry + 12].copy_from_slice(&(size as u32).to_le_bytes());
    }
    let size = payload.len() as u32;
    payload[12..16].copy_from_slice(&size.to_le_bytes());
    let program = victory_shader::native::fspx_program(&payload).ok()?;
    let victory_shader::native::StageIo::Cs(ref state) = program.io else {
        return None;
    };
    if state.threads.contains(&0)
        || state.threads.into_iter().try_fold(1u32, u32::checked_mul)? > 1024
    {
        return None;
    }
    let container = victory_shader::dxbc::build(&[(victory_shader::dxbc::FourCC::ACCC, &payload)]);
    let result = crate::pipeline::from_serialized(&[("compute", &container)], None, iid, out);
    if result >= 0 {
        tracing::info!(pipeline = ?unsafe { *out }, frame = crate::frame::current(),
            hash = %&blake3::hash(&container).to_hex()[..16], "deserialized a compute pipeline on the host");
    }
    Some(result)
}

/// Two verified PS/VS pairs run under four measured fixed states.
/// Read compiler reflection from the local extracted inputs only.
pub(super) fn graphics(desc: *const u8, iid: *const Iid, out: *mut This) -> Option<HRESULT> {
    static DIRECTORY: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    let directory = DIRECTORY
        .get_or_init(|| {
            if victory_core::env::var_os("VICTORY_SERIALIZED_GRAPHICS").is_some_and(|v| v == "0") {
                return None;
            }
            victory_core::env::var_os("VICTORY_SERIALIZED_GRAPHICS_TEMPLATES")
                .map(std::path::PathBuf::from)
                .or_else(crate::pipeline::serialized_blit_directory)
                .filter(|p| p.is_dir())
        })
        .as_ref()?;
    if desc.is_null() || iid.is_null() || out.is_null() {
        return None;
    }
    let mut header = [0u8; 104];
    if !crate::host::read_into(desc, &mut header) {
        return None;
    }
    let parts = header[8..].as_chunks::<16>().0;
    let read = |index: usize, min: usize, max: usize| -> Option<Vec<u8>> {
        let (ptr, size) = parts[index].split_at(8);
        let ptr = usize::from_le_bytes(ptr.try_into().ok()?);
        let size = usize::from_le_bytes(size.try_into().ok()?);
        if ptr == 0 || ptr.checked_add(size).is_none() || !(min..=max).contains(&size) {
            return None;
        }
        let mut bytes = vec![0; size];
        crate::host::read_into(ptr as *const u8, &mut bytes).then_some(bytes)
    };
    let packet = read(0, 388, 388)?;
    let declaration = read(1, 188, 188)?;
    let graphics = crate::pipeline::serialized_blit_state(&packet, &declaration)?;
    let hdr = blake3::hash(&packet).to_hex().as_str()
        == "73eb7d06cf173ad807d159a2b045f2d4882701f3a78dc6b3119271f8b3405939";
    let (pixel, pixel_meta, vertex, vertex_meta) = if hdr {
        (
            "lib_ps_00844.dxbc",
            "d3e4faf65e73f6ed5a4c6b3b1ec566229f387b1cc0eee5b0c523fc2ddded72fd",
            "lib_vs_00845.dxbc",
            "607d8156613f34e949768d0f665b00cdd0c3b92f67a4490fc8e4ffbb460e776a",
        )
    } else {
        (
            "lib_ps_00842.dxbc",
            "70a50efbd7c03b0e22e83ec7c2fe1d2abfd594abf47ab4e8a7285a40e91005b2",
            "lib_vs_00843.dxbc",
            "f97323c1cbb16cad2a6194d95350011a9606324f4e6d4826e284072f4b20549f",
        )
    };
    let stage = |index, file, stamp| {
        let raw = read(index, 320, 768)?;
        let metadata = read(index + 1, 208, 752)?;
        if blake3::hash(&metadata).to_hex().as_str() != stamp
            || victory_shader::serialized_blit::template_file(&raw)? != file
        {
            return None;
        }
        let reflection = std::fs::read(directory.join(file)).ok()?;
        victory_shader::serialized_blit::container(&raw, &reflection)
    };
    let ps = stage(2, pixel, pixel_meta)?;
    let vs = stage(4, vertex, vertex_meta)?;
    let result = crate::pipeline::from_serialized(
        &[("vertex", &vs), ("pixel", &ps)],
        Some(graphics),
        iid,
        out,
    );
    if result >= 0 {
        tracing::info!(pipeline = ?unsafe { *out }, pixel, vertex, frame = crate::frame::current(),
            "deserialized a graphics pipeline on the host");
    }
    Some(result)
}

pub(super) fn observe(slot: usize, call: u32, desc: *const u8) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| crate::switch::on("VICTORY_PIPELINE_DESCRIPTION_PROBE")) || call > 8
    {
        return;
    }
    // The sampled descriptions contain alternating addresses and short lengths.
    // The graphics and compute walks have different numbers of these pairs.
    let pairs = if slot == 0x218 { 4 } else { 6 };
    let mut header = [0u8; 104];
    let header = &mut header[..8 + pairs * 16];
    if !crate::host::read_into(desc, header) {
        return;
    }
    for (index, pair) in header[8..].as_chunks::<16>().0.iter().enumerate() {
        let at = usize::from_le_bytes(pair[..8].try_into().unwrap());
        let size = usize::from_le_bytes(pair[8..].try_into().unwrap());
        if at < 0x10000 || size == 0 || size > (512 << 10) || at.checked_add(size).is_none() {
            continue;
        }
        let mut bytes = vec![0; size];
        let readable = crate::host::read_into(at as *const u8, &mut bytes);
        let prefix = if readable {
            &bytes[..bytes.len().min(32)]
        } else {
            &[]
        };
        let digest = readable.then(|| blake3::hash(&bytes).to_hex());
        tracing::info!(
            slot,
            call,
            index,
            size,
            readable,
            prefix = format_args!("{prefix:02x?}"),
            digest = digest.as_deref().unwrap_or(""),
            "serialized pipeline component"
        );
        if readable && slot == 0x1c8 && call <= 4 && index < 2 && bytes.len() <= 1024 {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            tracing::info!(
                slot,
                call,
                index,
                size,
                hex,
                "serialized graphics packet bytes"
            );
        }
    }
}
