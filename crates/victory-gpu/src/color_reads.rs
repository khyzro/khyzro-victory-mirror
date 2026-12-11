//! First CPU touches of the color network's scratch, in native diagnostic runs.
//! Only the HLE's own dedicated reservation can be sampled. Resource binding
//! confirms its identity. No readback decision depends on these observations.
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::System::Memory::{
    MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_READWRITE, VirtualProtect, VirtualQuery,
};

const COLOR_BYTES: usize = 0x1412200;
pub(crate) const SERIES_X_BYTES: usize = 90 << 20;
const PAGE: usize = 4096;
const WORDS: usize = SERIES_X_BYTES.div_ceil(PAGE * 64);
const SAMPLE: usize = 32;
type Bits = [AtomicU64; WORDS];
const fn bits() -> Bits {
    [const { AtomicU64::new(0) }; WORDS]
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static LIVE: Mutex<bool> = Mutex::new(false);
static ARMED: Bits = bits();
static COVERED: Bits = bits();
static CURSOR: AtomicUsize = AtomicUsize::new(0);
static BIND_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static LOST: AtomicU64 = AtomicU64::new(0);
// title exe, title DLLs, this runtime, other modules. Each has reads and writes.
static ACCESSES: [Bits; 8] = [const { bits() }; 8];
static EVENTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
// An image-relative offset lets the matching host PDB identify what read the
// data. Only the first touch of a sampled page contributes to these counters.
static HOST_READERS: [(AtomicUsize, AtomicU64); 16] =
    [const { (AtomicUsize::new(0), AtomicU64::new(0)) }; 16];
// Loader callbacks run outside the observer. The observer itself only uses atomics.
static IMAGES: [(AtomicUsize, AtomicUsize, AtomicUsize); 48] = [const {
    (
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        AtomicUsize::new(0),
    )
}; 48];

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| series_x_sample() || crate::switch::on("VICTORY_COLOR_READ_SAMPLE"))
}

pub(crate) fn series_x_sample() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SERIES_X_BUFFER_SAMPLE"))
}

fn len() -> usize {
    if series_x_sample() { SERIES_X_BYTES } else { COLOR_BYTES }
}

/// The host runner and the images the runtime loads for this game.
pub fn game_image(base: usize, executable: bool) {
    image(base, usize::from(!executable));
}

fn image(base: usize, class: usize) {
    if !enabled() || base == 0 {
        return;
    }
    let mut end = base;
    while let Some(info) = region(end) {
        if info.AllocationBase as usize != base {
            break;
        }
        let next = info.BaseAddress as usize + info.RegionSize;
        if next <= end {
            break;
        }
        end = next;
    }
    if end == base {
        return;
    }
    for (start, limit, kind) in &IMAGES {
        if start
            .compare_exchange(0, usize::MAX, AcqRel, Relaxed)
            .is_ok()
        {
            kind.store(class, Relaxed);
            limit.store(end, Relaxed);
            start.store(base, Release);
            return;
        }
    }
}

pub fn forget_image(base: usize) {
    if enabled() {
        for (start, _, _) in &IMAGES {
            let _ = start.compare_exchange(base, 0, AcqRel, Relaxed);
        }
    }
}

fn region(at: usize) -> Option<MEMORY_BASIC_INFORMATION> {
    let mut info = std::mem::MaybeUninit::uninit();
    // SAFETY: VirtualQuery fills this structure on success.
    (unsafe {
        VirtualQuery(
            at as _,
            info.as_mut_ptr(),
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    } != 0)
        .then(|| unsafe { info.assume_init() })
}

pub fn allocated(at: usize, bytes: usize) {
    if !enabled() || bytes != len().next_multiple_of(64 << 10) {
        return;
    }
    let _lock = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if BASE.compare_exchange(0, at, AcqRel, Relaxed).is_err() {
        return;
    }
    CURSOR.store(0, Relaxed);
    BIND_FRAME.store(u64::MAX, Relaxed);
    LOST.store(0, Relaxed);
    for word in &COVERED {
        word.store(0, Relaxed);
    }
    for pages in &ACCESSES {
        for word in pages {
            word.store(0, Relaxed);
        }
    }
    for n in &EVENTS {
        n.store(0, Relaxed);
    }
    for (site, count) in &HOST_READERS {
        site.store(0, Relaxed);
        count.store(0, Relaxed);
    }
    if let Some(info) = region(allocated as *const () as usize) {
        image(info.AllocationBase as usize, 2);
    }
    crate::watch::install();
}

pub fn freeing(at: usize) {
    if at != BASE.load(Acquire) {
        return;
    }
    let mut live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    *live = false;
    // Restore only guards still owned by this observation before removing its
    // identity. A page touched meanwhile is already read/write.
    for (index, word) in ARMED.iter().enumerate() {
        let mut set = word.load(Acquire);
        while set != 0 {
            let bit = set.trailing_zeros() as usize;
            let addr = at + (index * 64 + bit) * PAGE;
            if region(addr).is_some_and(|info| info.Protect == PAGE_READWRITE | PAGE_GUARD) {
                let mut old = 0;
                // SAFETY: the allocator still holds the reservation.
                unsafe {
                    VirtualProtect(addr as _, PAGE, PAGE_READWRITE, &mut old);
                }
            }
            set &= set - 1;
        }
        word.store(0, Relaxed);
    }
    BASE.store(0, Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree,
    };

    #[test]
    fn native_reads_and_writes_mark_their_own_pages() {
        if !enabled() {
            return;
        }
        let bytes = len().next_multiple_of(64 << 10);
        // SAFETY: a fresh, committed test buffer with the same rounded size.
        let base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                bytes,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(base, 0);
        allocated(base, bytes);
        bind(base, len());
        sample();
        unsafe {
            assert_eq!((base as *const u8).read_volatile(), 0);
            ((base + PAGE) as *mut u8).write_volatile(42);
        }
        assert_ne!(ACCESSES[4][0].load(Relaxed) & 1, 0);
        assert_ne!(ACCESSES[5][0].load(Relaxed) & 2, 0);
        assert_eq!(ACCESSES[4][0].load(Relaxed) & 4, 0);
        freeing(base);
        assert_eq!(region(base + 2 * PAGE).unwrap().Protect, PAGE_READWRITE);
        unsafe {
            VirtualFree(base as _, 0, MEM_RELEASE);
        }
    }
}

pub(crate) fn bind(at: usize, len: usize) {
    if at != BASE.load(Acquire) || len != self::len() {
        return;
    }
    *LIVE.lock().unwrap_or_else(|e| e.into_inner()) = true;
    let frame = crate::frame::current();
    if frame % 2 == 0 && BIND_FRAME.swap(frame, Relaxed) != frame {
        sample();
    }
}

pub(crate) fn present(frame: u64) {
    if frame % 2 == 1 && BASE.load(Acquire) != 0 {
        sample();
    }
}

fn sample() {
    let live = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if !*live {
        return;
    }
    let base = BASE.load(Acquire);
    let pages = len().div_ceil(PAGE);
    let sample = if series_x_sample() { 128 } else { SAMPLE };
    let first = CURSOR.fetch_add(sample, Relaxed) % pages;
    for i in 0..sample {
        let page = (first + i) % pages;
        let addr = base + page * PAGE;
        let Some(info) = region(addr) else {
            continue;
        };
        if info.Type != MEM_PRIVATE || info.Protect != PAGE_READWRITE {
            continue;
        }
        let bit = 1 << (page % 64);
        let word = &ARMED[page / 64];
        if word.fetch_or(bit, AcqRel) & bit != 0 {
            LOST.fetch_add(1, Relaxed);
        }
        let mut previous = 0;
        // SAFETY: one committed, writable page of our dedicated graphics buffer,
        // held across the call. Windows clears this flag on the first access.
        if unsafe { VirtualProtect(addr as _, PAGE, PAGE_READWRITE | PAGE_GUARD, &mut previous) }
            == 0
        {
            word.fetch_and(!bit, AcqRel);
        } else {
            COVERED[page / 64].fetch_or(bit, Relaxed);
        }
    }
}

/// First touch only. The original read/write proceeds normally after Windows
/// consumes the one-shot guard. No allocation, logging or locks here.
pub(crate) fn touched(at: usize, instruction: usize, access: usize) -> bool {
    let base = BASE.load(Acquire);
    if base == 0 || at.wrapping_sub(base) >= len().next_multiple_of(PAGE) || access > 1 {
        return false;
    }
    let page = (at - base) / PAGE;
    let bit = 1 << (page % 64);
    if ARMED[page / 64].fetch_and(!bit, AcqRel) & bit == 0 {
        return false;
    }
    let (class, image_base) = IMAGES
        .iter()
        .find_map(|(start, end, kind)| {
            let start = start.load(Acquire);
            (start != 0 && instruction >= start && instruction < end.load(Relaxed))
                .then(|| (kind.load(Relaxed), start))
        })
        .unwrap_or((3, 0));
    if class == 2 && access == 0 {
        let rva = instruction - image_base;
        for (site, count) in &HOST_READERS {
            let mut recorded = site.load(Relaxed);
            if recorded == 0 {
                recorded = match site.compare_exchange(0, rva, Relaxed, Relaxed) {
                    Ok(_) => rva,
                    Err(winner) => winner,
                };
            }
            if recorded == rva {
                count.fetch_add(1, Relaxed);
                break;
            }
        }
    }
    let group = class * 2 + access;
    ACCESSES[group][page / 64].fetch_or(bit, Relaxed);
    EVENTS[group].fetch_add(1, Relaxed);
    true
}

pub(crate) fn api(at: usize, len: usize, name: &str, range: Option<(usize, usize)>) {
    let base = BASE.load(Acquire);
    if base != 0 && at.wrapping_sub(base) < self::len() {
        tracing::info!(target: "victory_gpu::copystat", "color scratch API {name} offset={} bytes={len} range={range:?}", at-base);
    }
}

pub(crate) fn report() {
    if BASE.load(Acquire) == 0 {
        return;
    }
    let count = |v: &Bits| v.iter().map(|w| w.load(Relaxed).count_ones()).sum::<u32>();
    let pages = ACCESSES.each_ref().map(count);
    let events = EVENTS.each_ref().map(|n| n.load(Relaxed));
    tracing::info!(target: "victory_gpu::copystat", base=BASE.load(Acquire), "color scratch CPU first touches covered={}/{} unknown_clear={} pages={pages:?} events={events:?} (exe R/W, guest DLL R/W, runtime R/W, other R/W)", count(&COVERED), len().div_ceil(PAGE), LOST.load(Relaxed));
    let sites: Vec<_> = HOST_READERS
        .iter()
        .filter_map(|(site, count)| {
            let rva = site.load(Relaxed);
            (rva != 0).then(|| (rva, count.load(Relaxed)))
        })
        .collect();
    if !sites.is_empty() {
        tracing::info!(target: "victory_gpu::copystat", "color scratch runtime read sites (RVA, samples) {sites:?}");
    }
    // Preserve the exact 4 KiB ranges for any observed game-side read.
    for (label, group) in [("exe", 0), ("dll", 2), ("other", 6), ("runtime", 4)] {
        if group == 4 && !series_x_sample() { continue; }
        if pages[group] == 0 {
            continue;
        }
        let mask: Vec<_> = ACCESSES[group]
            .iter().take(len().div_ceil(PAGE * 64))
            .map(|w| format!("{:016x}", w.load(Relaxed)))
            .collect();
        tracing::info!(target: "victory_gpu::copystat", "color scratch read page mask {label} {}", mask.join(" "));
    }
}
