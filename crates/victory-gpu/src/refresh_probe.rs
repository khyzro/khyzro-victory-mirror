//! Sample the existing submission-time clean checks. Durations on parallel
//! paths overlap. Counters report worker time, not elapsed frame time.
use crate::shadow::Shadow;
use std::cell::Cell;
use std::io::{self, Write};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_TIMES"))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    On,
    Compare,
    Reverse,
}
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode("VICTORY_REFRESH_REUSE"))
}

fn overlap_mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode("VICTORY_REFRESH_OVERLAP"))
}

// Texture alias correctness defaults on. The optional A/B run uses the
// same present-aligned windows and CSV as the buffer comparisons.
fn alias_mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match victory_core::env::var("VICTORY_ALIAS_GPU_SOURCE").as_deref() {
        Ok("0") => Mode::Off,
        Ok("ab") => Mode::Compare,
        Ok("ba") => Mode::Reverse,
        _ => Mode::On,
    })
}

pub(crate) fn alias_enabled() -> bool {
    mode_enabled(alias_mode())
}

fn mix_mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode("VICTORY_REFRESH_MIX"))
}

pub(crate) fn mix_enabled() -> bool {
    mode_enabled(mix_mode())
}

fn large_order_mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode("VICTORY_LARGE_REFRESH_ORDER"))
}

static LARGE_ORDER: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(crate) fn large_order(buffers: usize, textures: usize) -> bool {
    let mode = large_order_mode();
    if mode == Mode::Off { return false }
    let age = crate::frame::current();
    let active = if matches!(mode, Mode::Compare | Mode::Reverse) {
        matches!((age / 48) % 4, 1 | 2) != (mode == Mode::Reverse)
    } else { true };
    LARGE_ORDER[usize::from(active)].fetch_add(1, Relaxed);
    LARGE_ORDER[2].fetch_add(buffers as u64, Relaxed);
    LARGE_ORDER[3].fetch_add(textures as u64, Relaxed);
    active
}

fn parse_mode(key: &str) -> Mode {
    match victory_core::env::var(key).as_deref() {
        Ok("1") => Mode::On,
        Ok("ab") => Mode::Compare,
        Ok("ba") => Mode::Reverse,
        _ => Mode::Off,
    }
}
static ARM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub(crate) fn reuse_configured() -> bool {
    mode() != Mode::Off
}
pub(crate) fn reuse_enabled() -> bool {
    mode_enabled(mode())
}

pub(crate) fn overlap_enabled() -> bool {
    mode_enabled(overlap_mode())
}

fn mode_enabled(value: Mode) -> bool {
    match value {
        Mode::On => true,
        Mode::Off => false,
        Mode::Compare => ARM.load(Relaxed),
        Mode::Reverse => !ARM.load(Relaxed),
    }
}
pub(crate) fn check_plan() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_OVERLAP_VERIFY"))
}
pub(crate) static PLANS_VERIFIED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn overlap_times() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_OVERLAP_TIMES"))
}

// Closed idle intervals (as on the host clock); large refresh batches, items
// claimed during the CPU plan, CPU plan time, and the whole parallel section.
static OVERLAP: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static MIX: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) fn mixed(spans: usize) {
    if overlap_times() {
        MIX[0].fetch_add(1, Relaxed);
        MIX[1].fetch_add(spans as u64, Relaxed);
    }
}
pub(crate) fn idle(total_us: u64, working_us: u64) {
    if overlap_times() {
        OVERLAP[0].fetch_add(total_us, Relaxed);
        OVERLAP[1].fetch_add(working_us, Relaxed);
    }
}
pub(crate) fn batch(claimed: usize, plan_us: u64, wall_us: u64) {
    if overlap_times() {
        for (i, value) in [1, claimed as u64, plan_us, wall_us]
            .into_iter()
            .enumerate()
        {
            OVERLAP[2 + i].fetch_add(value, Relaxed);
        }
    }
}

fn verify() -> bool {
    static VERIFY: OnceLock<bool> = OnceLock::new();
    *VERIFY.get_or_init(|| crate::switch::on("VICTORY_REFRESH_VERIFY"))
}
static VERIFIED: AtomicU64 = AtomicU64::new(0);
pub(crate) fn certified(exact: impl FnOnce() -> bool) {
    if verify() {
        assert!(exact(), "refresh proof disagrees with the journal");
        VERIFIED.fetch_add(1, Relaxed);
    }
}

static SAMPLES: [[AtomicU64; 2]; 8] = [const { [const { AtomicU64::new(0) }; 2] }; 8];
thread_local! { static SEQUENCE: Cell<u32> = const { Cell::new(0x4c81a72d) }; }

#[inline]
pub(crate) fn check(shadow: &Shadow, from: usize, to: usize, parallel: bool) -> bool {
    #[cfg(feature = "diagnostics")]
    if crate::copystat::ranges_dump() {
        let t = Instant::now();
        let clean = check_inner(shadow, from, to, parallel);
        crate::copystat::checked(from, to - from, t.elapsed().as_nanos() as u64, clean);
        return clean;
    }
    check_inner(shadow, from, to, parallel)
}

fn check_inner(shadow: &Shadow, from: usize, to: usize, parallel: bool) -> bool {
    if !enabled()
        || !SEQUENCE.with(|seed| {
            let n = seed.get().wrapping_mul(1664525).wrapping_add(1013904223);
            seed.set(n);
            n >> 27 == 0
        })
    {
        return shadow.nothing_new(from, to - from);
    }
    let t = Instant::now();
    let clean = shadow.nothing_new(from, to - from);
    let nanos = t.elapsed().as_nanos() as u64;
    let bucket = if !clean {
        3
    } else if shadow.in_place() || to == from {
        0
    } else if from >> 16 == (to - 1) >> 16 {
        1
    } else {
        2
    };
    let stats = &SAMPLES[4 * usize::from(parallel) + bucket];
    stats[0].fetch_add(1, Relaxed);
    stats[1].fetch_add(nanos, Relaxed);
    clean
}

pub(crate) fn header(w: &mut impl Write) -> io::Result<()> {
    crate::shadow_queue_probe::header(w)?;
    crate::host::upload_ready::header(w)?;
    if large_order_mode() != Mode::Off {
        write!(w, ",refresh_title_frame,large_normal,large_interleaved,large_buffers,large_textures")?;
    }
    if matches!(alias_mode(), Mode::Compare | Mode::Reverse) {
        write!(w, ",alias_gpu_source")?;
    }
    if matches!(mode(), Mode::Compare | Mode::Reverse) {
        write!(w, ",reuse")?;
    }
    if overlap_times() {
        write!(
            w,
            ",overlap,queue_idle_us,queue_working_us,overlap_batches,overlap_claimed,plan_us,front_group_us,mix,mix_batches,mix_spans"
        )?;
    }
    if check_plan() {
        write!(w, ",plans_verified")?;
    }
    if verify() {
        write!(w, ",verified_clean")?;
    }
    if enabled() {
        for path in ["serial", "parallel"] {
            for kind in ["direct", "single", "multi", "miss"] {
                write!(w, ",{path}_{kind}_count,{path}_{kind}_ns")?;
            }
        }
    }
    Ok(())
}

pub(crate) fn frame(w: &mut impl Write, frame: u64) -> io::Result<()> {
    crate::shadow_queue_probe::frame(w)?;
    crate::host::upload_ready::frame(w)?;
    if large_order_mode() != Mode::Off {
        write!(w, ",{}", crate::frame::current())?;
        for value in &LARGE_ORDER { write!(w, ",{}", value.swap(0, Relaxed))?; }
    }
    if matches!(alias_mode(), Mode::Compare | Mode::Reverse) {
        write!(w, ",{}", u8::from(alias_enabled()))?;
    }
    if matches!(mode(), Mode::Compare | Mode::Reverse) {
        write!(w, ",{}", u8::from(reuse_enabled()))?;
    }
    if overlap_times() {
        write!(w, ",{}", u8::from(overlap_enabled()))?;
        for v in &OVERLAP {
            write!(w, ",{}", v.swap(0, Relaxed))?;
        }
        write!(w, ",{}", u8::from(mix_enabled()))?;
        for v in &MIX {
            write!(w, ",{}", v.swap(0, Relaxed))?;
        }
    }
    if matches!(mode(), Mode::Compare | Mode::Reverse)
        || matches!(overlap_mode(), Mode::Compare | Mode::Reverse)
        || matches!(mix_mode(), Mode::Compare | Mode::Reverse)
        || matches!(alias_mode(), Mode::Compare | Mode::Reverse)
    {
        ARM.store(matches!((frame / 12) % 4, 1 | 2), Relaxed);
    }
    if check_plan() {
        write!(w, ",{}", PLANS_VERIFIED.swap(0, Relaxed))?;
    }
    if verify() {
        write!(w, ",{}", VERIFIED.swap(0, Relaxed))?;
    }
    if enabled() {
        for row in &SAMPLES {
            write!(
                w,
                ",{},{}",
                row[0].swap(0, Relaxed),
                row[1].swap(0, Relaxed)
            )?;
        }
    }
    Ok(())
}
