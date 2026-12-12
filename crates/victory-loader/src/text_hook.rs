//! Runtime UTF-8 text / subtitle translation & dump hook (`KHYZRO_TR_FILE` / `KHYZRO_TR_DUMP`).
//!
//! In `game_scarlett_master.exe` (1.0.2.1), `CTextDatabase::GetString` at `+0x375d280`
//! (`(slot_info*, u32 text_hash, u8 flags) -> const char*`) is the central UTF-8 text lookup
//! function (called by `0xb85cf0` / `0x10fbf80` and the other 3 UI/subtitle lookup paths).
//!
//! When `KHYZRO_TR_FILE` (or `VICTORY_TR_FILE`) and/or `KHYZRO_TR_DUMP` (or `VICTORY_TR_DUMP`)
//! is set, we patch the 7-byte prologue at `+0x375d280` (`push rsi ; push rdi ; push rbx ; sub rsp, 40h`)
//! to jump to a near-code trampoline that invokes the original lookup and passes the
//! resolved UTF-8 `const char*` to [`on_resolve_text`]:
//! - In dump mode, unique UTF-8 strings are appended to the TSV dump file (`<en>\t<en>`).
//! - In translate mode, an immutable lock-free `HashMap` replaces matching English strings
//!   with `'static` null-terminated UTF-8 translations (e.g. Turkish), without modifying any
//!   `.rpf` archive on disk.

use std::collections::{HashMap, HashSet};
use std::ffi::c_char;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// `push rsi ; push rdi ; push rbx ; sub rsp, 40h` (7 bytes).
pub const PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];

/// `game_scarlett_master.exe` 1.0.2.1: `CTextDatabase::GetString`.
pub const RESOLVE_AT: usize = 0x375_d280;

/// Expected first 17 bytes at `+0x375d280` (`PROLOGUE` + `xor r9d, r9d ; xor esi, esi ; call 0x37580d0`).
pub const RESOLVE_HEAD: &[u8] = &[
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, 0x45, 0x31, 0xc9, 0x31, 0xf6, 0xe8, 0x3f, 0xae, 0xff,
    0xff,
];

/// `game_scarlett_master.exe` 1.0.2.1: `CSubtitleManager::ShowSubtitle(mgr, dur, const char* r8, speaker_hash, color)`.
pub const SUBTITLE_AT: usize = 0x27f_78e0;

/// `push r15 ; push r14 ; push r12 ; push rsi ; push rdi ; push rbp ; push rbx` (10 bytes).
pub const SUBTITLE_PROLOGUE: [u8; 10] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

/// Expected first 15 bytes at `+0x27f78e0` (`SUBTITLE_PROLOGUE` + `mov eax, 0x1830`).
pub const SUBTITLE_HEAD: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0xb8, 0x30, 0x18, 0x00, 0x00,
];

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Escapes newlines, carriage returns, tabs, and backslashes for single-line TSV storage.
pub fn escape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

/// Unescapes a single-line TSV field back to raw UTF-8 text.
pub fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

struct Dict {
    /// FNV-1a(en_bytes) -> Vec<(en_bytes, tr_nul_terminated_bytes)>
    entries: HashMap<u64, Vec<(&'static [u8], &'static [u8])>>,
    /// Exact set of translated pointer addresses so recursive calls skip re-dumping.
    tr_ptrs: HashSet<usize>,
    count: usize,
}

impl Dict {
    fn from_tsv(text: &str) -> Self {
        let mut entries: HashMap<u64, Vec<(&'static [u8], &'static [u8])>> = HashMap::new();
        let mut tr_ptrs = HashSet::new();
        let mut count = 0usize;
        for line in text.lines() {
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((en_raw, tr_raw)) = trimmed.split_once('\t') else {
                continue;
            };
            let en = unescape_tsv(en_raw);
            let tr = unescape_tsv(tr_raw);
            if en.is_empty() || tr.is_empty() || en == tr {
                continue;
            }
            let en_bytes: &'static [u8] = Box::leak(en.into_bytes().into_boxed_slice());
            let mut tr_vec = tr.into_bytes();
            tr_vec.push(0);
            let tr_bytes: &'static [u8] = Box::leak(tr_vec.into_boxed_slice());
            tr_ptrs.insert(tr_bytes.as_ptr() as usize);
            let hash = fnv1a64(en_bytes);
            let bucket = entries.entry(hash).or_default();
            if let Some(existing) = bucket.iter_mut().find(|(k, _)| *k == en_bytes) {
                existing.1 = tr_bytes;
            } else {
                bucket.push((en_bytes, tr_bytes));
                count += 1;
            }
        }
        Self {
            entries,
            tr_ptrs,
            count,
        }
    }

    fn lookup(&self, en: &[u8]) -> Option<*const c_char> {
        let bucket = self.entries.get(&fnv1a64(en))?;
        bucket
            .iter()
            .find(|(k, _)| *k == en)
            .map(|(_, tr)| tr.as_ptr().cast())
    }
}

struct Dumper {
    seen: HashSet<u64>,
    dumped_tables: HashSet<usize>,
    file: std::io::BufWriter<std::fs::File>,
    pre_dump: Option<PreDumpState>,
}

struct PreDumpWaveSlot {
    slot_idx: u32,
    req_state: Box<u32>,
    dumped: bool,
}

struct PreDumpState {
    started_at: std::time::Instant,
    last_tick: std::time::Instant,
    initialized: bool,
    finished: bool,
    valid_slots: Vec<u32>,
    cursor: usize,
    wave: Vec<PreDumpWaveSlot>,
    wave_started: std::time::Instant,
    wave_num: usize,
    tables_dumped: usize,
    strings_dumped: usize,
}

static DICT: OnceLock<Dict> = OnceLock::new();
static DUMPER: OnceLock<Mutex<Dumper>> = OnceLock::new();
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static DUMP_ALL: AtomicBool = AtomicBool::new(false);
static REQUEST_ALL: AtomicBool = AtomicBool::new(false);
static LAST_BANK_SIG: AtomicUsize = AtomicUsize::new(0);
static SUB_LOG_COUNT: AtomicU32 = AtomicU32::new(0);

#[cfg(windows)]
fn dump_bytes(d: &mut Dumper, bytes: &[u8], flush_now: bool) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let h = fnv1a64(bytes);
    if d.seen.insert(h)
        && let Ok(s) = std::str::from_utf8(bytes)
    {
        let esc = escape_tsv(s);
        let _ = writeln!(d.file, "{esc}\t{esc}");
        if flush_now || d.seen.len().is_multiple_of(128) {
            let _ = d.file.flush();
        }
        return true;
    }
    false
}

/// Dumps all occupied entries from a single loaded `TextTable*` SwissTable.
#[cfg(windows)]
unsafe fn dump_table(
    d: &mut Dumper,
    table: *const u8,
    init_out: extern "system" fn(*mut u8),
) -> usize {
    if table.is_null() || !d.dumped_tables.insert(table as usize) {
        return 0;
    }
    let group_count = unsafe { *(table as *const u32) } as usize;
    let groups = unsafe { *(table.add(0x8) as *const *const u8) };
    if group_count == 0 || group_count > 65536 || groups.is_null() {
        return 0;
    }
    let mut newly_dumped = 0usize;
    for g in 0..group_count {
        let grp = unsafe { groups.add(g * 0x110) };
        for j in 0..16usize {
            let ctrl = unsafe { *grp.add(j) };
            if (ctrl & 0x80) != 0 {
                continue;
            }
            let entry = unsafe { *(grp.add(0x10 + j * 0x10 + 0x8) as *const *const u8) };
            if entry.is_null() {
                continue;
            }
            let vtable = unsafe { *(entry as *const *const usize) };
            if vtable.is_null() {
                continue;
            }
            let get_text: extern "system" fn(*const u8, u32, *mut u8) -> u8 =
                unsafe { std::mem::transmute(*vtable.add(1)) };
            let mut out = [0u8; 0x30];
            init_out(out.as_mut_ptr());
            if get_text(entry, 0, out.as_mut_ptr()) != 0 {
                let ptr = unsafe { *(out.as_ptr().add(0x18) as *const *const c_char) };
                if !ptr.is_null() {
                    let bytes = unsafe {
                        let mut len = 0usize;
                        while len < 16384 && *ptr.add(len) != 0 {
                            len += 1;
                        }
                        std::slice::from_raw_parts(ptr.cast::<u8>(), len)
                    };
                    if dump_bytes(d, bytes, false) {
                        newly_dumped += 1;
                    }
                }
            }
        }
    }
    newly_dumped
}

/// Waves through EVERY registered slot in `TextMetaDataStore` (`0xab44380`), requesting unloaded
/// banks via `strRequest::Request` (`0x4fefc40`), dumping their SwissTable strings, and releasing
/// them cleanly so RAM stays bounded. Runs on the game thread throttled to 100 ms ticks.
#[cfg(windows)]
unsafe fn step_pre_dump(d: &mut Dumper) {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let now = std::time::Instant::now();
    let Some(mut state) = d.pre_dump.take() else {
        return;
    };
    if state.finished {
        d.pre_dump = Some(state);
        return;
    }
    // Wait 12 seconds after first text lookup so TextMetaDataStore is fully registered.
    if !state.initialized {
        if now.duration_since(state.started_at).as_secs() < 12 {
            d.pre_dump = Some(state);
            return;
        }
        let store = (base + 0xab4_4380) as *const u8;
        let total_slots = unsafe { *(store.add(0x44) as *const u32) };
        let bitmap = unsafe { *(store.add(0x60) as *const *const u8) };
        if total_slots == 0 || total_slots > 262_144 || bitmap.is_null() {
            d.pre_dump = Some(state);
            return;
        }
        for i in 0..total_slots {
            let byte = unsafe { *bitmap.add((i >> 3) as usize) };
            if (byte & (1u8 << (i & 7))) != 0 {
                state.valid_slots.push(i);
            }
        }
        state.initialized = true;
        state.last_tick = now;
        state.wave_started = now;
        println!(
            "text_hook: TextMetaDataStore scan ready (total_slots={total_slots}, valid_slots={})",
            state.valid_slots.len()
        );
    }
    if now.duration_since(state.last_tick).as_millis() < 100 {
        d.pre_dump = Some(state);
        return;
    }
    state.last_tick = now;

    let arg0 = unsafe { *((base + 0xab4_4388) as *const u32) };
    let arg1 = unsafe { *((base + 0xab4_438c) as *const u32) };
    let to_str_index: extern "system" fn(u32, *mut u32, u32) =
        unsafe { std::mem::transmute(base + 0x4d9_edb0) };
    let get_table: extern "system" fn(u32) -> *const u8 =
        unsafe { std::mem::transmute(base + 0x4ff_ef0) };
    let str_request: extern "system" fn(*mut u32, u32, u32) =
        unsafe { std::mem::transmute(base + 0x4fe_fc40) };
    let init_out: extern "system" fn(*mut u8) =
        unsafe { std::mem::transmute(base + 0xc3_f620) };

    // 1. Check active wave for newly loaded tables.
    if !state.wave.is_empty() {
        let mut remaining = 0usize;
        for item in &mut state.wave {
            if item.dumped {
                continue;
            }
            let table = get_table(item.slot_idx);
            if !table.is_null() {
                let n = unsafe { dump_table(d, table, init_out) };
                state.tables_dumped += 1;
                state.strings_dumped += n;
                item.dumped = true;
            } else {
                remaining += 1;
            }
        }
        let timed_out = now.duration_since(state.wave_started).as_secs() >= 4;
        if remaining == 0 || timed_out {
            // Release all requested slots in this wave to free RAM.
            for item in &mut state.wave {
                str_request(item.req_state.as_mut(), 0x0fff_ffff, 0);
            }
            let _ = d.file.flush();
            println!(
                "text_hook: pre-dump wave {} done ({}/{} slots, +{} tables, total_strings={})",
                state.wave_num,
                state.cursor,
                state.valid_slots.len(),
                state.tables_dumped,
                d.seen.len()
            );
            state.wave.clear();
        } else {
            d.pre_dump = Some(state);
            return;
        }
    }

    // 2. Start next wave of up to 32 unloaded slots (dumping already-loaded ones immediately).
    const WAVE_SIZE: usize = 32;
    while state.cursor < state.valid_slots.len() && state.wave.len() < WAVE_SIZE {
        let slot_idx = state.valid_slots[state.cursor];
        state.cursor += 1;
        let table = get_table(slot_idx);
        if !table.is_null() {
            let n = unsafe { dump_table(d, table, init_out) };
            state.tables_dumped += 1;
            state.strings_dumped += n;
            continue;
        }
        let packed = ((arg1 & 0x3f) << 22) | (slot_idx & 0x3f_ffff);
        let mut str_idx = 0x0fff_ffffu32;
        to_str_index(arg0, &mut str_idx, packed);
        if (str_idx & 0x0fff_ffff) == 0x0fff_ffff {
            continue;
        }
        let mut req_state = Box::new(0x0fff_ffffu32);
        str_request(req_state.as_mut(), str_idx, 0x28);
        state.wave.push(PreDumpWaveSlot {
            slot_idx,
            req_state,
            dumped: false,
        });
    }
    if !state.wave.is_empty() {
        state.wave_num += 1;
        state.wave_started = now;
    } else if state.cursor >= state.valid_slots.len() {
        let _ = d.file.flush();
        state.finished = true;
        println!(
            "text_hook: PRE-DUMP COMPLETE! valid_slots={} tables_dumped={} new_strings={} total_strings={}",
            state.valid_slots.len(),
            state.tables_dumped,
            state.strings_dumped,
            d.seen.len()
        );
    }
    d.pre_dump = Some(state);
}

/// Walks all currently loaded `CTextDatabase` SwissTable banks in memory and dumps every
/// UTF-8 entry once per table pointer. Only runs when `KHYZRO_TR_DUMP_ALL=1` and
/// `bank_count` changes (e.g. boot, menu, or mission/cutscene bank load).
#[cfg(windows)]
unsafe fn dump_loaded_banks(d: &mut Dumper) {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: offsets verified in `game_scarlett_master.exe` 1.0.2.1 (`0x37580d0`, `0x3758400`, `0x4ffe10`, `0x375d280`).
    let bank_count = unsafe { *((base + 0xab4_449c) as *const u32) };
    if bank_count == 0 || bank_count > 4096 {
        return;
    }
    let bank_handles = unsafe { *((base + 0xab4_44a0) as *const *const u64) };
    let bank_ptrs = unsafe { *((base + 0xab4_4480) as *const *const *const u8) };
    if bank_handles.is_null() || bank_ptrs.is_null() {
        return;
    }
    let last_handle = unsafe { *bank_handles.add(bank_count as usize - 1) } as usize;
    let sig = (bank_count as usize).wrapping_mul(0x9e37_79b9) ^ last_handle;
    if LAST_BANK_SIG.swap(sig, Ordering::Relaxed) == sig {
        return;
    }
    let arg0 = unsafe { *((base + 0xab4_4388) as *const u32) };
    let arg1 = unsafe { *((base + 0xab4_438c) as *const u32) };
    let resolve_slot: extern "system" fn(u32, u32, *mut u32, u32) =
        unsafe { std::mem::transmute(base + 0x4da_2470) };
    let get_table: extern "system" fn(u32) -> *const u8 =
        unsafe { std::mem::transmute(base + 0x4ff_ef0) };
    let init_out: extern "system" fn(*mut u8) =
        unsafe { std::mem::transmute(base + 0xc3_f620) };

    let mut newly_dumped = 0usize;
    for b in 0..bank_count as usize {
        let handle = unsafe { *bank_handles.add(b) };
        let slot_idx = (handle >> 32) as usize;
        if slot_idx > 65536 {
            continue;
        }
        let bank = unsafe { *bank_ptrs.add(slot_idx) };
        if bank.is_null() {
            continue;
        }
        let sub_count = unsafe { *(bank.add(0x4) as *const u32) } as usize;
        let subs = unsafe { *(bank.add(0x8) as *const *const u8) };
        if sub_count == 0 || sub_count > 4096 || subs.is_null() {
            continue;
        }
        for k in 0..sub_count {
            let sub_id = unsafe { *(subs.add(k * 8 + 4) as *const u32) };
            let mut slot_id = 0xffff_ffffu32;
            resolve_slot(arg0, arg1, &mut slot_id, sub_id);
            if (!slot_id & 0x3f_ffff) == 0 {
                continue;
            }
            let table = get_table(slot_id);
            newly_dumped += unsafe { dump_table(d, table, init_out) };
        }
    }
    if newly_dumped > 0 {
        let _ = d.file.flush();
        println!("text_hook: bulk-dumped {newly_dumped} strings (banks={bank_count}, total={})", d.seen.len());
    }
}

fn env_path(khyzro: &str, victory: &str) -> Option<PathBuf> {
    std::env::var_os(khyzro)
        .or_else(|| std::env::var_os(victory))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Called from the x64 stub after `CTextDatabase::ResolveString` returns `text`.
#[cfg(windows)]
extern "system" fn on_resolve_text(_db: *const u8, text: *const c_char) -> *const c_char {
    if text.is_null() {
        return text;
    }
    if let Some(dict) = DICT.get()
        && dict.tr_ptrs.contains(&(text as usize))
    {
        return text;
    }
    // SAFETY: `CTextDatabase::ResolveString` just returned a valid null-terminated UTF-8 string.
    let bytes = unsafe {
        let mut len = 0usize;
        while len < 16384 && *text.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(text.cast::<u8>(), len)
    };
    if bytes.is_empty() {
        return text;
    }
    if let Some(dumper_lock) = DUMPER.get()
        && let Ok(mut d) = dumper_lock.try_lock()
    {
        if DUMP_ALL.load(Ordering::Relaxed) {
            unsafe { dump_loaded_banks(&mut d) };
        }
        if REQUEST_ALL.load(Ordering::Relaxed) {
            unsafe { step_pre_dump(&mut d) };
        }
        dump_bytes(&mut d, bytes, true);
    }
    if let Some(dict) = DICT.get()
        && let Some(tr) = dict.lookup(bytes)
    {
        return tr;
    }
    text
}

/// Called from the `ShowSubtitle` (`+0x27f78e0`) entry stub with `text = r8`.
#[cfg(windows)]
extern "system" fn on_show_subtitle(db: *const u8, text: *const c_char) -> *const c_char {
    let out = on_resolve_text(db, text);
    if !text.is_null() && SUB_LOG_COUNT.fetch_add(1, Ordering::Relaxed) < 12 {
        let translated = out != text;
        let preview = unsafe {
            let mut len = 0usize;
            while len < 120 && *text.add(len) != 0 {
                len += 1;
            }
            String::from_utf8_lossy(std::slice::from_raw_parts(text.cast::<u8>(), len)).into_owned()
        };
        println!("text_hook: subtitle hit translated={translated} text={preview:?}");
    }
    out
}

/// What became of the patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Patched {
    Done,
    Differs,
    Failed(&'static str),
}

fn rel(end: usize, to: usize) -> Option<[u8; 4]> {
    Some(i32::try_from(to as i64 - end as i64).ok()?.to_le_bytes())
}

/// Builds the x64 trampoline + hook stub at `stub` calling `hook_fn` after `target`.
///
/// Layout at `stub`:
/// - `trampoline` (at `stub`): `PROLOGUE (6 B) ; jmp (target + 6) (5 B)` = 11 bytes.
/// - `entry` (at `stub + 16`):
///   `push rbx ; sub rsp, 0x20 ; mov rbx, rcx ; call trampoline ; mov rcx, rbx ; mov rdx, rax ; mov rax, hook_fn ; call rax ; add rsp, 0x20 ; pop rbx ; ret`
fn build_stub(stub: usize, target: usize, hook_fn: usize) -> Option<(Vec<u8>, usize)> {
    let mut code = Vec::with_capacity(64);
    // 1. Trampoline at stub+0 (PROLOGUE.len() + 5 bytes)
    code.extend_from_slice(&PROLOGUE);
    code.push(0xe9);
    code.extend_from_slice(&rel(stub + PROLOGUE.len() + 5, target + PROLOGUE.len())?);
    // Pad to 16-byte boundary
    while code.len() < 16 {
        code.push(0x90);
    }
    let entry_at = stub + code.len();
    // push rbx
    code.push(0x53);
    // sub rsp, 0x20
    code.extend_from_slice(&[0x48, 0x83, 0xec, 0x20]);
    // mov rbx, rcx
    code.extend_from_slice(&[0x48, 0x89, 0xcb]);
    // call trampoline (at `stub`)
    code.push(0xe8);
    let call_end = stub + code.len() + 4;
    code.extend_from_slice(&rel(call_end, stub)?);
    // mov rcx, rbx ; mov rdx, rax
    code.extend_from_slice(&[0x48, 0x89, 0xd9, 0x48, 0x89, 0xc2]);
    // mov rax, imm64 (hook_fn)
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&(hook_fn as u64).to_le_bytes());
    // call rax
    code.extend_from_slice(&[0xff, 0xd0]);
    // add rsp, 0x20 ; pop rbx ; ret
    code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3]);
    Some((code, entry_at))
}

/// Applies the text hook patch to the mapped image at `base`..`base + size`.
///
/// # Safety
/// The image stays mapped and no thread runs its code yet.
#[cfg(windows)]
pub unsafe fn apply(
    base: usize,
    size: usize,
    resolve_at: usize,
    expected_head: &[u8],
    hook_fn: usize,
) -> Patched {
    use crate::graphics_settings::{matches, write_code};
    if !expected_head.starts_with(&PROLOGUE) {
        return Patched::Failed("expected_head does not start with PROLOGUE");
    }
    // SAFETY: caller's contract.
    match unsafe { matches(base, size, resolve_at, expected_head) } {
        Err(why) => return Patched::Failed(why),
        Ok(false) => return Patched::Differs,
        Ok(true) => {}
    }
    let target = base + resolve_at;
    let Some(stub) = crate::console_insn::near(target) else {
        return Patched::Failed("no room for code near CTextDatabase::ResolveString");
    };
    let Some((code, entry_at)) = build_stub(stub, target, hook_fn) else {
        return Patched::Failed("stub out of rel32 reach");
    };
    let Some(to_entry) = rel(target + 5, entry_at) else {
        return Patched::Failed("target jump out of rel32 reach");
    };
    let mut jump = [0x90u8; PROLOGUE.len()];
    jump[0] = 0xe9;
    jump[1..5].copy_from_slice(&to_entry);
    // SAFETY: fresh executable stub memory + verified 7-byte prologue at target.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        if let Err(why) = write_code(target, &jump) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Builds an entry hook stub that passes `r8` (`const char*`) through `hook_fn(NULL, r8)`,
/// stores the returned pointer back in `r8`, preserves `rcx/rdx/r9` and the exact entry `rsp`
/// (including 5th+ stack args), and tail-jumps into the trampoline.
fn build_r8_entry_stub(stub: usize, target: usize, hook_fn: usize) -> Option<(Vec<u8>, usize)> {
    let mut code = Vec::with_capacity(80);
    // 1. Trampoline at stub+0 (SUBTITLE_PROLOGUE.len() + 5 = 15 bytes)
    code.extend_from_slice(&SUBTITLE_PROLOGUE);
    code.push(0xe9);
    code.extend_from_slice(&rel(stub + SUBTITLE_PROLOGUE.len() + 5, target + SUBTITLE_PROLOGUE.len())?);
    while code.len() < 16 {
        code.push(0x90);
    }
    let entry_at = stub + code.len();
    // push rcx ; push rdx ; push r9  (3 pushes -> rsp now 16-byte aligned)
    code.extend_from_slice(&[0x51, 0x52, 0x41, 0x51]);
    // sub rsp, 0x20
    code.extend_from_slice(&[0x48, 0x83, 0xec, 0x20]);
    // xor ecx, ecx ; mov rdx, r8
    code.extend_from_slice(&[0x31, 0xc9, 0x4c, 0x89, 0xc2]);
    // mov rax, imm64 (hook_fn)
    code.extend_from_slice(&[0x48, 0xb8]);
    code.extend_from_slice(&(hook_fn as u64).to_le_bytes());
    // call rax
    code.extend_from_slice(&[0xff, 0xd0]);
    // mov r8, rax
    code.extend_from_slice(&[0x49, 0x89, 0xc0]);
    // add rsp, 0x20 ; pop r9 ; pop rdx ; pop rcx
    code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x20, 0x41, 0x59, 0x5a, 0x59]);
    // jmp trampoline (stub+0)
    code.push(0xe9);
    let jmp_end = stub + code.len() + 4;
    code.extend_from_slice(&rel(jmp_end, stub)?);
    Some((code, entry_at))
}

/// Applies the `r8`-argument entry hook (for `CSubtitleManager::ShowSubtitle`).
///
/// # Safety
/// Same as [`apply`].
#[cfg(windows)]
pub unsafe fn apply_r8_entry(
    base: usize,
    size: usize,
    site_at: usize,
    expected_head: &[u8],
    hook_fn: usize,
) -> Patched {
    use crate::graphics_settings::{matches, write_code};
    if !expected_head.starts_with(&SUBTITLE_PROLOGUE) {
        return Patched::Failed("expected_head does not start with SUBTITLE_PROLOGUE");
    }
    match unsafe { matches(base, size, site_at, expected_head) } {
        Err(why) => return Patched::Failed(why),
        Ok(false) => return Patched::Differs,
        Ok(true) => {}
    }
    let target = base + site_at;
    let Some(stub) = crate::console_insn::near(target) else {
        return Patched::Failed("no room for code near CSubtitleManager::ShowSubtitle");
    };
    let Some((code, entry_at)) = build_r8_entry_stub(stub, target, hook_fn) else {
        return Patched::Failed("subtitle stub out of rel32 reach");
    };
    let Some(to_entry) = rel(target + 5, entry_at) else {
        return Patched::Failed("subtitle jump out of rel32 reach");
    };
    let mut jump = [0x90u8; SUBTITLE_PROLOGUE.len()];
    jump[0] = 0xe9;
    jump[1..5].copy_from_slice(&to_entry);
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, code.len());
        if let Err(why) = write_code(target, &jump) {
            return Patched::Failed(why);
        }
    }
    Patched::Done
}

/// Installs the text translation/dump hook if `KHYZRO_TR_FILE` or `KHYZRO_TR_DUMP` is set.
///
/// # Safety
/// Same as [`apply`].
#[cfg(windows)]
pub unsafe fn apply_asked(base: usize, size: usize) {
    let tr_file = env_path("KHYZRO_TR_FILE", "VICTORY_TR_FILE");
    let dump_file = env_path("KHYZRO_TR_DUMP", "VICTORY_TR_DUMP");
    if tr_file.is_none() && dump_file.is_none() {
        return;
    }
    let mut loaded = 0usize;
    if let Some(ref path) = tr_file {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let dict = Dict::from_tsv(&text);
                loaded = dict.count;
                let _ = DICT.set(dict);
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "text_hook: failed to read translation TSV");
            }
        }
    }
    let mut dump_ready = false;
    if let Some(ref path) = dump_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut seen = HashSet::new();
        if let Ok(existing) = std::fs::read_to_string(path) {
            for line in existing.lines() {
                if let Some((en_raw, _)) = line.split_once('\t') {
                    seen.insert(fnv1a64(unescape_tsv(en_raw).as_bytes()));
                }
            }
        }
        let req_all = env_path("KHYZRO_TR_REQUEST_ALL", "VICTORY_TR_REQUEST_ALL").is_some();
        match OpenOptions::new().create(true).append(true).open(path) {
            Ok(file) => {
                let now = std::time::Instant::now();
                let pre_dump = req_all.then(|| PreDumpState {
                    started_at: now,
                    last_tick: now,
                    initialized: false,
                    finished: false,
                    valid_slots: Vec::new(),
                    cursor: 0,
                    wave: Vec::new(),
                    wave_started: now,
                    wave_num: 0,
                    tables_dumped: 0,
                    strings_dumped: 0,
                });
                if req_all {
                    REQUEST_ALL.store(true, Ordering::Relaxed);
                }
                let _ = DUMPER.set(Mutex::new(Dumper {
                    seen,
                    dumped_tables: HashSet::new(),
                    file: std::io::BufWriter::new(file),
                    pre_dump,
                }));
                dump_ready = true;
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "text_hook: failed to open dump TSV");
            }
        }
    }
    if loaded == 0 && !dump_ready {
        return;
    }
    IMAGE_BASE.store(base, Ordering::Relaxed);
    if env_path("KHYZRO_TR_DUMP_ALL", "VICTORY_TR_DUMP_ALL").is_some() {
        DUMP_ALL.store(true, Ordering::Relaxed);
    }
    // SAFETY: caller's contract.
    match unsafe { apply(base, size, RESOLVE_AT, RESOLVE_HEAD, on_resolve_text as *const () as usize) } {
        Patched::Done => {
            println!("text_hook: active (translations={loaded}, dump={dump_ready})");
            tracing::info!(
                site = format_args!("{:#x}", RESOLVE_AT),
                translations = loaded,
                dump = dump_ready,
                "text_hook: CTextDatabase::ResolveString patched"
            );
        }
        Patched::Differs => {
            tracing::warn!(
                site = format_args!("{:#x}", RESOLVE_AT),
                "text_hook: not patched (bytes differ; another build?)"
            );
        }
        Patched::Failed(why) => {
            tracing::warn!(site = format_args!("{:#x}", RESOLVE_AT), why, "text_hook: not patched");
        }
    }
    match unsafe { apply_r8_entry(base, size, SUBTITLE_AT, SUBTITLE_HEAD, on_show_subtitle as *const () as usize) } {
        Patched::Done => {
            println!("text_hook: subtitle hook active (site=0x{:x})", SUBTITLE_AT);
            tracing::info!(site = format_args!("{:#x}", SUBTITLE_AT), "text_hook: ShowSubtitle patched");
        }
        Patched::Differs => {
            tracing::warn!(site = format_args!("{:#x}", SUBTITLE_AT), "text_hook: ShowSubtitle bytes differ");
        }
        Patched::Failed(why) => {
            tracing::warn!(site = format_args!("{:#x}", SUBTITLE_AT), why, "text_hook: ShowSubtitle not patched");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsv_roundtrip_and_dict_lookup() {
        let sample = "# comment\nHello\\nWorld\tMerhaba\\nDünya — ğüşiöçİĞÜŞÖÇ\nSame\tSame\n";
        let dict = Dict::from_tsv(sample);
        assert_eq!(dict.count, 1);
        let ptr = dict.lookup(b"Hello\nWorld").expect("must find translated entry");
        let got = unsafe { std::ffi::CStr::from_ptr(ptr) }.to_str().unwrap();
        assert_eq!(got, "Merhaba\nDünya — ğüşiöçİĞÜŞÖÇ");
        assert!(dict.lookup(b"Same").is_none());
        assert_eq!(escape_tsv("A\tB\nC\\D"), "A\\tB\\nC\\\\D");
    }

    #[cfg(windows)]
    #[test]
    fn patched_resolver_calls_hook_and_returns_replacement() {
        use std::ffi::CStr;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static REPL: &[u8] = b"T\xc3\xbcrk\xc3\xa7e Test \xc4\x9f\xc5\x9f\xc4\xb1\xc4\xb0\0";
        extern "system" fn test_hook(_db: *const u8, text: *const c_char) -> *const c_char {
            if text.is_null() {
                return text;
            }
            let s = unsafe { CStr::from_ptr(text) }.to_bytes();
            if s == b"English" {
                REPL.as_ptr().cast()
            } else {
                text
            }
        }

        // Fake GetString: PROLOGUE (7 B) ; mov rax, rdx ; add rsp, 40h ; pop rbx ; pop rdi ; pop rsi ; ret
        static FAKE_FN: [u8; 18] = [
            0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40, // push rsi ; push rdi ; push rbx ; sub rsp, 40h
            0x48, 0x89, 0xd0, // mov rax, rdx
            0x48, 0x83, 0xc4, 0x40, // add rsp, 40h
            0x5b, 0x5f, 0x5e, 0xc3, // pop rbx ; pop rdi ; pop rsi ; ret
        ];
        unsafe {
            let image = VirtualAlloc(
                std::ptr::null(),
                0x10000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(FAKE_FN.as_ptr(), image.add(0x100), FAKE_FN.len());
            assert_eq!(
                apply(image as usize, 0x10000, 0x100, &FAKE_FN, test_hook as *const () as usize),
                Patched::Done
            );
            let call_fn: extern "system" fn(*const u8, *const c_char) -> *const c_char =
                std::mem::transmute(image.add(0x100));
            let res1 = call_fn(std::ptr::null(), b"English\0".as_ptr().cast());
            assert_eq!(CStr::from_ptr(res1).to_bytes(), &REPL[..REPL.len() - 1]);
            let res2 = call_fn(std::ptr::null(), b"Other\0".as_ptr().cast());
            assert_eq!(CStr::from_ptr(res2).to_bytes(), b"Other");
            assert!(call_fn(std::ptr::null(), std::ptr::null()).is_null());
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }

    #[cfg(windows)]
    #[test]
    fn patched_subtitle_r8_entry_replaces_r8_and_preserves_stack_arg() {
        use std::ffi::CStr;
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
        };

        static REPL: &[u8] = b"T\xc3\xbcrk\xc3\xa7e Altyaz\xc4\xb1\0";
        extern "system" fn test_hook(_db: *const u8, text: *const c_char) -> *const c_char {
            if text.is_null() {
                return text;
            }
            let s = unsafe { CStr::from_ptr(text) }.to_bytes();
            if s == b"Yo, you got, Cal." {
                REPL.as_ptr().cast()
            } else {
                text
            }
        }

        // Fake ShowSubtitle:
        // SUBTITLE_PROLOGUE (10 B) -> pushes 7 regs (56 B), so 5th arg is at [rsp + 0x28 + 56] = [rsp + 0x60].
        // Writes [rsp+0x60] (u32 color) into *(rcx as *mut u32), returns r8 in rax, pops 7 regs, ret.
        static FAKE_SUB: [u8; 32] = [
            0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, // 10 B prologue
            0x8b, 0x44, 0x24, 0x60, // mov eax, [rsp+0x60] (5th arg)
            0x89, 0x01, // mov [rcx], eax
            0x4c, 0x89, 0xc0, // mov rax, r8
            0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5e, 0x41, 0x5f, // pop 7 regs
            0xc3, // ret
            0x90, 0x90,
        ];
        unsafe {
            let image = VirtualAlloc(
                std::ptr::null(),
                0x10000,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            ) as *mut u8;
            assert!(!image.is_null());
            std::ptr::copy_nonoverlapping(FAKE_SUB.as_ptr(), image.add(0x200), FAKE_SUB.len());
            assert_eq!(
                apply_r8_entry(image as usize, 0x10000, 0x200, &FAKE_SUB, test_hook as *const () as usize),
                Patched::Done
            );
            let call_sub: extern "system" fn(*mut u32, u32, *const c_char, u32, u32) -> *const c_char =
                std::mem::transmute(image.add(0x200));
            let mut got_color = 0u32;
            let res = call_sub(
                &mut got_color,
                5000,
                b"Yo, you got, Cal.\0".as_ptr().cast(),
                0x1234,
                0xCAFE_BABE,
            );
            assert_eq!(got_color, 0xCAFE_BABE);
            assert_eq!(CStr::from_ptr(res).to_bytes(), &REPL[..REPL.len() - 1]);
            VirtualFree(image.cast(), 0, MEM_RELEASE);
        }
    }
}
