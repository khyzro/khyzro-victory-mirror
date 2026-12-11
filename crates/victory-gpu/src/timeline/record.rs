//! What is recorded, and when. Every event goes into one buffer made ahead:
//! a write takes a place in it (one atomic addition) and nothing else, so it
//! can be done anywhere, the handler of write faults included.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// What an event is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// A span of ours.
    Span,
    /// A run of list calls: `a` calls, `b` ticks inside them.
    Calls,
    /// A wait on the object `a` (an address, or a handle's value); `b`: the
    /// value of the host's fence it stands for (0: none, [`COPY_QUEUE`]).
    Wait,
    /// The object `a` is signalled or released.
    Wake,
    /// A call of the kernel's that took long; `a` its bytes.
    Kernel,
    /// Lists went to the card: `a` the value signalled behind them, `b` the
    /// place of their timestamps plus one.
    Sent,
    /// A present came back: a frame ends.
    Frame,
    /// The title is told something: `b` is stored at `a` (a fence, or what
    /// a list writes when it has run).
    Told,
    /// The title asked a fence (`a`) for its value and got `b`, again and
    /// again from the beginning to the end.
    Poll,
    /// Where a thread of the title's was: `a` the instruction, the stack
    /// what on its stack may be return addresses.
    Sample,
}

/// The `b` of a wait for the card's copy queue.
pub(super) const COPY_QUEUE: u64 = u64::MAX;

#[derive(Clone, Copy, Debug)]
pub(super) struct Event {
    pub(super) t0: u64,
    pub(super) t1: u64,
    pub(super) a: u64,
    pub(super) b: u64,
    pub(super) name: &'static str,
    pub(super) thread: u32,
    /// Its place among the stacks, plus one (0: none).
    pub(super) stack: u32,
    pub(super) cpu: u16,
    pub(super) kind: Kind,
}

struct Slot {
    event: std::cell::UnsafeCell<std::mem::MaybeUninit<Event>>,
    written: AtomicBool,
}

/// Events kept, and stacks.
const EVENTS: usize = 1 << 20;
const STACKS: usize = 1 << 16;
/// Return addresses of a stack.
pub(super) const DEPTH: usize = 14;

static ON: AtomicBool = AtomicBool::new(false);
static SLOTS: AtomicPtr<Slot> = AtomicPtr::new(std::ptr::null_mut());
static NEXT: AtomicUsize = AtomicUsize::new(0);
static STACK: AtomicPtr<[usize; DEPTH]> = AtomicPtr::new(std::ptr::null_mut());
static NEXT_STACK: AtomicUsize = AtomicUsize::new(0);

/// [`ticks`] per second.
pub(super) fn frequency() -> u64 {
    static TICKS: OnceLock<u64> = OnceLock::new();
    *TICKS.get_or_init(|| {
        let mut ticks = 0;
        // SAFETY: a valid out pointer.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut ticks) };
        ticks.max(1) as u64
    })
}

/// The performance counter: the clock the card's is calibrated against.
pub(crate) fn ticks() -> u64 {
    let mut ticks = 0;
    // SAFETY: a valid out pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks) };
    ticks as u64
}

pub(super) fn micros(ticks: u64) -> u64 {
    ticks.saturating_mul(1_000_000) / frequency()
}

/// Whether events are recorded now.
#[inline(always)]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub(super) fn thread() -> u32 {
    thread_local!(static ID: Cell<u32> = const { Cell::new(0) });
    ID.with(|id| {
        if id.get() == 0 {
            // SAFETY: a plain query.
            id.set(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
        }
        id.get()
    })
}

/// Records an event of this thread.
pub(super) fn put(kind: Kind, name: &'static str, t: (u64, u64), a: u64, b: u64, stack: u32) {
    put_of(thread(), kind, name, t, a, b, stack);
}

/// Records an event of `thread`.
fn put_of(thread: u32, kind: Kind, name: &'static str, (t0, t1): (u64, u64), a: u64, b: u64, stack: u32) {
    let slots = SLOTS.load(Ordering::Acquire);
    if slots.is_null() {
        return;
    }
    let at = NEXT.fetch_add(1, Ordering::Relaxed);
    if at >= EVENTS {
        return;
    }
    // SAFETY: a plain query.
    let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as u16;
    let event = Event { t0, t1, a, b, name, thread, stack, cpu, kind };
    // SAFETY: within the buffer, and this place was given to this call alone.
    unsafe {
        let slot = &*slots.add(at);
        (*slot.event.get()).write(event);
        slot.written.store(true, Ordering::Release);
    }
}

/// The caller's stack: its place, plus one.
fn stack() -> u32 {
    let stacks = STACK.load(Ordering::Acquire);
    if stacks.is_null() {
        return 0;
    }
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if at >= STACKS {
        return 0;
    }
    let mut frames = [0usize; DEPTH];
    // SAFETY: room for `DEPTH` return addresses; the place was given to this
    // call alone.
    unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            1,
            DEPTH as u32,
            frames.as_mut_ptr().cast(),
            std::ptr::null_mut(),
        );
        stacks.add(at).write(frames);
    }
    at as u32 + 1
}

/// Shorter spans of ours are not kept (microseconds).
const SHORTEST: u64 = 5;
/// The stack of a wait or a list call this long is kept (microseconds).
const DEEP: u64 = 50;

fn wait_focus() -> bool {
    static WAIT_FOCUS: OnceLock<bool> = OnceLock::new();
    *WAIT_FOCUS.get_or_init(|| crate::switch::on("VICTORY_TIMELINE_WAIT_FOCUS"))
}

/// A span of ours: from where it is made until it is dropped.
pub struct Span {
    name: &'static str,
    /// When it began (0: nothing is recorded).
    began: u64,
    args: (u64, u64),
}

/// A span named `name`.
#[inline(always)]
pub fn span(name: &'static str) -> Span {
    Span {
        name,
        began: if on() { ticks() } else { 0 },
        args: (0, 0),
    }
}

/// Records every invocation in an active trace for a caller whose count matters.
pub(crate) fn span_call<T>(name: &'static str, args: (u64, u64), call: impl FnOnce() -> T) -> T {
    if !on() {
        return call();
    }
    let began = ticks();
    let result = call();
    put(Kind::Span, name, (began, ticks()), args.0, args.1, 0);
    result
}

impl Span {
    /// Two values kept with this span in the timeline.
    pub fn args(&mut self, a: u64, b: u64) {
        self.args = (a, b);
    }

    /// The span ends here and another begins.
    #[inline(always)]
    pub fn next(&mut self, name: &'static str) {
        self.close();
        (self.name, self.began) = (name, if on() { ticks() } else { 0 });
        self.args = (0, 0);
    }

    /// The span ends here.
    #[inline(always)]
    pub fn end(self) {}

    fn close(&mut self) {
        let began = std::mem::take(&mut self.began);
        if began != 0 {
            let now = ticks();
            let shortest = if wait_focus() { DEEP } else { SHORTEST };
            if micros(now - began) >= shortest {
                put(Kind::Span, self.name, (began, now), self.args.0, self.args.1, 0);
            }
        }
    }
}

impl Drop for Span {
    #[inline(always)]
    fn drop(&mut self) {
        if self.began != 0 {
            self.close();
        }
    }
}

/// List calls closer than this (microseconds) are one event.
const RUN_GAP: u64 = 10;

/// A list call of the title's that took `took` has returned.
pub(crate) fn called(took: std::time::Duration) {
    if !on() {
        return;
    }
    let inside = (took.as_nanos() as u64).saturating_mul(frequency()) / 1_000_000_000;
    if wait_focus() && micros(inside) < DEEP {
        return;
    }
    let t1 = ticks();
    let t0 = t1 - inside;
    thread_local! {
        /// The run under way: from, to, calls, ticks inside them.
        static RUN: Cell<(u64, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    RUN.with(|run| {
        let (from, to, calls, sum) = run.get();
        if calls > 0 && micros(t0.saturating_sub(to)) < RUN_GAP {
            run.set((from, t1, calls + 1, sum + inside));
            return;
        }
        if calls > 0 {
            put(Kind::Calls, "list calls", (from, to), calls, sum, 0);
        }
        run.set((t0, t1, 1, inside));
    });
    if micros(inside) >= DEEP {
        put(Kind::Span, "a long list call", (t0, t1), 0, 0, stack());
    }
}

thread_local! {
    /// What the wait this thread makes now stands for ([`card_wait`]).
    static CARD: Cell<u64> = const { Cell::new(0) };
}

/// While it lives, this thread's waits are for the card.
pub(crate) struct CardWait(());

/// This thread's waits are for the card to reach `fence` (`None`: for its
/// copy queue) until what comes back is dropped.
pub(crate) fn card_wait(fence: Option<u64>) -> CardWait {
    CARD.with(|c| c.set(fence.unwrap_or(COPY_QUEUE)));
    CardWait(())
}

impl Drop for CardWait {
    fn drop(&mut self) {
        CARD.with(|c| c.set(0));
    }
}

/// This thread waited on `object` with `name` since `t0`.
pub(super) fn waited(name: &'static str, object: u64, t0: u64) {
    let t1 = ticks();
    let us = micros(t1 - t0);
    if us >= if wait_focus() { 20 } else { 2 } {
        let stack = if us >= DEEP { stack() } else { 0 };
        put(Kind::Wait, name, (t0, t1), object, CARD.with(Cell::get), stack);
    }
}

/// `object` is about to be signalled.
pub(super) fn woken(name: &'static str, object: u64) {
    if matches!(name, "SetEvent" | "ReleaseSemaphore") && object != 0 && trace_wakers() {
        let id = thread();
        for (wait, waker) in TITLE_EVENTS.iter().zip(&TITLE_WAKERS) {
            if wait.load(Ordering::Acquire) == object {
                waker.store(id, Ordering::Release);
            }
        }
    }
    let t = ticks();
    put(Kind::Wake, name, (t, t), object, 0, 0);
}

/// A call of the kernel's on `bytes` began at `t0`.
pub(super) fn kernel(name: &'static str, bytes: u64, address: u64, t0: u64) {
    let t1 = ticks();
    if micros(t1 - t0) >= 20 {
        put(Kind::Kernel, name, (t0, t1), bytes, address, 0);
    }
}

/// Lists went to the card between `t0` ([`ticks`]) and now, the value
/// `fence` signalled behind them, with the timestamps at `stamp`.
pub(crate) fn sent(t0: u64, fence: u64, stamp: Option<usize>) {
    if on() {
        put(Kind::Sent, "ExecuteCommandLists", (t0, ticks()), fence, stamp.map_or(0, |s| s as u64 + 1), 0);
    }
}

/// `value` is being stored at `at`, where the title looks for it.
#[inline(always)]
pub(crate) fn told(name: &'static str, at: usize, value: u64) {
    if on() && (!wait_focus() || wait_marker(name)) {
        let t = ticks();
        put(Kind::Told, name, (t, t), at as u64, value, 0);
    }
}

fn wait_marker(name: &str) -> bool {
    matches!(
        name,
        "an event asked for" | "a fence set" | "a fence value stored"
            | "written when its list had run" | "UAV allocation site"
            | "fault: opened a soft view run"
            | "watch: trusted view protection"
            | "BVH: CPU arena staging hit" | "BVH: CPU arena staging miss"
            | "send snapshot: large reserve hit" | "send snapshot: large reserve miss"
    ) || name.starts_with("Shared shadow pool:") || name.starts_with("Texture descriptor ")
}

/// The title asked the fence at `at` for its value, which is `value`.
#[inline(always)]
pub(crate) fn polled(at: usize, value: u64) {
    if !on() {
        return;
    }
    thread_local! {
        /// The same answer, again and again: fence, value, from, to.
        static SAME: Cell<(usize, u64, u64, u64)> = const { Cell::new((0, 0, 0, 0)) };
    }
    let t = ticks();
    SAME.with(|same| {
        let (fence, was, from, to) = same.get();
        if (fence, was) == (at, value) && micros(t.saturating_sub(to)) < 1000 {
            same.set((at, value, from, t));
            return;
        }
        if fence != 0 && micros(to.saturating_sub(from)) >= 100 {
            put(Kind::Poll, "asks a fence", (from, to), fence as u64, was, 0);
        }
        same.set((at, value, t, t));
    });
}

/// Threads of the title's that submit or present.
static TITLES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// The kernel event each known submitter waits on and the same-process
/// thread that last signalled it. Sample the signaller in later frames.
static TITLE_EVENTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static TITLE_WAKERS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static MAPPING_WORKERS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

pub(crate) fn mapping_thread() {
    if on() && trace_wakers() {
        note_sample_thread(&MAPPING_WORKERS, thread());
    }
}

fn trace_wakers() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TIMELINE_WAKERS"))
}

/// This thread is one of the title's that submit: what it does is sampled.
#[inline(always)]
pub(crate) fn title_thread() {
    if !on() {
        return;
    }
    note_sample_thread(&TITLES, thread());
}

fn note_sample_thread(threads: &[AtomicU32], id: u32) {
    for place in threads {
        match place.load(Ordering::Relaxed) {
            there if there == id => return,
            0 if place.compare_exchange(0, id, Ordering::Relaxed, Ordering::Relaxed).is_ok() => return,
            _ => {}
        }
    }
}

/// Looks every quarter of a millisecond where the title's submitting threads
/// are, while the recording goes on: what they do outside our calls (a loop
/// on a value in memory has no event of its own).
fn sample() {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext};
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME,
    };
    /// `GetThreadContext` wants a 16-byte aligned context.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);
    let mut open: Vec<(u32, *mut std::ffi::c_void)> = Vec::new();
    let flags = if trace_wakers() { CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64 } else { CONTEXT_CONTROL_AMD64 };
    while on() {
        let mut sampled = [0; TITLES.len() + TITLE_WAKERS.len() + MAPPING_WORKERS.len()];
        let watched = TITLES.iter().chain(&TITLE_WAKERS).chain(&MAPPING_WORKERS);
        for (index, place) in watched.enumerate() {
            let id = place.load(Ordering::Relaxed);
            if id == 0 || sampled[..index].contains(&id) {
                continue;
            }
            sampled[index] = id;
            let thread = match open.iter().find(|o| o.0 == id) {
                Some(o) => o.1,
                None => {
                    // SAFETY: a thread of our own process.
                    let handle = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, id) };
                    open.push((id, handle));
                    handle
                }
            };
            if thread.is_null() {
                continue;
            }
            let mut words = [0usize; 64];
            // SAFETY: zeroed is a valid CONTEXT; the thread is another one of
            // this process and runs on before anything here allocates or
            // locks; its stack is read from its pointer to the end of that
            // page alone.
            let (at, address_register) = unsafe {
                let mut context = Aligned(std::mem::zeroed());
                context.0.ContextFlags = flags;
                if SuspendThread(thread) == u32::MAX {
                    continue;
                }
                let known = GetThreadContext(thread, &mut context.0) != 0;
                if known {
                    let sp = context.0.Rsp as usize & !7;
                    let n = ((sp | 0xfff) + 1 - sp) / 8;
                    for (i, word) in words.iter_mut().enumerate().take(n) {
                        *word = (sp as *const usize).add(i).read_volatile();
                    }
                }
                ResumeThread(thread);
                if known { (context.0.Rip as usize, context.0.Rdi) } else { (0, 0) }
            };
            let t = ticks();
            // What lies near the instruction may be a return address; where
            // the instruction is the system's, all of it may tell something.
            let mut frames = [0usize; DEPTH];
            let near = words.iter().copied().filter(|w| *w != 0 && (at >> 40 == 0x7f || w.abs_diff(at) < 0x1000_0000));
            for (frame, word) in frames.iter_mut().zip(near) {
                *frame = word;
            }
            put_of(id, Kind::Sample, "a sample", (t, t), at as u64, address_register, keep(frames));
        }
        let until = ticks() + frequency() / if wait_focus() { 1000 } else { 4000 };
        while ticks() < until {
            std::hint::spin_loop();
        }
    }
    for (_, handle) in open {
        // SAFETY: opened above.
        unsafe { CloseHandle(handle) };
    }
}

/// `frames` among the stacks: its place, plus one.
fn keep(frames: [usize; DEPTH]) -> u32 {
    let stacks = STACK.load(Ordering::Acquire);
    let at = NEXT_STACK.fetch_add(1, Ordering::Relaxed);
    if stacks.is_null() || at >= STACKS {
        return 0;
    }
    // SAFETY: the place was given to this call alone.
    unsafe { stacks.add(at).write(frames) };
    at as u32 + 1
}

/// What was asked for.
struct Asked {
    file: std::path::PathBuf,
    /// Seconds after which a recording begins, for each.
    after: Vec<f64>,
    length: CaptureLength,
    slow_frame_us: Option<u64>,
    started: std::time::Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CaptureLength {
    Frames(u64),
    Seconds(f64),
}

impl CaptureLength {
    fn reached(self, frames: u64, seconds: f64) -> bool {
        match self {
            Self::Frames(limit) => frames >= limit,
            Self::Seconds(limit) => seconds >= limit,
        }
    }
}

/// `<from s>[+<from s>..],<frames or duration with s suffix>,<file>`, or a file alone.
fn parse(text: &str) -> (Option<(Vec<f64>, CaptureLength)>, &str) {
    let mut parts = text.splitn(3, ',');
    if let (Some(from), Some(length), Some(file)) = (parts.next(), parts.next(), parts.next())
        && let Ok(from) = from.split('+').map(|f| f.trim().parse::<f64>()).collect::<Result<Vec<f64>, _>>()
    {
        let length = length.trim();
        if let Some(seconds) = length.strip_suffix('s')
            && let Ok(seconds) = seconds.parse::<f64>()
            && seconds.is_finite() && seconds > 0.0
        {
            return (Some((from, CaptureLength::Seconds(seconds))), file);
        }
        if let Ok(frames) = length.parse::<u64>() {
            return (Some((from, CaptureLength::Frames(frames.clamp(1, 60)))), file);
        }
    }
    (None, text)
}

/// The variables, read once (before the title runs: its imports are bound
/// by them).
fn asked() -> Option<&'static Asked> {
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let file = victory_core::env::var_os("VICTORY_TIMELINE").filter(|v| !v.is_empty())?;
            let number = |name: &str| victory_core::env::var(name).ok().and_then(|v| v.trim().parse::<f64>().ok());
            let text = file.to_string_lossy();
            let (when, file) = parse(&text);
            let (after, length) = when.unwrap_or_else(|| {
                (
                    vec![number("VICTORY_TIMELINE_AT").unwrap_or(60.0)],
                    CaptureLength::Frames(number("VICTORY_TIMELINE_FRAMES").map_or(3, |n| n as u64).clamp(1, 60)),
                )
            });
            Some(Asked {
                file: file.into(),
                after,
                length,
                slow_frame_us: number("VICTORY_TIMELINE_SLOW_FRAME_MS")
                    .filter(|&ms| ms.is_finite() && ms >= 1.0)
                    .map(|ms| (ms * 1_000.0) as u64),
                started: std::time::Instant::now(),
            })
        })
        .as_ref()
}

/// Whether a timeline was asked for.
pub(super) fn wanted() -> bool {
    asked().is_some()
}

/// Where the recording is.
struct Stage {
    ready: bool,
    began: Option<std::time::Instant>,
    last_present: u64,
    frames: u64,
    /// Recordings made, and whether one is being written.
    made: usize,
    writing: bool,
    before: Option<super::report::Threads>,
    sampler_prepared: bool,
    sampler_start: Option<std::sync::mpsc::SyncSender<()>>,
    sampler_threads: Option<std::sync::mpsc::Receiver<super::report::Threads>>,
}

/// Take the process snapshot off the game's present thread. The sampler
/// can park until recording is armed, so opening the capture itself never
/// waits for the Windows thread enumeration.
fn prepare_sampler(stage: &mut Stage) {
    let (start, started) = std::sync::mpsc::sync_channel(1);
    let (threads, snapshot) = std::sync::mpsc::sync_channel(1);
    stage.sampler_prepared = true;
    if std::thread::Builder::new().name("victory-sample".into()).spawn(move || {
        let _ = threads.send(super::report::Threads::now());
        if started.recv().is_ok() {
            sample();
        }
    }).is_ok() {
        stage.sampler_start = Some(start);
        stage.sampler_threads = Some(snapshot);
    } else {
        tracing::warn!("the timeline is without samples of the title's threads");
    }
}

/// The title's present came back.
pub(crate) fn presented() {
    let Some(asked) = asked() else {
        return;
    };
    static STAGE: Mutex<Stage> = Mutex::new(Stage {
        ready: false,
        began: None,
        last_present: 0,
        frames: 0,
        made: 0,
        writing: false,
        before: None,
        sampler_prepared: false,
        sampler_start: None,
        sampler_threads: None,
    });
    let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(&after) = asked.after.get(stage.made) else {
        return;
    };
    if stage.writing {
        return;
    }
    let elapsed = asked.started.elapsed().as_secs_f64();
    if elapsed + 5.0 < after {
        return;
    }
    if !stage.ready {
        // Reserve and touch CPU pages and construct the stamp lists away
        // from the target interval. Doing that at `after` can create the
        // very long present the recording was meant to explain.
        stage.ready = true;
        let _ = (wait_focus(), trace_wakers(), frequency());
        make_room();
        if victory_core::env::var_os("VICTORY_TIMELINE_GPU_TIMESTAMPS").is_none_or(|value| value != "0") {
            crate::host::timeline_ready();
        }
    }
    if !stage.sampler_prepared {
        prepare_sampler(&mut stage);
    }
    if elapsed < after {
        return;
    }
    let Some(began) = stage.began else {
        stage.before = stage.sampler_threads.take().and_then(|snapshot| snapshot.try_recv().ok());
        stage.began = Some(std::time::Instant::now());
        stage.last_present = ticks();
        begin();
        boundary("timeline begins", asked);
        tracing::info!(file = %asked.file.display(), length = ?asked.length, elapsed, wait_focus = wait_focus(), "the timeline begins (VICTORY_TIMELINE)");
        if let Some(start) = stage.sampler_start.take() {
            let _ = start.try_send(());
        }
        frame();
        return;
    };
    let present = ticks();
    let interval_us = micros(present.saturating_sub(stage.last_present));
    stage.last_present = present;
    frame();
    stage.frames += 1;
    let slow = asked.slow_frame_us.is_some_and(|limit| interval_us >= limit);
    if !slow && !asked.length.reached(stage.frames, began.elapsed().as_secs_f64()) {
        return;
    }
    if slow {
        put(Kind::Told, "timeline slow frame", (present, present), interval_us, 0, 0);
        tracing::info!(elapsed, interval_us, "timeline caught a slow present");
    }
    boundary("timeline ends", asked);
    ON.store(false, Ordering::SeqCst);
    stage.writing = true;
    let before = stage.before.take().unwrap_or_default();
    // Several recordings: a file each.
    let file = match asked.after.len() {
        1 => asked.file.clone(),
        _ => {
            let end = asked.file.extension().map_or("json".into(), |e| e.to_string_lossy().into_owned());
            asked.file.with_extension(format!("{after:.0}.{end}"))
        }
    };
    drop(stage);
    let write = move || {
        let after = super::report::Threads::now();
        // The spans under way at the last present end first.
        std::thread::sleep(std::time::Duration::from_millis(250));
        let data = end();
        super::report::write(&file, data, &before, &after, crate::host::timeline_stamps());
        crate::host::timeline_restart();
        let mut stage = STAGE.lock().unwrap_or_else(|e| e.into_inner());
        (stage.began, stage.frames, stage.writing) = (None, 0, false);
        stage.sampler_prepared = false;
        stage.made += 1;
    };
    if std::thread::Builder::new().name("victory-timeline".into()).spawn(write).is_err() {
        tracing::warn!("no thread to write the timeline");
    }
}

/// A frame ends now.
pub(super) fn frame() {
    let t = ticks();
    put(Kind::Frame, "present", (t, t), 0, 0, 0);
}

fn boundary(name: &'static str, asked: &Asked) {
    let at = ticks();
    put(Kind::Told, name, (at, at), 0, asked.started.elapsed().as_micros() as u64, 0);
}

/// Makes the buffers (kept for good: a thread may be about to write).
pub(super) fn make_room() {
    if !SLOTS.load(Ordering::Acquire).is_null() {
        return;
    }
    fn zeroed<T>(n: usize) -> *mut T {
        let layout = std::alloc::Layout::array::<T>(n).expect("a small number");
        // SAFETY: both arrays have a nonzero layout and are unpublished.
        let raw = unsafe { std::alloc::alloc_zeroed(layout) };
        if raw.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        // Commit the zeroed pages now so that initial recording writes do
        // not fault them in during the target frame's critical path.
        for offset in (0..layout.size()).step_by(4096) {
            // SAFETY: this byte is inside the new allocation.
            unsafe { raw.add(offset).write_volatile(0) };
        }
        raw.cast()
    }
    STACK.store(zeroed(STACKS), Ordering::Release);
    SLOTS.store(zeroed(EVENTS), Ordering::Release);
}

/// Recording starts.
pub(super) fn begin() {
    ON.store(true, Ordering::SeqCst);
}

/// What was recorded, in no order.
pub(super) struct Data {
    pub(super) events: Vec<Event>,
    pub(super) stacks: Vec<[usize; DEPTH]>,
    /// Events there was no room for.
    pub(super) lost: usize,
}

/// Recording ends.
pub(super) fn end() -> Data {
    ON.store(false, Ordering::SeqCst);
    // Those about to write do.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let taken = NEXT.load(Ordering::SeqCst);
    TITLES.iter().chain(&TITLE_WAKERS).chain(&MAPPING_WORKERS)
        .for_each(|t| t.store(0, Ordering::SeqCst));
    TITLE_EVENTS.iter().for_each(|event| event.store(0, Ordering::SeqCst));
    let slots = SLOTS.load(Ordering::Acquire);
    let mut events = Vec::with_capacity(taken.min(EVENTS));
    for at in 0..taken.min(EVENTS) {
        // SAFETY: within the buffer; a written place is never written again.
        unsafe {
            let slot = &*slots.add(at);
            if slot.written.load(Ordering::Acquire) {
                events.push((*slot.event.get()).assume_init());
                slot.written.store(false, Ordering::Release);
            }
        }
    }
    NEXT.store(0, Ordering::SeqCst);
    let count = NEXT_STACK.swap(0, Ordering::SeqCst).min(STACKS);
    // SAFETY: that many were given out; each was written before the event
    // that names it.
    let stacks = unsafe { std::slice::from_raw_parts(STACK.load(Ordering::Acquire), count) }.to_vec();
    Data {
        events,
        stacks,
        lost: taken.saturating_sub(EVENTS),
    }
}

/// Objects threads stand at now, by a hash of theirs: releases of a lock
/// nobody waits for are not recorded.
static STOOD_AT: [AtomicU32; 4096] = [const { AtomicU32::new(0) }; 4096];

fn place(object: u64) -> &'static AtomicU32 {
    &STOOD_AT[(object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize]
}

/// This thread is about to wait for `object`, until what comes back is
/// dropped.
pub(super) fn standing(name: &'static str, object: u64) -> Standing {
    place(object).fetch_add(1, Ordering::SeqCst);
    let watched = if object != 0 && matches!(name, "WaitForSingleObject" | "WaitForSingleObjectEx")
        && trace_wakers()
    {
        let id = thread();
        TITLES.iter().position(|slot| slot.load(Ordering::Relaxed) == id)
            .map(|slot| (slot, TITLE_EVENTS[slot].swap(object, Ordering::AcqRel)))
    } else {
        None
    };
    Standing { object, watched }
}

/// Keeps the event visible to its signaller until the wait returns.
pub(super) struct Standing {
    object: u64,
    watched: Option<(usize, u64)>,
}

impl Drop for Standing {
    fn drop(&mut self) {
        place(self.object).fetch_sub(1, Ordering::SeqCst);
        if let Some((slot, previous)) = self.watched {
            let _ = TITLE_EVENTS[slot].compare_exchange(self.object, previous, Ordering::AcqRel, Ordering::Relaxed);
        }
    }
}

/// Whether a thread may wait for `object`.
pub(super) fn stood_at(object: u64) -> bool {
    place(object).load(Ordering::SeqCst) != 0
}

#[cfg(test)]
mod tests {
    use super::{CaptureLength, parse, wait_marker};

    #[test]
    fn a_timeline_is_asked_for_by_seconds_frames_and_a_file() {
        assert_eq!(parse("120,20,D:/a.json"), (Some((vec![120.0], CaptureLength::Frames(20))), "D:/a.json"));
        assert_eq!(parse("120+130.5,20,D:/a,b.json"), (Some((vec![120.0, 130.5], CaptureLength::Frames(20))), "D:/a,b.json"));
        assert_eq!(parse("71.0,2.8s,D:/a.json"), (Some((vec![71.0], CaptureLength::Seconds(2.8))), "D:/a.json"));
        assert_eq!(parse("D:/a,1,2.json"), (None, "D:/a,1,2.json"));
        assert_eq!(parse("D:/a.json"), (None, "D:/a.json"));
    }

    #[test]
    fn wait_focused_timeline_keeps_fences_and_pool_markers() {
        assert!(wait_marker("a fence value stored"));
        assert!(wait_marker("Shared shadow pool: ready 16 MiB"));
        assert!(wait_marker("Texture descriptor waits for its upload"));
        assert!(!wait_marker("Barrier origin: enhanced buffer"));
    }
}
