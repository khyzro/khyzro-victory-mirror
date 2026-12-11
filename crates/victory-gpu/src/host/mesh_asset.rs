//! Lifecycle of the camera-identified 34,992-byte mesh view, across copied
//! descriptor tables and independent of visible pixel coverage.
use crate::{descriptor, shadow::Shadow};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const LEN: u64 = 34_992;
const ALTERNATE: u64 = 23_248;
const HEADER: [u8; 12] = [0x30, 0, 0, 0x80, 0x82, 0x17, 0, 0, 0xcd, 0x13, 0, 0];

#[derive(Default)]
struct Candidate {
    length: u64,
    home: Weak<Shadow>,
    home_id: u64,
    name: Option<u64>,
    seen: bool,
    last_bind: Option<u64>,
    last_probe: Option<u64>,
}
static CANDIDATES: Mutex<BTreeMap<u64, Candidate>> = Mutex::new(BTreeMap::new());
static NEXT: AtomicU64 = AtomicU64::new(0);
#[derive(Default)]
struct WrittenPrefix {
    address: u64,
    offset: usize,
    last: [Option<u64>; 2],
}
static HOMES: Mutex<BTreeMap<u64, Vec<WrittenPrefix>>> = Mutex::new(BTreeMap::new());
static HOME_IDS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_MESH_ASSET").is_some_and(|v| v == "1"))
}

/// Observe both mutually exclusive native inputs at the emulated API
/// boundary, before the host prepares a PSO or edits an indirect argument.
pub(crate) fn decision(table: u64, phase: &'static str, detail: impl FnOnce() -> String) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| victory_core::env::var_os("VICTORY_MESH_DECISION").is_some_and(|v| v == "1"))
        || table == 0
        || !(56_000..=100_000).contains(&super::now_ms())
    {
        return;
    }
    static STAMPS: Mutex<BTreeMap<(&'static str, u64), u64>> = Mutex::new(BTreeMap::new());
    // Tables have different lengths. Reading via the host's guarded copy
    // also handles a short table ending at the last mapped page.
    let mut raw = [0; 44];
    let Some(at) = table.checked_add(64) else {
        return;
    };
    if !super::read_into(at as *const u8, &mut raw) {
        return;
    }
    let mut detail = Some(detail);
    for (i, size, prefix) in [
        (0, 2912u64, [0x80000005u32, 0x1aa, 0x22b]),
        (32, LEN, [0x80000030, 0x1782, 0x13cd]),
        (32, ALTERNATE, [0x80000021, 0xf1a, 0xe21]),
    ] {
        let words = std::array::from_fn(|n| {
            u32::from_le_bytes(raw[i + 4 * n..i + 4 * n + 4].try_into().unwrap())
        });
        let Some(view) = descriptor::reported_view(words) else {
            continue;
        };
        let Some((address, len)) = descriptor::host::buffer_range(&view) else {
            continue;
        };
        if len != size {
            continue;
        }
        let frame = crate::queue::presented() + 1;
        let mut stamps = STAMPS.lock().unwrap_or_else(|e| e.into_inner());
        if stamps.get(&(phase, address)) == Some(&frame) {
            continue;
        }
        let mut head = [0; 12];
        if !super::read_into(address as *const u8, &mut head)
            || !head
                .chunks_exact(4)
                .zip(prefix)
                .all(|(b, n)| u32::from_le_bytes(b.try_into().unwrap()) == n)
        {
            continue;
        }
        stamps.insert((phase, address), frame);
        drop(stamps);
        model_callers(phase, address, len);
        line(
            phase,
            address,
            format_args!(
                "len={len} table={table:x} {}",
                detail.take().map(|f| f()).unwrap_or_default()
            ),
        );
    }
}

/// Sample the source of the two measured clothing draw paths. Keep the
/// decision trace cheap after a first stack per model, phase and camera era.
fn model_callers(phase: &'static str, address: u64, len: u64) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| victory_core::env::var_os("VICTORY_MESH_DECISION_CALLERS").is_some_and(|v| v == "1")) {
        return;
    }
    if phase == "input_direct" || phase == "input_indirect" {
        clothing_level_inputs(address, len);
    }
    static SEEN: Mutex<std::collections::BTreeSet<(&'static str,u64,u64)>> =
        Mutex::new(std::collections::BTreeSet::new());
    let era = super::now_ms() / 10_000;
    if !SEEN.lock().unwrap_or_else(|e| e.into_inner()).insert((phase,len,era)) {
        return;
    }
    let mut callers = [std::ptr::null_mut(); 30];
    // SAFETY: capture the current thread into the local, bounded array.
    let count = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1, callers.len() as u32, callers.as_mut_ptr(), std::ptr::null_mut(),
        )
    } as usize;
    let modules = callers[..count].iter().filter_map(|frame| {
        crate::titlewrite::place(*frame as usize).map(|(name, rva)|format!("{name}+{rva:x}"))
    }).collect::<Vec<_>>().join(" ");
    line("callers", address, format_args!("len={len} phase={phase} frames={count} {modules}"));
}

/// Debug only: read the renderer's three level inputs while it is recording
/// the measured shirt draw. Match both known return sites in this exact
/// image and decode only the fields supported by its x64 calling convention.
fn clothing_level_inputs(address: u64, length: u64) {
    use std::ptr::null_mut;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, RtlCaptureContext, RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits;
    #[repr(C,align(16))]
    struct Aligned(CONTEXT);
    let mut snapshot = Aligned(CONTEXT::default());
    let ctx = &mut snapshot.0;
    let (mut lo, mut hi) = (0, 0);
    // SAFETY: both APIs write to aligned storage owned by this thread.
    unsafe { GetCurrentThreadStackLimits(&mut lo,&mut hi); RtlCaptureContext(ctx); }
    fn value<const N: usize>(address:u64,offset:u64)->Option<[u8;N]> {
        let mut v=[0;N];
        super::read_into(address.checked_add(offset)? as *const u8,&mut v).then_some(v)
    }
    // Filled at the level site, completed by the scene record loop
    // (`FUN_140139bb0`) further up, which calls the draw object at 0x139ed6
    // with R15 = record list, R14 = record offset, R13 = draw object.
    let mut level: Option<(String, u64, u64, u64)> = None;
    for _ in 0..30 {
        let sp=ctx.Rsp as usize;
        if ctx.Rip==0 || sp<lo || sp>hi.saturating_sub(8) {break;}
        let mut image=0;
        // SAFETY: the operating system identifies the function on this stack.
        let entry=unsafe { RtlLookupFunctionEntry(ctx.Rip,&mut image,null_mut()) };
        let site=ctx.Rip.wrapping_sub(image);
        let ours = || crate::titlewrite::place(ctx.Rip as usize).is_some_and(|(module,_)|
            module.eq_ignore_ascii_case("victory-image-b99f876b74d4a77f.dll"));
        if level.is_none() && matches!(site,0x35b4ab6 | 0x35b4c72) && ours() {
            let Some(model)=value(ctx.R14,0x158).map(u64::from_le_bytes) else {return;};
            let (Some([mask]),Some([floor]),Some([flags]),Some(pass),Some([variant]),
                Some(fade), Some([extra]), Some(options)) = (
                value(ctx.Rbx,9),value(ctx.R15,0xcc),value(model,0x54),value::<4>(ctx.Rbx,0),
                value(ctx.R14,0x121),value::<4>(model,0x50),value(ctx.Rsp,0x108),
                value::<4>(ctx.Rsp,0x110)) else {return;};
            let fine_level = (site==0x35b4ab6).then_some(ctx.Rbp as u8);
            // `FUN_144e72600` reads the level from `[object+0x150]+0x3d`;
            // `FUN_14523af50` copies `model+0x3d` into `model+0x54`.
            let drawable = value::<8>(ctx.R14,0x150).map(u64::from_le_bytes).unwrap_or(0);
            let ready = value::<1>(model,0x3d).map(|[b]| b).unwrap_or(0xff);
            let drawable_ready = value::<1>(drawable,0x3d).map(|[b]| b).unwrap_or(0xff);
            let model_170 = value::<4>(model,0x170).map(u32::from_le_bytes).unwrap_or(u32::MAX);
            level = Some((format!(
                "len={length} path={} draw_object={:x} model={model:x} drawable={drawable:x} ready={ready:02x} drawable_ready={drawable_ready:02x} model_170={model_170:x} request={:x} pass={} mask={} floor={floor} floor_base={:x} model_flags={flags} fine_level={fine_level:?} variant={variant} fade={} extra={extra} options={:x}",
                if fine_level.is_some() {"detailed"} else {"coarse"}, ctx.R14, ctx.Rbx,
                u32::from_le_bytes(pass),mask&31,ctx.R15,f32::from_le_bytes(fade),u32::from_le_bytes(options)),
                ctx.R14, model, ctx.R15));
            let second = if drawable != 0 && drawable != model {
                ("drawable_ready", drawable + 0x3d, 1)
            } else {
                ("model_flags", model + 0x54, 1)
            };
            let (object, path_detailed) = (ctx.R14, fine_level.is_some());
            super::lod_watch::watch(object, image, [
                ("model_ready", model + 0x3d, 1),
                second,
                ("floor", ctx.R15 + 0xcc, 1),
                ("model_170", model + 0x170, 4),
            ], || format!("path_len={length} detailed={path_detailed} draw_object={object:x} model={model:x} drawable={drawable:x}"));
        } else if site == 0x139ed9 && ours() {
            let Some((text, object, _model, _floor_base)) = level.take() else { break; };
            let list = value::<8>(ctx.R15, 0x28).map(u64::from_le_bytes).unwrap_or(0);
            let count = value::<4>(ctx.R15, 0x24).map(u32::from_le_bytes).unwrap_or(0);
            let record = list.checked_add(ctx.R14).filter(|_| list != 0).unwrap_or(0);
            let raw = value::<32>(record, 0).unwrap_or([0; 32]);
            let held = u64::from_le_bytes(raw[8..16].try_into().unwrap());
            line("level", address, format_args!(
                "{text} records={:x} record_count={count} record_offset={:x} record={record:x} record_object={held:x} record_object_matches={} record_word1c={:04x} record_word1e={:04x} record_bytes={raw:02x?}",
                ctx.R15, ctx.R14, held == ctx.R13 && held == object,
                u16::from_le_bytes([raw[0x1c], raw[0x1d]]), u16::from_le_bytes([raw[0x1e], raw[0x1f]])));
            return;
        }
        if entry.is_null() {
            // SAFETY: checked above against the bounds of our own stack.
            ctx.Rip=unsafe {(sp as *const u64).read()};
            ctx.Rsp+=8;
        } else {
            let (mut data,mut frame)=(null_mut(),0);
            // SAFETY: the function table and current context belong to the
            // same native thread, and the write destination is 16-byte aligned.
            unsafe { RtlVirtualUnwind(UNW_FLAG_NHANDLER,image,ctx.Rip,entry,ctx,&mut data,&mut frame,null_mut()); }
        }
    }
    // The record loop was not found above the level site.
    if let Some((text, ..)) = level {
        line("level", address, format_args!("{text} record=none"));
    }
}

fn line(kind: &str, address: u64, text: std::fmt::Arguments<'_>) {
    static LOG: OnceLock<Option<Mutex<File>>> = OnceLock::new();
    let Some(out) = LOG.get_or_init(|| {
        let dir = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_GEOMETRY_PROBE")?);
        Some(Mutex::new(File::create(dir.join("mesh-asset.tsv")).ok()?))
    }) else {
        return;
    };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(
        out,
        "{}\t{}\t{kind}\t{address:x}\t{text}",
        super::now_ms(),
        crate::queue::presented() + 1
    );
}

fn fingerprint(address: u64, target: &mut Candidate) {
    let mut header = [0; 64];
    let expected = match target.length {
        LEN => HEADER,
        ALTERNATE => [0x21, 0, 0, 0x80, 0x1a, 0x0f, 0, 0, 0x21, 0x0e, 0, 0],
        _ => return,
    };
    if !super::read_into(address as *const u8, &mut header) || !header.starts_with(&expected) {
        if target.name.take().is_some() {
            line("changed", address, format_args!("prefix={header:02x?}"));
        }
        return;
    }
    if target.name.is_some() {
        return;
    }
    let mut bytes = vec![0; target.length as usize];
    if !super::read_into(address as *const u8, &mut bytes) {
        return;
    }
    let hash = bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    });
    target.name = Some(hash);
    line(
        "content",
        address,
        format_args!(
            "fnv64={hash:016x} head={:02x?} tail={:02x?}",
            &bytes[..64],
            &bytes[bytes.len() - 32..]
        ),
    );
}

pub(crate) fn created(handle: u64, view: &descriptor::View) {
    if !on() {
        return;
    }
    let buffer = match view {
        descriptor::View::Placed(false, resource, desc) => resource[0] == 1 && desc[1] == 1,
        descriptor::View::Shader(_, Some(desc)) => desc[1] == 1,
        _ => false,
    };
    if !buffer {
        return;
    }
    let Some((address, len @ (LEN | ALTERNATE))) = descriptor::host::buffer_range(view) else {
        return;
    };
    let mut map = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    let c = map.entry(address).or_default();
    if c.length != len {
        *c = Candidate {
            length: len,
            ..Default::default()
        };
    }
    if !c.seen {
        c.seen = true;
        line("descriptor", address, format_args!("handle={handle:x}"));
    }
    fingerprint(address, c);
}

pub(crate) fn home(address: u64, len: u64, shadow: &Arc<Shadow>) {
    if !matches!(len, LEN | ALTERNATE) || !on() {
        return;
    }
    let mut map = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    let c = map.entry(address).or_default();
    if c.length != len {
        *c = Candidate {
            length: len,
            ..Default::default()
        };
    }
    if c.home_id != shadow.id() {
        c.home_id = shadow.id();
        c.home = Arc::downgrade(shadow);
        line(
            "home",
            address,
            format_args!(
                "id={} offset={} card={}",
                shadow.id(),
                shadow.offset(address),
                shadow.carded()
            ),
        );
        let mut homes = HOMES.lock().unwrap_or_else(|e| e.into_inner());
        let ranges = homes.entry(shadow.id()).or_default();
        if !ranges.iter().any(|r| r.address == address) {
            ranges.push(WrittenPrefix {
                address,
                offset: shadow.offset(address) as usize,
                last: [None, None],
            });
        }
        HOME_IDS.fetch_or(1 << (shadow.id() % 64), Ordering::Relaxed);
    }
    fingerprint(address, c);
}

/// Globally observe real, completed staging writes and GPU copy commands.
/// If a backing has not yet acquired a descriptor, the ordinary compact
/// transfer history can still recover earlier matching buffer offsets.
pub(crate) fn copied(source: u64, id: u64, from: usize, to: usize) {
    if !on() || HOME_IDS.load(Ordering::Relaxed) & (1 << (id % 64)) == 0 {
        return;
    }
    let mut homes = HOMES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ranges) = homes.get_mut(&id) else {
        return;
    };
    let ms = super::now_ms();
    for r in ranges {
        if from > r.offset || to < r.offset + 64 {
            continue;
        }
        let prev = &mut r.last[(source - 1) as usize];
        if prev.is_none_or(|p| ms.saturating_sub(p) >= 500) {
            line(
                if source == 1 { "staged" } else { "upload" },
                r.address,
                format_args!("id={id} from={from} to={to}"),
            );
            *prev = Some(ms);
        }
    }
}

/// Capture the actual host command's bound table even if no target pixels
/// change. Inspect the geometry slot identified by the known detailed draw.
pub(crate) fn bound(table: u64, shaders: impl FnOnce() -> String, kind: &str) {
    if !on() || table == 0 {
        return;
    }
    let Some(view) = descriptor::view(table + 24 * 4) else {
        return;
    };
    let Some((address, len)) = descriptor::host::buffer_range(&view) else {
        return;
    };
    if !matches!(len, LEN | ALTERNATE) {
        static OBSERVED: AtomicU64 = AtomicU64::new(0);
        let n = OBSERVED.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n % 256 == 0 {
            line(
                "other",
                address,
                format_args!("n={n} len={len} kind={kind}"),
            );
        }
        return;
    }
    let mut map = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    let c = map.entry(address).or_default();
    if c.length != len {
        *c = Candidate {
            length: len,
            ..Default::default()
        };
    }
    fingerprint(address, c);
    let frame = crate::queue::presented() + 1;
    if c.name.is_some() && c.last_bind != Some(frame) {
        let stages = shaders();
        line(
            "bound",
            address,
            format_args!("table={table:x} kind={kind} stages={stages}"),
        );
        c.last_bind = Some(frame);
    }
}

/// Only existing regular SRV backings are eligible. Never create a shadow,
/// request residency, refresh bytes, or manufacture a title draw to inspect it.
pub(crate) fn sample(ms: u64) -> Option<(u64, u64, Arc<Shadow>)> {
    if !on() {
        return None;
    }
    let next = NEXT.load(Ordering::Relaxed);
    if ms < next
        || NEXT
            .compare_exchange(next, ms + 150, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return None;
    }
    let mut map = CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    for (address, c) in map.iter_mut() {
        fingerprint(*address, c);
    }
    let (&address, c) = map
        .iter_mut()
        .filter(|(_, c)| c.name.is_some() && c.home.strong_count() != 0)
        .min_by_key(|(_, c)| c.last_probe)?;
    let shadow = c.home.upgrade()?;
    if shadow.left(address) < c.length
        || shadow.offset(address).checked_add(c.length)? > shadow.width()
    {
        return None;
    }
    c.last_probe = Some(ms);
    Some((address, c.length, shadow))
}

pub(crate) fn fenced(
    address: u64,
    shadow: &Shadow,
    head: &[u8],
    tail: &[u8],
    recorded: u64,
    submitted: u64,
) {
    line(
        "gpu",
        address,
        format_args!(
            "id={} recorded={recorded} submitted={submitted} head={head:02x?} tail={tail:02x?}",
            shadow.id()
        ),
    );
}
