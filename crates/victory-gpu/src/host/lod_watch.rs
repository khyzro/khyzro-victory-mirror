//! Debug only (`VICTORY_LOD_WATCH=1`): hardware write watches on the three
//! inputs of the measured shirt's level choice, so the title code that first
//! writes each of them is named, with the value it wrote and when.
//!
//! The caller names up to four (address, length) slots per draw object; the
//! names travel with the arm line.
//!
//! The handler only copies the trapping context into a fixed ring; a helper
//! thread arms new threads, drains the ring and writes `lod-watch.tsv`.
use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    AddVectoredExceptionHandler, CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64,
    EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, SetThreadContext,
    UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread,
    THREAD_GET_CONTEXT, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

const SLOTS: usize = 4;
const FRAMES: usize = 10;
const RING: usize = 8192;

/// The watched addresses, 0 when the slot is off, and their lengths in bytes.
static TARGETS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static LENS: [AtomicU64; SLOTS] = [const { AtomicU64::new(1) }; SLOTS];
static NAMES: Mutex<[&'static str; SLOTS]> = Mutex::new([""; SLOTS]);

/// DR7 length field for a byte length.
fn length_bits(n: u64) -> u64 {
    match n {
        2 => 0b01,
        4 => 0b11,
        8 => 0b10,
        _ => 0b00,
    }
}
/// Bumped whenever the targets change; threads armed at an older one are armed again.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// Slots that break on execution instead of on writes.
static EXEC: [AtomicBool; SLOTS] = [const { AtomicBool::new(false) }; SLOTS];

/// `VICTORY_LOD_WATCH_NOTIFY=1`: follow the readiness notification instead.
/// Slot 0 breaks at the notification job (`FUN_1427a2de0`), slot 2 at the
/// per-slot dependent refresh (`FUN_1427a3120`), slot 1 keeps the current
/// owner's `model+0x3d`, and slot 3 is armed on the notification queue's
/// tail (`manager+0x1a8`) once the job has run, to name its producers.
fn notify_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "1"))
}
const NOTIFY_JOB: u64 = 0x27a2de0;
/// The entity event entries (`[0x147649c28]`, 6 bytes: next, entity, type)
/// pushed on `manager+0x184` and read by `FUN_145003180`.
const EVENTS_BASE: u64 = 0x7649c28;
static IMAGE: AtomicU64 = AtomicU64::new(0);
/// `FUN_141fa9b10(&requests[bit], owner, loaded)`: one finished request of a
/// pending character entry (`FUN_14279d7f0`); the entry posts its type-6
/// event only once none is left.
const NOTIFY_SLOT: u64 = 0x1fa9b10;
const REQUESTS: u64 = 0x78a0b48;

/// `VICTORY_LOD_WATCH_NOTIFY=2`: break where `FUN_14279b750` posts a
/// character's type-6 event (`FUN_141f65fb0(character)`), after it copied the
/// entry's request masks to `character+0x368` (A, 256 bits) and `+0x388` (B)
/// and the owner to `+0x3a8`. The masks index this call's completion tables:
/// A at `0x1478a0b48` (0x20 bytes, the resource at `+0x10`; count at
/// `0x1478a0b44`) and B at `0x1478a2b50` (8 bytes; count at `0x1478a2b4c`),
/// so the event names the requests that finished last for that character.
fn event_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "2" || v == "3" || v == "4" || v == "5" || v == "6" || v == "7" || v == "8"))
}

/// `VICTORY_LOD_WATCH_NOTIFY=4`: write watches on the tails of the three
/// completion queues, to name the code that pushes each message.
fn producer_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "4"))
}

/// `VICTORY_LOD_WATCH_NOTIFY=3`: also log every message `FUN_14279b750`'s
/// three gatherers take from their completion queues, right after the claim
/// (`EAX` the claimed head, `R8D` the ring mask): A (`FUN_144eccd60`, 0x38
/// bytes, a finished request with its resource), B (`FUN_144ec77c0`, 0x10
/// bytes) and C (`FUN_144dad330`, a bare entity handle: refresh only). The
/// handles (17-bit index, 5-bit pool, 10-bit generation) are resolved
/// through the pool table at `0x14abbe7c0`, as the gatherers do.
fn queue_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "3"))
}
/// `VICTORY_LOD_WATCH_NOTIFY=5`: queue A, the type-6 post and queue C as in
/// mode 3, and in place of queue B (never written in bolum1) the character
/// refresh's model write (`img+5293184`, the instruction after the
/// `model+0x3d` store in `FUN_140fe7c00`): every model it refreshes, with the
/// readiness byte it got and the model state byte `+0x54`. The shirt's
/// models are named by the arm lines, so a late refresh of a new model can
/// be put next to the type-6 post and the queue messages that led to it.
fn refresh_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "5"))
}
const REFRESH_WRITE: u64 = 0x5293184;

/// `VICTORY_LOD_WATCH_NOTIFY=6`: the "notify dependents" job of a slot
/// (`FUN_1421f56f0(job_descriptor, job)`: slot `[job+0x20]`, manager
/// `[descriptor+8]`; the slot's list is a 0x20-byte record under
/// `manager+0x18` (slots below `manager+0x20`) or `+0x30`, holding u16
/// indices into the draw entity pool `0x1499ab080` and their count at `+8`),
/// logged with the draw objects of its first entries; every call of
/// `FUN_143996b40(draw_entity)`, which pushes the entity's character on
/// queue C, for one of the shirt's draw objects; the current shirt model's
/// `+0x3d`; and the type-6 post.
fn slot_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "6"))
}
const SLOT_JOB: u64 = 0x21f56f0;
const NOTIFY_ENTITY: u64 = 0x3996b40;
const DRAW_POOL: u64 = 0x99ab080;
const KIND_JOB: u64 = 6;
const KIND_NOTIFY: u64 = 7;
/// `VICTORY_LOD_WATCH_NOTIFY=7`: the streaming item check behind the
/// character refresh. `FUN_1454b8110(set, entity)` commits an item of the
/// set to its desired level only when `FUN_140cfb670(item, level)` finds the
/// level's bit in `item+0x39` (level 0..3 = 0x08, 0x04, 0x02, 0x01); only then
/// is the character pushed on queue C. `FUN_141fa9f90(item, level)` is the
/// request, and `FUN_1400b4370` stamps the frame (`[0x14abbef44]`) a level
/// was first asked for in `item+0x468` (level 2), `+0x46c` (1), `+0x470` (0).
/// Logged: each change of (item, level, `+0x39`) at the check, every request,
/// the shirt model's `+0x3d` and the type-6 post.
fn item_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "7" || v == "8"))
}
/// `VICTORY_LOD_WATCH_NOTIFY=8`: as 7, but slot 1 follows one requested
/// item at a time: when a request asks for a level whose bit `item+0x39`
/// lacks, the byte gets a write watch until that bit is set, so the code
/// that marks the level loaded is named with the time it did.
fn writer_mode() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH_NOTIFY").is_some_and(|v| v == "8"))
}
/// The bit the followed item waits for, and when it was armed.
static WANTED: AtomicU64 = AtomicU64::new(0);
static WANTED_SINCE: AtomicU64 = AtomicU64::new(0);
fn level_bit(level: u64) -> u64 {
    if level < 4 { 0x08 >> level } else { 0 }
}
const ITEM_CHECK: u64 = 0xcfb670;
const ITEM_REQUEST: u64 = 0x1fa9f90;
const FRAME_COUNTER: u64 = 0xabbef44;
const KIND_CHECK: u64 = 8;
const KIND_REQUEST: u64 = 9;
/// Last (item, level, ready) seen at the check, by a hash of item and level.
static CHECKS: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];
static CHECK_REPEATS: AtomicU64 = AtomicU64::new(0);
/// Every shirt draw object `watch` has been called with.
static SHIRTS: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
/// Calls of `FUN_143996b40` for other draw objects.
static OTHER_NOTIFIES: AtomicU64 = AtomicU64::new(0);
fn remember_shirt(object: u64) {
    for s in &SHIRTS {
        match s.compare_exchange(0, object, AcqRel, Acquire) {
            Ok(_) => return,
            Err(v) if v == object => return,
            Err(_) => {}
        }
    }
}
fn is_shirt(object: u64) -> bool {
    SHIRTS.iter().map(|s| s.load(Relaxed)).take_while(|v| *v != 0).any(|v| v == object)
}
const KIND_REFRESH: u64 = 5;
fn is_queue(kind: u64) -> bool {
    (KIND_QUEUE..KIND_QUEUE + 3).contains(&kind)
}
/// (claim site, ring base pointer, message size) per queue.
const QUEUES: [(u64, u64, u64); 3] = [(0x4ecce65, 0x7895af0, 0x38), (0x4ec78ab, 0x7899710, 0x10), (0x4dad3e5, 0x789ab30, 4)];
const HANDLE_POOLS: u64 = 0xabbe7c0;
/// What an execution slot is: 0 data or notification job, 1 type-6 post, 2..=4 queue A..C.
static KIND: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
const KIND_POST: u64 = 1;
const KIND_QUEUE: u64 = 2;

fn entity(image: u64, handle: u64) -> u64 {
    let index = handle & 0x1ffff;
    if index == 0x1ffff {
        return 0;
    }
    let pool = read(image + HANDLE_POOLS + (handle >> 17 & 0x1f) * 8, 8);
    if pool == 0 || pool == u64::MAX {
        return 0;
    }
    let (base, stride) = (read(pool, 8), read(pool + 8, 4) & 0xffff_ffff);
    if base == u64::MAX || stride == 0xffff_ffff {
        return 0;
    }
    base.wrapping_add(index * stride)
}
const POST_EVENT: u64 = 0x1f65fb0;
const TABLE_B: u64 = 0x78a2b50;
/// Masks A and B, then up to 16 A resources and up to 8 B entries.
const BLOB: usize = 32;

#[derive(Clone, Copy)]
struct Event {
    ms: u64,
    slot: u8,
    thread: u32,
    value: u64,
    /// For the record slots: the record's object pointer and its `+0x1c` word.
    object: u64,
    word: u64,
    /// For the notification job: its manager (`[rcx+8]`).
    extra: u64,
    frames: [u64; FRAMES],
    /// Event mode only: the posted character's masks and finished requests.
    blob: [u64; BLOB],
}
const EMPTY: Event = Event { ms: 0, slot: 0, thread: 0, value: 0, object: 0, word: 0, extra: 0, frames: [0; FRAMES], blob: [0; BLOB] };

struct Ring {
    head: AtomicUsize,
    tail: AtomicUsize,
    dropped: AtomicU64,
    ready: [AtomicBool; RING],
    cells: [std::cell::UnsafeCell<Event>; RING],
}
// SAFETY: a cell is written only by the producer that reserved it and read
// only by the single drain after `ready` publishes it.
unsafe impl Sync for Ring {}
static EVENTS: Ring = Ring {
    head: AtomicUsize::new(0),
    tail: AtomicUsize::new(0),
    dropped: AtomicU64::new(0),
    ready: [const { AtomicBool::new(false) }; RING],
    cells: [const { std::cell::UnsafeCell::new(EMPTY) }; RING],
};

pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LOD_WATCH").is_some_and(|v| v == "1"))
}

/// Watch up to four (name, address, length) slots for `owner` (address 0
/// leaves a slot off; lengths 1, 2, 4 or 8, aligned). The first owner seen
/// is armed at once, an owner not seen before takes over after a second,
/// one seen before only after five: several draw objects of the same
/// clothing alternate, and arming stops every thread.
pub(crate) fn watch(owner: u64, image: u64, slots: [(&'static str, u64, u64); SLOTS], tag: impl FnOnce() -> String) {
    if !on() || owner == 0 {
        return;
    }
    if slot_mode() {
        remember_shirt(owner);
    }
    let slots = if notify_mode() {
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[0].load(Relaxed) == 0 && image != 0 {
            IMAGE.store(image, Relaxed);
            for (i, rva) in [(0, NOTIFY_JOB), (2, NOTIFY_SLOT)] {
                EXEC[i].store(true, Relaxed);
                LENS[i].store(1, Relaxed);
                TARGETS[i].store(image + rva, Relaxed);
                names[i] = if i == 0 { "notify_job" } else { "request_done" };
            }
        }
        let keep = |i: usize| (names[i], TARGETS[i].load(Relaxed), LENS[i].load(Relaxed));
        [keep(0), slots[0], keep(2), keep(3)]
    } else if producer_mode() {
        // Write watches on the three queues' tails: each push names its producer.
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[1].load(Relaxed) == 0 && image != 0 {
            IMAGE.store(image, Relaxed);
            let sites = [(0, 0x7895ae0, false, "tail_a"), (1, POST_EVENT, true, "type6"), (2, 0x7899700, false, "tail_b"), (3, 0x789ab20, false, "tail_c")];
            for (i, rva, exec, name) in sites {
                EXEC[i].store(exec, Relaxed);
                KIND[i].store(if exec { KIND_POST } else { 0 }, Relaxed);
                LENS[i].store(if exec { 1 } else { 4 }, Relaxed);
                TARGETS[i].store(image + rva, Relaxed);
                names[i] = name;
            }
        }
        let keep = |i: usize| (names[i], TARGETS[i].load(Relaxed), LENS[i].load(Relaxed));
        [keep(0), keep(1), keep(2), keep(3)]
    } else if item_mode() {
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[0].load(Relaxed) == 0 && image != 0 {
            IMAGE.store(image, Relaxed);
            let sites = [(0, ITEM_CHECK, KIND_CHECK, "check"), (2, ITEM_REQUEST, KIND_REQUEST, "request"), (3, POST_EVENT, KIND_POST, "type6")];
            for (i, rva, kind, name) in sites {
                EXEC[i].store(true, Relaxed);
                KIND[i].store(kind, Relaxed);
                LENS[i].store(1, Relaxed);
                TARGETS[i].store(image + rva, Relaxed);
                names[i] = name;
            }
        }
        let keep = |i: usize| (names[i], TARGETS[i].load(Relaxed), 1);
        if writer_mode() {
            [keep(0), (names[1], TARGETS[1].load(Relaxed), 1), keep(2), keep(3)]
        } else {
            [keep(0), slots[0], keep(2), keep(3)]
        }
    } else if slot_mode() {
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[0].load(Relaxed) == 0 && image != 0 {
            IMAGE.store(image, Relaxed);
            let sites = [(0, SLOT_JOB, KIND_JOB, "slot_job"), (2, NOTIFY_ENTITY, KIND_NOTIFY, "notify"), (3, POST_EVENT, KIND_POST, "type6")];
            for (i, rva, kind, name) in sites {
                EXEC[i].store(true, Relaxed);
                KIND[i].store(kind, Relaxed);
                LENS[i].store(1, Relaxed);
                TARGETS[i].store(image + rva, Relaxed);
                names[i] = name;
            }
        }
        let keep = |i: usize| (names[i], TARGETS[i].load(Relaxed), 1);
        [keep(0), slots[0], keep(2), keep(3)]
    } else if refresh_mode() {
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[1].load(Relaxed) == 0 && image != 0 {
            IMAGE.store(image, Relaxed);
            let sites = [(0, QUEUES[0].0, KIND_QUEUE, "queue_a"), (1, POST_EVENT, KIND_POST, "type6"), (2, REFRESH_WRITE, KIND_REFRESH, "refresh"), (3, QUEUES[2].0, KIND_QUEUE + 2, "queue_c")];
            for (i, rva, kind, name) in sites {
                EXEC[i].store(true, Relaxed);
                KIND[i].store(kind, Relaxed);
                LENS[i].store(1, Relaxed);
                TARGETS[i].store(image + rva, Relaxed);
                names[i] = name;
            }
        }
        let keep = |i: usize| (names[i], TARGETS[i].load(Relaxed), 1);
        [keep(0), keep(1), keep(2), keep(3)]
    } else if queue_mode() {
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[1].load(Relaxed) == 0 && image != 0 {
            IMAGE.store(image, Relaxed);
            let sites = [(0, QUEUES[0].0, KIND_QUEUE, "queue_a"), (1, POST_EVENT, KIND_POST, "type6"), (2, QUEUES[1].0, KIND_QUEUE + 1, "queue_b"), (3, QUEUES[2].0, KIND_QUEUE + 2, "queue_c")];
            for (i, rva, kind, name) in sites {
                EXEC[i].store(true, Relaxed);
                KIND[i].store(kind, Relaxed);
                LENS[i].store(1, Relaxed);
                TARGETS[i].store(image + rva, Relaxed);
                names[i] = name;
            }
        }
        let keep = |i: usize| (names[i], TARGETS[i].load(Relaxed), 1);
        [keep(0), keep(1), keep(2), keep(3)]
    } else if event_mode() {
        let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        if TARGETS[0].load(Relaxed) == 0 && image != 0 {
            KIND[0].store(KIND_POST, Relaxed);
            IMAGE.store(image, Relaxed);
            EXEC[0].store(true, Relaxed);
            LENS[0].store(1, Relaxed);
            TARGETS[0].store(image + POST_EVENT, Relaxed);
            names[0] = "type6";
        }
        [(names[0], TARGETS[0].load(Relaxed), 1), slots[0], ("", 0, 1), ("", 0, 1)]
    } else {
        slots
    };
    static STATE: Mutex<(u64, u64, Vec<u64>)> = Mutex::new((0, 0, Vec::new()));
    let now = super::now_ms();
    {
        let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let (current, since, seen) = &mut *s;
        if *current == owner {
            return;
        }
        let known = seen.contains(&owner);
        let wait = if *current == 0 { 0 } else if known { 5_000 } else { 1_000 };
        if now.saturating_sub(*since) < wait {
            return;
        }
        *current = owner;
        *since = now;
        if !known {
            seen.push(owner);
        }
    }
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    for (i, (name, address, len)) in slots.iter().enumerate() {
        let ok = *address != 0 && address % len.max(&1) == 0;
        TARGETS[i].store(if ok { *address } else { 0 }, Relaxed);
        LENS[i].store(*len, Relaxed);
        names[i] = name;
    }
    drop(names);
    let entity = if notify_mode() { entity_index(image, owner) } else { None };
    let generation = GENERATION.fetch_add(1, AcqRel) + 1;
    let listed = slots
        .iter()
        .map(|(n, a, l)| format!("{n}={a:x}/{l}"))
        .collect::<Vec<_>>()
        .join(" ");
    line(format_args!(
        "{now}\t{}\tarm\tgeneration={generation} owner={owner:x} entity={entity:x?} {listed} {}",
        crate::queue::presented() + 1,
        tag()
    ));
    start();
}

/// The index of `draw_object` in the title's entity pool (`[0x1499ab080]`:
/// base, stride, count), whose entries point at their draw object at
/// `+8` (low four bits are flags), as `FUN_140fe7c00` reads them.
fn entity_index(image: u64, draw_object: u64) -> Option<u64> {
    let pool = read(image.checked_add(0x99ab080)?, 8);
    if pool == u64::MAX || pool == 0 {
        return None;
    }
    let base = read(pool, 8);
    let stride = read(pool + 8, 4);
    let count = read(pool + 0xc, 4).min(0x2_0000);
    if base == u64::MAX || stride == u64::MAX || stride == 0 || count == u64::MAX {
        return None;
    }
    (0..count).find(|i| read(base + i * stride + 8, 8) & !0xf == draw_object)
}

fn start() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: the handler reads only the exception it is given and
        // writes only into the static ring.
        unsafe { AddVectoredExceptionHandler(1, Some(on_step)) };
        let _ = std::thread::Builder::new().name("lod-watch".into()).spawn(helper);
    });
}

unsafe extern "system" fn on_step(info: *mut EXCEPTION_POINTERS) -> i32 {
    const STATUS_SINGLE_STEP: i32 = 0x8000_0004_u32 as i32;
    // SAFETY: the system passes the exception being dispatched.
    let (record, context) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
    if record.ExceptionCode != STATUS_SINGLE_STEP {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let hit = context.Dr6 & 0xf;
    let ours = (0..SLOTS).filter(|&i| hit >> i & 1 != 0 && context.Dr7 >> (2 * i) & 1 != 0);
    let mut any = false;
    for slot in ours {
        any = true;
        let address = [context.Dr0, context.Dr1, context.Dr2, context.Dr3][slot];
        let exec = EXEC[slot].load(Relaxed);
        // The instruction's own registers (`object` holds RCX, `word` RDX):
        // usually the written structure and the caller's argument.
        let (object, word) = (context.Rcx, context.Rdx);
        let mut blob = [0u64; BLOB];
        let kind = KIND[slot].load(Relaxed);
        if exec && kind == KIND_NOTIFY {
            // `FUN_143996b40(draw_entity)`: keep only the shirt's draw objects.
            let drawn = read(object.wrapping_add(8), 8) & !0xf;
            if !is_shirt(drawn) {
                OTHER_NOTIFIES.fetch_add(1, Relaxed);
                context.EFlags |= 0x1_0000;
                any = true;
                continue;
            }
        }
        if exec && kind == KIND_CHECK {
            // Push only a change of the item's ready byte for this level.
            let level = word & 0xff;
            let ready = read(object.wrapping_add(0x39), 1) & 0xff;
            let entry = (object & 0xffff_ffff_ffff) | level << 48 | ready << 56;
            let at = ((object >> 4) ^ (object >> 16) ^ level.wrapping_mul(0x9e37)) as usize & (CHECKS.len() - 1);
            if CHECKS[at].swap(entry, Relaxed) == entry {
                CHECK_REPEATS.fetch_add(1, Relaxed);
                context.EFlags |= 0x1_0000;
                continue;
            }
        }
        let (value, extra) = if exec && (kind == KIND_CHECK || kind == KIND_REQUEST) {
            context.EFlags |= 0x1_0000;
            let image = IMAGE.load(Relaxed);
            for (i, off) in [0x468u64, 0x46c, 0x470].into_iter().enumerate() {
                blob[i] = read(object.wrapping_add(off), 4) & 0xffff_ffff;
            }
            blob[3] = read(image.wrapping_add(FRAME_COUNTER), 4) & 0xffff_ffff;
            // The leaf check has no frame of its own: its caller is at [rsp].
            blob[4] = read(context.Rsp, 8);
            (read(object.wrapping_add(0x39), 1) & 0xff, word & 0xff)
        } else if exec && kind == KIND_NOTIFY {
            context.EFlags |= 0x1_0000;
            // The draw object, and the character `[draw_object+0x9c]` names.
            let drawn = read(object.wrapping_add(8), 8) & !0xf;
            (drawn, read(drawn.wrapping_add(0x9c), 4) & 0xffff_ffff)
        } else if exec && kind == KIND_JOB {
            context.EFlags |= 0x1_0000;
            let image = IMAGE.load(Relaxed);
            let manager = read(object.wrapping_add(8), 8);
            let slot = read(word.wrapping_add(0x20), 4) & 0xffff_ffff;
            let low = read(manager.wrapping_add(0x20), 2) & 0xffff;
            let (table, first) = if slot < low { (read(manager.wrapping_add(0x18), 8), 0) } else { (read(manager.wrapping_add(0x30), 8), low) };
            let record = table.wrapping_add(slot.wrapping_sub(first) * 0x20);
            let list = read(record, 8);
            let count = read(record.wrapping_add(8), 2) & 0xffff;
            let pool = read(image.wrapping_add(DRAW_POOL), 8);
            let (base, stride) = (read(pool, 8), read(pool.wrapping_add(8), 4) & 0xffff_ffff);
            blob[0] = count;
            blob[1] = read(manager.wrapping_add(0x110), 4) & 0xffff_ffff;
            for i in 0..count.min(BLOB as u64 - 2) {
                let index = read(list.wrapping_add(i * 2), 2) & 0xffff;
                blob[2 + i as usize] = read(base.wrapping_add(index * stride).wrapping_add(8), 8) & !0xf;
            }
            (slot, manager)
        } else if exec && kind == KIND_REFRESH {
            // After the store: RCX is the model just refreshed.
            context.EFlags |= 0x1_0000;
            (read(object.wrapping_add(0x3d), 1) & 0xff, read(object.wrapping_add(0x54), 1) & 0xff)
        } else if exec && is_queue(kind) {
            context.EFlags |= 0x1_0000;
            let image = IMAGE.load(Relaxed);
            let (_, ring, size) = QUEUES[(kind - KIND_QUEUE) as usize];
            let index = context.Rax & context.R8 & 0xffff_ffff;
            let base = read(image + ring, 8);
            let at = base.wrapping_add(index * size);
            for i in 0..size.div_ceil(8) {
                blob[i as usize] = read(at + i * 8, (size - i * 8).min(8) as usize);
            }
            blob[8] = index;
            let first = blob[0];
            let second = if size > 4 { entity(image, first >> 32 & 0xffff_ffff) } else { 0 };
            (entity(image, first & 0xffff_ffff), second)
        } else if exec && kind == KIND_POST {
            context.EFlags |= 0x1_0000;
            let image = IMAGE.load(Relaxed);
            for (i, b) in blob.iter_mut().take(8).enumerate() {
                *b = read(object.wrapping_add(0x368 + 8 * i as u64), 8);
            }
            // No allocation here: the handler runs on the title's thread.
            let count_a = read(image.wrapping_add(REQUESTS - 4), 4) & 0xffff_ffff;
            let count_b = read(image.wrapping_add(TABLE_B - 4), 4) & 0xffff_ffff;
            let (mut na, mut nb) = (0, 0);
            for bit in 0..256u64 {
                let (wa, wb) = (blob[(bit / 64) as usize], blob[4 + (bit / 64) as usize]);
                if wa >> (bit % 64) & 1 != 0 && na < 16 {
                    blob[8 + na] = if bit < count_a { read(image + REQUESTS + bit * 0x20 + 0x10, 8) } else { u64::MAX };
                    na += 1;
                }
                if wb >> (bit % 64) & 1 != 0 && nb < 8 {
                    blob[24 + nb] = if bit < count_b { read(image + TABLE_B + bit * 8, 8) } else { u64::MAX };
                    nb += 1;
                }
            }
            (read(object.wrapping_add(0x3a8), 8), count_a | count_b << 32)
        } else if exec {
            // Resume past the instruction breakpoint once.
            context.EFlags |= 0x1_0000;
            if slot == 0 {
                // `FUN_1427a2de0(job_descriptor, job)`: the slot of the job
                // and the manager it drains.
                (read(word.wrapping_add(0x20), 4), read(object.wrapping_add(8), 8))
            } else {
                // `FUN_141fa9b10(&requests[bit], owner, loaded)`: bit |
                // loaded << 16, and the request's first eight bytes.
                let table = IMAGE.load(Relaxed).wrapping_add(REQUESTS);
                let bit = object.wrapping_sub(table) / 0x20;
                (bit & 0xffff | (context.R8 & 0xff) << 16, read(object, 8))
            }
        } else if slot == 3 && notify_mode() {
            // A push on the event list head: the new head's entry.
            let head = read(address, 2) & 0xffff;
            let base = read(IMAGE.load(Relaxed).wrapping_add(EVENTS_BASE), 8);
            let entry = if head < 0xfffe && base != u64::MAX && base != 0 {
                read(base + head * 6, 6) & 0xffff_ffff_ffff
            } else {
                u64::MAX
            };
            (head, entry)
        } else {
            (read(address, LENS[slot].load(Relaxed) as usize), 0)
        };
        let mut frames = [0; FRAMES];
        frames[0] = context.Rip;
        // SAFETY: unwinds a copy of the trapping thread's own context.
        unsafe { unwind(context, &mut frames) };
        push(Event {
            ms: super::now_ms(),
            slot: slot as u8,
            // SAFETY: plain query of the current thread.
            thread: unsafe { GetCurrentThreadId() },
            value,
            object,
            word,
            extra,
            frames,
            blob,
        });
    }
    if !any {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    context.Dr6 = 0;
    EXCEPTION_CONTINUE_EXECUTION
}

fn read(address: u64, n: usize) -> u64 {
    let mut v = [0u8; 8];
    if address == 0 || !super::read_into(address as *const u8, &mut v[..n]) {
        return u64::MAX;
    }
    u64::from_le_bytes(v)
}

/// Return addresses above the trapping instruction, from a copy of its context.
unsafe fn unwind(context: &CONTEXT, frames: &mut [u64; FRAMES]) {
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut copy = Aligned(*context);
    let ctx = &mut copy.0;
    for frame in frames.iter_mut().skip(1) {
        let mut image = 0;
        // SAFETY: looks up the function table of a code address on this thread.
        let entry = unsafe { RtlLookupFunctionEntry(ctx.Rip, &mut image, std::ptr::null_mut()) };
        if entry.is_null() {
            let mut ret = [0u8; 8];
            if !super::read_into(ctx.Rsp as *const u8, &mut ret) {
                return;
            }
            ctx.Rip = u64::from_le_bytes(ret);
            ctx.Rsp += 8;
        } else {
            let (mut data, mut establisher) = (std::ptr::null_mut(), 0);
            // SAFETY: the entry and image belong to `ctx.Rip`; `ctx` is aligned.
            unsafe {
                RtlVirtualUnwind(UNW_FLAG_NHANDLER, image, ctx.Rip, entry, ctx, &mut data, &mut establisher, std::ptr::null_mut());
            }
        }
        if ctx.Rip == 0 {
            return;
        }
        *frame = ctx.Rip;
    }
}

fn push(event: Event) {
    let at = EVENTS.head.fetch_add(1, AcqRel);
    if at.wrapping_sub(EVENTS.tail.load(Acquire)) >= RING {
        EVENTS.dropped.fetch_add(1, Relaxed);
        return;
    }
    let i = at % RING;
    // SAFETY: reserved above; the drain reads it only after `ready`.
    unsafe { *EVENTS.cells[i].get() = event };
    EVENTS.ready[i].store(true, Release);
}

fn helper() {
    let mut armed: std::collections::BTreeMap<u32, u64> = Default::default();
    let mut last: [Option<(u64, u64, u64)>; SLOTS] = [None; SLOTS];
    let mut repeats = [0u64; SLOTS];
    let mut entries = Entries::default();
    loop {
        let generation = GENERATION.load(Acquire);
        arm_threads(generation, &mut armed);
        drain(&mut last, &mut repeats);
        if notify_mode() {
            entries.sample();
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
}

/// The pending character entries `FUN_14279b750` walks (`0x14789bb40`, 0x50
/// bytes: request masks A and B of 256 bits each, the owner at `+0x40`, a
/// flag at `+0x48`; count at `0x14789bb3c`). A type-6 event is posted for an
/// owner only once both masks are clear. Each change is logged with the bits
/// still set, and each request bit's 32-byte record (`0x1478a0b48`) once.
#[derive(Default)]
struct Entries {
    last: std::collections::BTreeMap<u64, ([u32; 16], u16)>,
    described: std::collections::BTreeSet<u32>,
    count: u64,
}

impl Entries {
    fn sample(&mut self) {
        let image = IMAGE.load(Relaxed);
        if image == 0 {
            return;
        }
        let count = read(image + 0x789bb3c, 4);
        if count != self.count {
            line(format_args!(
                "{}\t{}\tentries\tcount={count:x} image={image:x}",
                super::now_ms(), crate::queue::presented() + 1
            ));
            self.count = count;
        }
        if count == u64::MAX || count > 4096 {
            return;
        }
        let mut seen = std::collections::BTreeMap::new();
        for i in 0..count {
            let mut raw = [0u8; 0x50];
            if !super::read_into((image + 0x789bb40 + i * 0x50) as *const u8, &mut raw) {
                line(format_args!("{}\t{}\tentries\tunreadable={i}", super::now_ms(), crate::queue::presented() + 1));
                return;
            }
            let masks: [u32; 16] = std::array::from_fn(|w| u32::from_le_bytes(raw[w * 4..w * 4 + 4].try_into().unwrap()));
            let owner = u64::from_le_bytes(raw[0x40..0x48].try_into().unwrap());
            let flag = u16::from_le_bytes([raw[0x48], raw[0x49]]);
            seen.insert(owner, (masks, flag));
        }
        let now = super::now_ms();
        let bits = |m: &[u32]| -> Vec<u32> {
            (0..m.len() as u32 * 32).filter(|b| m[(b / 32) as usize] >> (b % 32) & 1 != 0).collect()
        };
        for (owner, (masks, flag)) in &seen {
            if self.last.get(owner) == Some(&(*masks, *flag)) {
                continue;
            }
            let (a, b) = (bits(&masks[..8]), bits(&masks[8..]));
            let kind = read(owner.wrapping_add(0x30), 1) & 0xff;
            let id = read(owner.wrapping_add(0x9c), 4) & 0xffff_ffff;
            line(format_args!(
                "{now}\t{}\tentry\towner={owner:x} kind={kind:x} id={id:x} flag={flag:x} a={a:x?} b={b:x?}",
                crate::queue::presented() + 1
            ));
            for bit in a.iter().chain(&b) {
                if self.described.insert(*bit) {
                    let mut record = [0u8; 32];
                    if super::read_into((image + REQUESTS + u64::from(*bit) * 0x20) as *const u8, &mut record) {
                        line(format_args!("{now}\t{}\trequest\tbit={bit:x} record={record:02x?}", crate::queue::presented() + 1));
                    }
                }
            }
        }
        for owner in self.last.keys() {
            if !seen.contains_key(owner) {
                line(format_args!("{now}\t{}\tentry_gone\towner={owner:x}", crate::queue::presented() + 1));
            }
        }
        self.last = seen;
    }
}

fn arm_threads(generation: u64, armed: &mut std::collections::BTreeMap<u32, u64>) {
    // SAFETY: plain queries; the snapshot handle is closed below.
    let (me, process) = unsafe { (GetCurrentThreadId(), GetCurrentProcessId()) };
    let mut ids = Vec::with_capacity(256);
    // SAFETY: a thread snapshot of this system, walked with a sized entry.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snap.is_null() || snap as isize == -1 {
            return;
        }
        let mut e: THREADENTRY32 = std::mem::zeroed();
        e.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut ok = Thread32First(snap, &mut e) != 0;
        while ok {
            if e.th32OwnerProcessID == process && e.th32ThreadID != me {
                ids.push(e.th32ThreadID);
            }
            ok = Thread32Next(snap, &mut e) != 0;
        }
        CloseHandle(snap);
    }
    armed.retain(|id, _| ids.contains(id));
    let targets: [u64; SLOTS] = std::array::from_fn(|i| TARGETS[i].load(Relaxed));
    let mut dr7 = 0u64;
    for (i, t) in targets.iter().enumerate() {
        if *t != 0 && EXEC[i].load(Relaxed) {
            // Local enable, break on execution (RW=00, LEN=00).
            dr7 |= 1 << (2 * i);
        } else if *t != 0 {
            // Local enable, break on writes (RW=01), the slot's length.
            dr7 |= 1 << (2 * i) | (0b01 | length_bits(LENS[i].load(Relaxed)) << 2) << (16 + 4 * i);
        }
    }
    let (mut newly, mut failed) = (0, 0);
    for id in ids {
        if armed.get(&id) == Some(&generation) {
            continue;
        }
        // SAFETY: the thread is suspended between Get and Set, and only its
        // debug registers change. Nothing here allocates while it is stopped.
        let ok = unsafe {
            let h: HANDLE = OpenThread(THREAD_GET_CONTEXT | THREAD_SET_CONTEXT | THREAD_SUSPEND_RESUME, 0, id);
            if h.is_null() {
                false
            } else {
                #[repr(C, align(16))]
                struct Aligned(CONTEXT);
                let mut c = Aligned(std::mem::zeroed());
                c.0.ContextFlags = CONTEXT_DEBUG_REGISTERS_AMD64;
                let mut ok = SuspendThread(h) != u32::MAX;
                if ok {
                    ok = GetThreadContext(h, &mut c.0) != 0;
                    if ok {
                        c.0.Dr0 = targets[0];
                        c.0.Dr1 = targets[1];
                        c.0.Dr2 = targets[2];
                        c.0.Dr3 = targets[3];
                        c.0.Dr6 = 0;
                        c.0.Dr7 = c.0.Dr7 & !0xffff_00ff | dr7;
                        ok = SetThreadContext(h, &c.0) != 0;
                    }
                    ResumeThread(h);
                }
                CloseHandle(h);
                ok
            }
        };
        if ok {
            armed.insert(id, generation);
            newly += 1;
        } else {
            failed += 1;
        }
    }
    if newly + failed != 0 {
        line(format_args!(
            "{}\t{}\tthreads\tgeneration={generation} armed={newly} failed={failed} total={}",
            super::now_ms(), crate::queue::presented() + 1, armed.len()
        ));
    }
}

/// Writes each value change per slot in full, and the count of identical
/// rewrites (same value, same writer) in between.
fn drain(last: &mut [Option<(u64, u64, u64)>; SLOTS], repeats: &mut [u64; SLOTS]) {
    loop {
        let at = EVENTS.tail.load(Acquire);
        let i = at % RING;
        if at == EVENTS.head.load(Acquire) || !EVENTS.ready[i].load(Acquire) {
            break;
        }
        // SAFETY: published by `push`; no producer reuses it before `tail` moves.
        let e = unsafe { *EVENTS.cells[i].get() };
        EVENTS.ready[i].store(false, Relaxed);
        EVENTS.tail.store(at + 1, Release);
        let slot = e.slot as usize;
        // The scheduler's manager: its refresh request `manager+0x174`
        // names the code that asks for the buckets to be dispatched. (The
        // job's bucket field only showed the generic job allocator, and the
        // queue path at `manager+0x1a8` was never used in bolum1.)
        // (`+0x174` only showed `FUN_145003180` counting type-6 entity
        // events, so watch the pushes of those events instead.)
        // The manager comes from the notification job (`[rcx+8]`).
        if slot == 0 && notify_mode() && TARGETS[3].load(Relaxed) == 0 && e.extra != 0 && e.extra != u64::MAX {
            let head = e.extra + 0x184;
            NAMES.lock().unwrap_or_else(|e| e.into_inner())[3] = "event_head";
            LENS[3].store(2, Relaxed);
            EXEC[3].store(false, Relaxed);
            TARGETS[3].store(head, Relaxed);
            let generation = GENERATION.fetch_add(1, AcqRel) + 1;
            line(format_args!(
                "{}\t{}\tarm\tgeneration={generation} event_head={head:x}/2 manager={:x}",
                super::now_ms(), crate::queue::presented() + 1, e.extra
            ));
        }
        let key = (e.value, e.frames[0], e.object);
        let kind = KIND[slot].load(Relaxed);
        if kind == KIND_REQUEST && writer_mode() {
            let bit = level_bit(e.extra);
            let stale = super::now_ms().saturating_sub(WANTED_SINCE.load(Relaxed)) > 30_000;
            if bit != 0 && e.value & bit == 0 && (TARGETS[1].load(Relaxed) == 0 || stale) {
                let byte = e.object + 0x39;
                WANTED.store(bit, Relaxed);
                WANTED_SINCE.store(super::now_ms(), Relaxed);
                NAMES.lock().unwrap_or_else(|e| e.into_inner())[1] = "item_ready";
                EXEC[1].store(false, Relaxed);
                KIND[1].store(0, Relaxed);
                LENS[1].store(1, Relaxed);
                TARGETS[1].store(byte, Relaxed);
                let generation = GENERATION.fetch_add(1, AcqRel) + 1;
                line(format_args!(
                    "{}	{}	follow	generation={generation} item={:x} level={} bit={bit:x} ready={:x}",
                    super::now_ms(), crate::queue::presented() + 1, e.object, e.extra, e.value
                ));
            }
        }
        if kind == KIND_CHECK || kind == KIND_REQUEST {
            let caller = match crate::titlewrite::place(e.blob[4] as usize) {
                Some((m, rva)) if m.to_ascii_lowercase().starts_with("victory-image") => format!("img+{rva:x}"),
                _ => format!("{:x}", e.blob[4]),
            };
            line(format_args!(
                "{}	{}	{}	item={:x} level={} ready={:x} asked2={} asked1={} asked0={} frame={} caller={caller} thread={} dropped={} repeats={}",
                e.ms, crate::queue::presented() + 1, if kind == KIND_CHECK { "check" } else { "request" },
                e.object, e.extra, e.value, e.blob[0], e.blob[1], e.blob[2], e.blob[3], e.thread, EVENTS.dropped.load(Relaxed), CHECK_REPEATS.load(Relaxed)
            ));
            continue;
        }
        if kind == KIND_JOB {
            let n = (e.blob[0] as usize).min(BLOB - 2);
            let objects: Vec<String> = e.blob[2..2 + n].iter().map(|v| format!("{v:x}")).collect();
            let shirt = e.blob[2..2 + n].iter().any(|v| is_shirt(*v));
            line(format_args!(
                "{}	{}	slot_job	slot={:x} manager={:x} count={} mode={} shirt={shirt} objects={} thread={} dropped={} other_notifies={}",
                e.ms, crate::queue::presented() + 1, e.value, e.extra, e.blob[0], e.blob[1], objects.join(","), e.thread, EVENTS.dropped.load(Relaxed), OTHER_NOTIFIES.load(Relaxed)
            ));
            continue;
        }
        if kind == KIND_NOTIFY {
            let stack: Vec<String> = e.frames.iter().take(4).take_while(|f| **f != 0).map(|f| match crate::titlewrite::place(*f as usize) {
                Some((m, rva)) if m.to_ascii_lowercase().starts_with("victory-image") => format!("img+{rva:x}"),
                Some((m, rva)) => format!("{m}+{rva:x}"),
                None => format!("{f:x}"),
            }).collect();
            line(format_args!(
                "{}	{}	notify	draw_object={:x} id={:x} entity={:x} thread={} dropped={} stack={}",
                e.ms, crate::queue::presented() + 1, e.value, e.extra, e.object, e.thread, EVENTS.dropped.load(Relaxed), stack.join(" ")
            ));
            continue;
        }
        if kind == KIND_REFRESH {
            let stack: Vec<String> = e.frames.iter().take(5).take_while(|f| **f != 0).map(|f| match crate::titlewrite::place(*f as usize) {
                Some((m, rva)) if m.to_ascii_lowercase().starts_with("victory-image") => format!("img+{rva:x}"),
                Some((m, rva)) => format!("{m}+{rva:x}"),
                None => format!("{f:x}"),
            }).collect();
            line(format_args!(
                "{}	{}	refresh	model={:x} ready={:x} state={:x} rdx={:x} thread={} dropped={} stack={}",
                e.ms, crate::queue::presented() + 1, e.object, e.value, e.extra, e.word, e.thread, EVENTS.dropped.load(Relaxed), stack.join(" ")
            ));
            continue;
        }
        if is_queue(kind) {
            let size = QUEUES[(kind - KIND_QUEUE) as usize].2;
            let raw: Vec<String> = e.blob[..size.div_ceil(8) as usize].iter().map(|v| format!("{v:x}")).collect();
            line(format_args!(
                "{}\t{}\t{}\tentity={:x} entity2={:x} index={:x} message={} thread={} dropped={}",
                e.ms,
                crate::queue::presented() + 1,
                NAMES.lock().unwrap_or_else(|e| e.into_inner())[slot],
                e.value,
                e.extra,
                e.blob[8],
                raw.join(","),
                e.thread,
                EVENTS.dropped.load(Relaxed),
            ));
            continue;
        }
        let posted = kind == KIND_POST && event_mode();
        if !posted && last[slot] == Some(key) {
            repeats[slot] += 1;
            continue;
        }
        last[slot] = Some(key);
        let stack = e
            .frames
            .iter()
            .take_while(|f| **f != 0)
            .map(|f| match crate::titlewrite::place(*f as usize) {
                Some((m, rva)) if m.to_ascii_lowercase().starts_with("victory-image") => format!("img+{rva:x}"),
                Some((m, rva)) => format!("{m}+{rva:x}"),
                None => format!("{f:x}"),
            })
            .collect::<Vec<_>>()
            .join(" ");
        let name = NAMES.lock().unwrap_or_else(|e| e.into_inner())[slot];
        if posted {
            // Bits of masks A and B, the A resources and the raw B entries.
            let bits = |w: &[u64]| -> Vec<u64> { (0..256u64).filter(|b| w[(b / 64) as usize] >> (b % 64) & 1 != 0).collect() };
            let (a, b) = (bits(&e.blob[..4]), bits(&e.blob[4..8]));
            let ra: Vec<String> = e.blob[8..8 + a.len().min(16)].iter().map(|v| format!("{v:x}")).collect();
            let rb: Vec<String> = e.blob[24..24 + b.len().min(8)].iter().map(|v| format!("{v:x}")).collect();
            line(format_args!(
                "{}\t{}\ttype6\tcharacter={:x} owner={:x} count_a={:x} count_b={:x} a={a:x?} b={b:x?} resources_a={} entries_b={} thread={} dropped={} stack={stack}",
                e.ms,
                crate::queue::presented() + 1,
                e.object,
                e.value,
                e.extra & 0xffff_ffff,
                e.extra >> 32,
                ra.join(","),
                rb.join(","),
                e.thread,
                EVENTS.dropped.load(Relaxed),
            ));
            continue;
        }
        line(format_args!(
            "{}\t{}\twrite\tslot={} value={:x} rcx={:x} rdx={:x} extra={:x} thread={} repeats_before={} dropped={} stack={stack}",
            e.ms,
            crate::queue::presented() + 1,
            name,
            e.value,
            e.object,
            e.word,
            e.extra,
            e.thread,
            std::mem::take(&mut repeats[slot]),
            EVENTS.dropped.load(Relaxed),
        ));
        if slot == 1 && writer_mode() && e.value & WANTED.load(Relaxed) != 0 && TARGETS[1].load(Relaxed) != 0 {
            TARGETS[1].store(0, Relaxed);
            let generation = GENERATION.fetch_add(1, AcqRel) + 1;
            line(format_args!(
                "{}	{}	follow_done	generation={generation} value={:x} after_ms={}",
                super::now_ms(), crate::queue::presented() + 1, e.value, e.ms.saturating_sub(WANTED_SINCE.load(Relaxed))
            ));
        }
    }
}

fn line(text: std::fmt::Arguments<'_>) {
    static LOG: OnceLock<Option<Mutex<File>>> = OnceLock::new();
    let Some(out) = LOG.get_or_init(|| {
        let dir = std::path::PathBuf::from(victory_core::env::var_os("VICTORY_GEOMETRY_PROBE")?);
        Some(Mutex::new(File::create(dir.join("lod-watch.tsv")).ok()?))
    }) else {
        return;
    };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(out, "{text}");
}
