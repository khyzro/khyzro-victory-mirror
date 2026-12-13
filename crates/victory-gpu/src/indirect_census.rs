//! Temporary O92 census (diagnostics builds only, off unless
//! `VICTORY_INDIRECT_CENSUS` names a directory). Reads back the arguments
//! of indirect executions and logs why records take the clamp.
//! `VICTORY_INDIRECT_CENSUS_MODE=time` only times the CPU side.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;
use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;
use crate::pipeline::host::HostPipeline;

const SLOTS: usize = 12 << 20;
const UNSET: u32 = u32::MAX;

struct Readback {
    buffer: ID3D12Resource,
    data: usize,
}
// SAFETY: a persistently mapped readback buffer kept for the process.
unsafe impl Send for Readback {}
// SAFETY: as above; slots are handed out once.
unsafe impl Sync for Readback {}

#[derive(Clone, Copy)]
struct Note {
    ms: u32,
    frame: u32,
    program: u32,
    kind: u32,
}

#[derive(Default)]
struct Programs {
    ids: HashMap<usize, u32>,
    file: Option<std::fs::File>,
}

struct Census {
    time: bool,
    readback: Option<Readback>,
    notes: Mutex<Vec<Note>>,
    programs: Mutex<Programs>,
    events: Mutex<std::io::BufWriter<std::fs::File>>,
    dir: std::path::PathBuf,
}

static FULL: AtomicU64 = AtomicU64::new(0);
static DIRECT: AtomicU64 = AtomicU64::new(0);
// [calls, total, bind, driver, gaps, gap time] of the resolves, then
// [calls, total] of every other indirect dispatch.
static TIMES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

fn census() -> Option<&'static Census> {
    static C: OnceLock<Option<Census>> = OnceLock::new();
    let mut made = false;
    let c = C.get_or_init(|| {
        let dir = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_INDIRECT_CENSUS")?);
        std::fs::create_dir_all(&dir).ok()?;
        let time = victory_core::env::var("VICTORY_INDIRECT_CENSUS_MODE").is_ok_and(|v| v == "time");
        let readback = if time { None } else {
            let buffer = crate::host::host()?.read_back_buffer((SLOTS * 16) as u64)?;
            let mut at = std::ptr::null_mut();
            // SAFETY: a fresh readback buffer, mapped for the process.
            unsafe { buffer.Map(0, None, Some(&mut at)).ok()? };
            // SAFETY: the whole mapped buffer.
            unsafe { std::ptr::write_bytes(at.cast::<u8>(), 0xff, SLOTS * 16) };
            Some(Readback { buffer, data: at as usize })
        };
        made = true;
        Some(Census {
            time,
            readback,
            notes: Mutex::default(),
            programs: Mutex::new(Programs { ids: HashMap::new(), file: std::fs::File::create(dir.join("programs.tsv")).ok() }),
            events: Mutex::new(std::io::BufWriter::new(std::fs::File::create(dir.join("events.tsv")).ok()?)),
            dir,
        })
    }).as_ref();
    if made && let Some(c) = c {
        std::thread::spawn(move || write(c));
    }
    c
}

fn write(c: &'static Census) {
    let mut out = std::fs::File::create(c.dir.join("args.bin")).ok().map(std::io::BufWriter::new);
    let mut times = std::fs::File::create(c.dir.join("times.tsv")).ok();
    let mut done = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let now = crate::host::now_ms() as u32;
        let notes: Vec<Note> = {
            let notes = c.notes.lock().unwrap_or_else(|e| e.into_inner());
            notes[done..].iter().copied().take_while(|n| now.saturating_sub(n.ms) > 5000).collect()
        };
        if let (Some(out), Some(back)) = (&mut out, &c.readback) {
            for n in &notes {
                // SAFETY: inside the mapped buffer; the slot's list has run
                // (or the sentinel is still there, which is written as such).
                let words = unsafe { ((back.data + done * 16) as *const [u32; 3]).read_volatile() };
                for w in [n.ms, n.frame, n.program, n.kind].into_iter().chain(words) {
                    let _ = out.write_all(&w.to_le_bytes());
                }
                done += 1;
            }
            let _ = out.flush();
        }
        let _ = c.events.lock().unwrap_or_else(|e| e.into_inner()).flush();
        if let Some(f) = &mut times {
            let t = TIMES.each_ref().map(|t| t.swap(0, Relaxed));
            let _ = writeln!(f, "{now}\t{}\t{}\t{}\t{}", crate::frame::current(),
                t.map(|v| v.to_string()).join("\t"), DIRECT.swap(0, Relaxed), FULL.swap(0, Relaxed));
        }
    }
}

fn program(c: &Census, p: &HostPipeline) -> u32 {
    let key = std::ptr::from_ref(p) as usize;
    let mut programs = c.programs.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = programs.ids.get(&key) {
        return id;
    }
    let id = programs.ids.len() as u32;
    programs.ids.insert(key, id);
    if let Some(f) = &mut programs.file {
        let hashes: Vec<_> = p.stages.iter().map(|s| s.shader.hash.as_str()).collect();
        let _ = writeln!(f, "{id}\t{}\t{}\t{}\t{}\t{}\t{}", hashes.join("+"), p.stages.iter().map(|s| s.shader.program_name().to_string()).collect::<Vec<_>>().join("+").replace(['\t', '\n'], " "),
            p.any_stores, p.accesses_uav, p.has_probe, p.mesh_split);
    }
    id
}

fn resolve(p: &HostPipeline) -> bool {
    thread_local! {
        static KNOWN: std::cell::RefCell<HashMap<usize, bool>> = std::cell::RefCell::default();
    }
    p.compute && KNOWN.with_borrow_mut(|known| *known.entry(std::ptr::from_ref(p) as usize).or_insert_with(|| {
        p.stages.first().is_some_and(|s| s.shader.program_name().contains("RaytracingResolve"))
    }))
}

/// Six frames of every 240.
fn sampled() -> bool {
    crate::frame::current() % 240 < 6
}

pub(crate) fn direct_dispatch(p: &HostPipeline) {
    if census().is_some() && resolve(p) {
        DIRECT.fetch_add(1, Relaxed);
    }
}

/// Copies the records' first three words to the readback buffer, after a
/// wait for whatever wrote them.
pub(crate) fn arguments(list: &HostList, p: &HostPipeline, args: &crate::shadow::Shadow, kind: u32, stride: u32, max: u32, arguments: u64, run: &[u64], raw: bool) {
    use crate::list::groups::{access, sync};
    let Some(c) = census() else { return };
    let Some(back) = &c.readback else { return };
    let resolves = resolve(p);
    if !resolves && !(kind == 10 && crate::frame::current() % 240 == 3) {
        return;
    }
    let id = program(c, p);
    let records = if run.is_empty() { max.min(16) as usize } else { run.len() };
    let note = Note {
        ms: crate::host::now_ms() as u32,
        frame: crate::frame::current() as u32,
        program: id,
        kind: kind | u32::from(raw) << 8 | max.min(0xffff) << 16,
    };
    let first = {
        let mut notes = c.notes.lock().unwrap_or_else(|e| e.into_inner());
        if notes.len() + records > SLOTS {
            FULL.fetch_add(records as u64, Relaxed);
            return;
        }
        let first = notes.len();
        notes.extend(std::iter::repeat_n(note, records));
        first
    };
    let barrier = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC((sync::ALL_SHADING | sync::COPY) as i32),
        SyncAfter: D3D12_BARRIER_SYNC(sync::COPY as i32),
        AccessBefore: D3D12_BARRIER_ACCESS((access::UNORDERED_ACCESS | access::COPY_DEST) as i32),
        AccessAfter: D3D12_BARRIER_ACCESS(access::COPY_SOURCE as i32),
    };
    // SAFETY: the translated list is open; both buffers outlive it (the
    // readback buffer for the process, the arguments kept for the execution).
    unsafe {
        list.list.global(&barrier);
        for i in 0..records {
            let at = if run.is_empty() { arguments + i as u64 * u64::from(stride) } else { run[i] };
            if args.left(at) >= 12 {
                list.list.CopyBufferRegion(&back.buffer, ((first + i) * 16) as u64, &args.buffer, args.offset(at), 12);
            }
        }
    }
}

/// One indirect execution of a sampled frame, and the conditions of the raw
/// path it fails.
#[allow(clippy::too_many_arguments)]
pub(crate) fn event(list: &HostList, p: &HostPipeline, args: &crate::shadow::Shadow, (kind, stride, max): (u32, u32, u32),
    arguments: u64, run: &[u64], counted: bool, split: u32, path: &str, bounded: usize, at: u64)
{
    let Some(c) = census() else { return };
    if c.time || !sampled() {
        return;
    }
    let len = run.iter().max().map_or(u64::from(stride) * u64::from(max.max(1)), |l| l - arguments + u64::from(stride));
    let mut why = Vec::new();
    let mut add = |yes: bool, what: &'static str| if yes { why.push(what) };
    add(!run.is_empty(), "run");
    add(split != 1, "split");
    add(!arguments.is_multiple_of(4), "align");
    add(args.left(arguments) < len, "short");
    add(counted, "count");
    add(!crate::indirect::terrain_producer_validated(), "terrain");
    add(crate::indirect::water_indirect_clamp(p, kind), "water");
    add(args.in_place(), "inplace");
    add(!args.in_place() && run.is_empty() && !crate::indirect::direct_ranges((kind, stride, max), (args, arguments), None), "range");
    // The step of a run whose records lie evenly, or zero.
    let step = match run {
        [a, b, ..] if b > a && run.windows(2).all(|w| w[1].wrapping_sub(w[0]) == b - a) => b - a,
        _ => 0,
    };
    let id = program(c, p);
    let mut out = c.events.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(out, "{}\t{}\t{}\t{kind}\t{stride}\t{max}\t{}\t{step}\t{path}\t{}\t{id}\t{}\t{bounded:x}\t{at}\t{:x}",
        crate::host::now_ms(), crate::frame::current(), list.use_id(), run.len(), why.join("+"), args.id(), arguments);
}

thread_local! {
    static LAST: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Times one execution when asked to.
pub(crate) struct Timer {
    start: Option<Instant>,
    class: usize,
}

impl Timer {
    pub(crate) fn start() -> Self {
        Self { start: census().filter(|c| c.time).map(|_| Instant::now()), class: 0 }
    }

    pub(crate) fn pipeline(&mut self, p: &HostPipeline) {
        if self.start.is_some() && p.compute {
            self.class = if resolve(p) { 1 } else { 2 };
        }
    }

    pub(crate) fn part(&self) -> Option<Instant> {
        (self.class == 1).then(Instant::now)
    }

    pub(crate) fn end(&self, part: Option<Instant>, which: usize) {
        if let Some(at) = part {
            TIMES[which].fetch_add(at.elapsed().as_nanos() as u64, Relaxed);
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let Some(start) = self.start else { return };
        let now = Instant::now();
        let ns = (now - start).as_nanos() as u64;
        let last = LAST.replace((self.class == 1).then_some(now));
        match self.class {
            1 => {
                TIMES[0].fetch_add(1, Relaxed);
                TIMES[1].fetch_add(ns, Relaxed);
                if let Some(last) = last {
                    let gap = start.saturating_duration_since(last).as_nanos() as u64;
                    if gap < 50_000 {
                        TIMES[4].fetch_add(1, Relaxed);
                        TIMES[5].fetch_add(gap, Relaxed);
                    }
                }
            }
            2 => {
                TIMES[6].fetch_add(1, Relaxed);
                TIMES[7].fetch_add(ns, Relaxed);
            }
            _ => {}
        }
    }
}
