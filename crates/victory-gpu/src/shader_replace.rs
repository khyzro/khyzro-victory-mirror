//! Opt-in hand-compiled DXIL shader replacements chosen by the title program's
//! hash (`VICTORY_SHADER_REPLACE=<dir>`, or an existing `shader-replace` folder
//! beside the executable).
//!
//! When neither `VICTORY_SHADER_REPLACE` is set nor a local `shader-replace`
//! folder exists, this module is a zero-overhead no-op.
//!
//! Each replacement file is named `<16 lower-case hex digits>.<stage>.dxil`
//! where `<stage>` is `vertex`, `pixel`, `compute`, `mesh`, or `geometry`.
//! Only the shader code (`HostShader::dxil`) is replaced: translation (or the
//! shader cache) still provides the host root-signature and user-data
//! interface, and the replacement's `PSV0` resource bindings are verified to be
//! a subset of that interface before swapping. Containers with their own root
//! signature (`RTS0`) or a mismatched stage are refused, and containers
//! compiled without validation (`-Vd`, zero digest) have their DXBC MD5 digest
//! populated automatically.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use victory_shader::emit::{HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, USER_DATA_SPACE};
use victory_shader::{Container, DxilProgram, FourCC, ShaderKind};

/// Stages supported for DXIL overrides.
const STAGES: [(&str, ShaderKind); 5] = [
    ("vertex", ShaderKind::Vertex),
    ("pixel", ShaderKind::Pixel),
    ("compute", ShaderKind::Compute),
    ("mesh", ShaderKind::Mesh),
    ("geometry", ShaderKind::Geometry),
];

/// DXIL resource kind for `RaytracingAccelerationStructure` in PSV0 v1+.
const KIND_STRUCTURE: u32 = 16;

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy)]
struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3..=5 SRV (typed, raw, structured),
    /// 6..=9 UAV (typed, raw, structured, structured with counter).
    kind: u32,
    space: u32,
    lower: u32,
    upper: u32,
    /// `RaytracingAccelerationStructure` (kind 16 in PSV0 v1+).
    structure: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with a counter"),
            _ => ('?', "resource of unknown type"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

/// One validated `.dxil` override file.
struct ReplaceFile {
    path: PathBuf,
    bytes: Vec<u8>,
    blake3: [u8; 32],
    digest_set: bool,
    bindings: Vec<Binding>,
}

static FILES: OnceLock<HashMap<(String, &'static str), ReplaceFile>> = OnceLock::new();
static REPLACED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Returns `(replaced_count, refused_count)` since process start.
pub fn counts() -> (u64, u64) {
    (REPLACED.load(Relaxed), REFUSED.load(Relaxed))
}

fn folder() -> Option<PathBuf> {
    if let Some(dir) = victory_core::env::var_os("VICTORY_SHADER_REPLACE") {
        let p = PathBuf::from(dir);
        if !p.as_os_str().is_empty() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let at = exe.parent()?;
    let candidate = at.join("shader-replace");
    candidate.is_dir().then_some(candidate)
}

fn layout_folder(root: &Path, views: u32, raw: u32) -> PathBuf {
    root.join(format!("views-{views}-raw-{raw}"))
}

/// Broader heaps move the raw twins and the null index used in compiled DXIL.
#[cfg(windows)]
pub(crate) fn supports_view_layout(views: u32, raw: u32) -> bool {
    folder().is_none_or(|dir| !dir.is_dir() || layout_folder(&dir, views, raw).is_dir())
}

fn files() -> &'static HashMap<(String, &'static str), ReplaceFile> {
    FILES.get_or_init(|| {
        let Some(mut dir) = folder() else {
            return HashMap::new();
        };
        // Pipeline keys can ask for a digest before translating any shader.
        // Choose the device layout before caching the replacement directory.
        #[cfg(windows)]
        crate::descriptor::host::probe_view_limit();
        let views = victory_shader::emit::view_heap_limit() + 1;
        if views > 1 << 21 {
            dir = layout_folder(&dir, views, victory_shader::emit::raw_views());
        }
        read_dir(&dir)
    })
}

fn read_dir(dir: &Path) -> HashMap<(String, &'static str), ReplaceFile> {
    let mut map = HashMap::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(folder = %dir.display(), error = %e, "shader replacements: folder could not be read");
            return map;
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "dxil"))
        .collect();
    paths.sort();
    let mut refused = 0u64;
    for path in paths {
        match load_file(&path) {
            Ok((key, file)) => {
                map.insert(key, file);
            }
            Err(why) => {
                refused += 1;
                tracing::warn!(file = %path.display(), "shader replacement refused: {why}; the translation is used");
            }
        }
    }
    REFUSED.fetch_add(refused, Relaxed);
    tracing::info!(
        folder = %dir.display(),
        usable = map.len(),
        refused,
        "shader replacements: folder read"
    );
    map
}

fn parse_key(name: &str) -> Option<(String, &'static str, ShaderKind)> {
    let stem = name.strip_suffix(".dxil")?;
    let (hash, stage) = stem.split_once('.')?;
    if hash.len() != 16 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    STAGES
        .iter()
        .find(|s| s.0 == stage)
        .map(|s| (hash.to_owned(), s.0, s.1))
}

fn load_file(path: &Path) -> Result<((String, &'static str), ReplaceFile), String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let Some((hash, stage, kind)) = parse_key(name) else {
        return Err("not named <16 lower-case hex digits>.<vertex|pixel|compute|mesh|geometry>.dxil".to_owned());
    };
    let bytes = std::fs::read(path).map_err(|e| format!("unreadable: {e}"))?;
    let file = parse_container(path.to_owned(), stage, kind, bytes)?;
    Ok(((hash, stage), file))
}

fn parse_container(path: PathBuf, stage: &'static str, kind: ShaderKind, mut bytes: Vec<u8>) -> Result<ReplaceFile, String> {
    let c = Container::parse(&bytes).map_err(|e| format!("its container does not parse ({e})"))?;
    let declared_size = bytes
        .get(24..28)
        .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")) as usize)
        .unwrap_or(0);
    if declared_size != bytes.len() {
        return Err(format!("{} bytes, its container {}", bytes.len(), declared_size));
    }
    let part = c.part(FourCC::DXIL).ok_or("a container without a DXIL part")?;
    let program = DxilProgram::parse(part.data).map_err(|e| format!("its DXIL part does not parse: {e}"))?;
    if program.kind != kind {
        return Err(format!("a {:?} program, named {stage}", program.kind));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("it has a root signature of its own (RTS0); the host's is made from the translation".to_owned());
    }
    let bindings = parse_bindings(&c)?;
    let digest = victory_shader::emit::container_digest(&bytes);
    let digest_set = bytes[4..20] != digest;
    if digest_set {
        bytes[4..20].copy_from_slice(&digest);
    }
    let blake3 = *blake3::hash(&bytes).as_bytes();
    Ok(ReplaceFile {
        path,
        bytes,
        blake3,
        digest_set,
        bindings,
    })
}

fn parse_bindings(c: &Container<'_>) -> Result<Vec<Binding>, String> {
    let psv = c
        .part(FourCC::PSV0)
        .ok_or("no PSV0 part: its bindings cannot be checked")?
        .data;
    let word = |at: usize| {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "a PSV0 part cut short".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource records of {stride} bytes"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// (Ported from ReVIctory `shader_replace.rs`, c57b068, without its
/// ray-tracing structures: this build binds none as root SRVs.)
fn is_tlas_slot(_slot: u8) -> bool {
    false
}

fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r));
    match b.kind {
        2 => (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0) || root(&host.root_cbvs),
        4 => root(&host.root_srvs) && u8::try_from(register).is_ok_and(is_tlas_slot) == b.structure,
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

fn interface_summary(host: &HostShader) -> String {
    let slots = |s: &[u8]| s.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let user = host
        .user_data
        .iter()
        .map(|u| format!("{}:{}/{:?}/{}", u.index, u.slot, u.root, u.dword))
        .collect::<Vec<_>>()
        .join(" ");
    let (structures, raw): (Vec<u8>, Vec<u8>) = host.root_srvs.iter().copied().partition(|&s| is_tlas_slot(s));
    format!(
        "user data b0 space0 {} dwords [{user}]; root CBVs b space1 [{}]; raw SRVs t space1 [{}]; structures t \
         space1 [{}]; raw UAVs u space1 [{}]; immediate samplers s0..s{} space0",
        host.user_data_dwords(),
        slots(&host.root_cbvs),
        slots(&raw),
        slots(&structures),
        slots(&host.root_uavs),
        host.static_samplers.len() as i64 - 1,
    )
}

fn lookup(hash: &str, stage: &str) -> Option<&'static ReplaceFile> {
    let stage = STAGES.iter().find(|s| s.0 == stage)?.0;
    files().get(&(hash.to_owned(), stage))
}

/// Returns whether any validated DXIL override files are active.
pub fn has_any() -> bool {
    !files().is_empty()
}

/// Returns the replacement file's BLAKE3 digest if an active override exists
/// for `(hash, stage)`, so host pipeline-library keys separate overridden PSOs
/// from translated ones.
pub fn key_digest(hash: &str, stage: &str) -> Option<&'static [u8; 32]> {
    lookup(hash, stage).map(|f| &f.blake3)
}

/// Applies a validated DXIL override to `host` if one is loaded for
/// `(hash, stage)` and its `PSV0` bindings fit `host`'s declared root
/// signature. Returns the override's path when applied.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> Option<&'static Path> {
    let file = lookup(hash, stage)?;
    if let Err(why) = apply_file(file, host) {
        REFUSED.fetch_add(1, Relaxed);
        tracing::warn!(
            hash,
            stage,
            file = %file.path.display(),
            "shader replacement refused: {why}; the translation is used"
        );
        return None;
    }
    REPLACED.fetch_add(1, Relaxed);
    tracing::info!(
        hash,
        stage,
        file = %file.path.display(),
        bytes = file.bytes.len(),
        digest = if file.digest_set { "set" } else { "kept" },
        interface = %interface_summary(host),
        "shader replaced"
    );
    Some(&file.path)
}

fn apply_file(file: &ReplaceFile, host: &mut HostShader) -> Result<(), String> {
    let undeclared = file.bindings.iter().find_map(|b| {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        (unbounded || (b.lower..=b.upper).any(|r| !declared(host, b, r))).then_some(b)
    });
    if let Some(b) = undeclared {
        return Err(format!(
            "it binds {b}, which the host does not declare for this program (it declares: {})",
            interface_summary(host)
        ));
    }
    host.dxil = file.bytes.clone();
    Ok(())
}
