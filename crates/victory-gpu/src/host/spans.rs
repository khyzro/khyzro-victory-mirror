//! Diagnostics: how long the card itself works on our submissions, by its own
//! timestamps (`VICTORY_CARD_SPANS=1`). The clock of the frame line
//! (`card_clock_line`) counts from the call that sends a submission to the
//! moment a thread of ours wakes behind its last signal: the time the system
//! takes to hand a submission to the card and to report it done is in it, 40
//! times a frame. Here two lists made once, of nothing but a timestamp, stand
//! around each submission.

use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Host;

/// Submissions stamped before the first stamps are read and used again.
const SPANS: usize = 512;

/// The stamps of one queue's submissions.
pub(super) struct Spans {
    _allocator: ID3D12CommandAllocator,
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    /// The mapped results, two a submission.
    data: usize,
    lists: Vec<ID3D12CommandList>,
    ticks_per_ms: f64,
    next: usize,
    /// The title queue's kind of the submission each pair of stamps is of.
    kinds: Vec<u8>,
    sums: Sums,
    /// `VICTORY_SPAN_CSV`: per pair, the CPU time (QPC) the submission was ready to send and
    /// the thread that made it ready; the card's clock against QPC (card ticks, QPC ticks,
    /// QPC ticks a second) and QPC against unix microseconds.
    cpu: Vec<(i64, u32)>,
    calib: (u64, i64, f64, i64, f64),
}

// SAFETY: free-threaded objects and a mapping only read behind a lock.
unsafe impl Send for Spans {}

/// What the stamps read so far add up to.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Sums {
    /// Submissions, ticks the card worked on them, ticks between them.
    count: u64,
    busy: u64,
    between: u64,
    /// Ticks of the longest one, and the last one's end.
    longest: u64,
    last: u64,
    /// Ticks worked on submissions of the title's drawing queue, of parts of
    /// several queues joined, of its compute queue and of its copy queue (by
    /// the queue's list type: 0, 1 for joined, 2, 3).
    by_kind: [u64; 4],
}

impl Sums {
    /// A submission that ran from `start` to `end` (card ticks), after those
    /// before it. The start's stamp may be of before the last one's end: the
    /// part before that end is the last one's.
    fn add(&mut self, start: u64, end: u64) -> u64 {
        if start == 0 || end < start {
            return 0;
        }
        let start = start.max(self.last);
        let took = end.saturating_sub(start);
        if self.last != 0 {
            self.between += start - self.last;
        }
        self.count += 1;
        self.busy += took;
        self.longest = self.longest.max(took);
        self.last = end.max(self.last);
        took
    }
}

/// `VICTORY_SPAN_CSV=<file>` (with `VICTORY_CARD_SPANS=1`): one line per stamped submission:
/// the unix microseconds it was ready to send (CPU), the card started it and ended it, the
/// title queue's kind, and the thread that made it ready.
fn csv() -> Option<&'static Mutex<std::io::BufWriter<std::fs::File>>> {
    static OUT: std::sync::OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = std::sync::OnceLock::new();
    OUT.get_or_init(|| {
        let path = victory_core::env::var_os("VICTORY_SPAN_CSV")?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(path).ok()?);
        use std::io::Write;
        let _ = writeln!(f, "ready_us,gpu_start_us,gpu_end_us,kind,thread");
        Some(Mutex::new(f))
    })
    .as_ref()
}

/// Writes out what the span file holds so far (each frame line).
pub(super) fn flush_csv() {
    if let Some(out) = csv() {
        use std::io::Write;
        let _ = out.lock().unwrap_or_else(|e| e.into_inner()).flush();
    }
}

fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_CARD_SPANS").is_some_and(|v| v == "1"))
}

static SPANS_MADE: Mutex<Option<Option<Spans>>> = Mutex::new(None);

thread_local! {
    /// The kind of the title queue whose submission this thread makes now
    /// (`crate::queue::behind`): 0 drawing, 1 parts of several joined, 2
    /// compute, 3 copy.
    static TITLE_KIND: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The submission this thread makes next is of a title queue of `kind`
/// ([`TITLE_KIND`]).
pub(crate) fn title_queue_kind(kind: u32) {
    TITLE_KIND.set(kind);
}

/// What [`title_queue_kind`] was told last.
pub(super) fn title_kind() -> u32 {
    TITLE_KIND.get()
}

impl Host {
    /// The lists that go in front of and behind a submission about to be
    /// sent to the drawing queue, if stamps are asked for.
    pub(super) fn span_lists(&self) -> Option<[ID3D12CommandList; 2]> {
        if !on() {
            return None;
        }
        let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
        let spans = made
            .get_or_insert_with(|| {
                self.make_spans()
                    .inspect_err(|e| tracing::warn!(error = %e, "no stamps around submissions"))
                    .ok()
            })
            .as_mut()?;
        let i = spans.next;
        spans.next = (i + 1) % SPANS;
        // The stamps of the submission that had these lists, that many
        // submissions ago: long done.
        // SAFETY: inside the mapping; written by the card at whole words.
        let (start, end) = unsafe {
            let at = (spans.data as *mut u64).add(2 * i);
            let read = (at.read_volatile(), at.add(1).read_volatile());
            at.write_volatile(0);
            at.add(1).write_volatile(0);
            read
        };
        if let Some(out) = csv() {
            let (qpc, thread) = spans.cpu[i];
            if qpc != 0 && start != 0 && end >= start {
                let (g0, q0, qf, unix0, gf) = spans.calib;
                let to_us = |q: f64| unix0 as f64 + (q - q0 as f64) / qf * 1e6;
                let gpu_us = |t: u64| to_us(q0 as f64 + (t as f64 - g0 as f64) / gf * qf);
                use std::io::Write;
                let mut w = out.lock().unwrap_or_else(|e| e.into_inner());
                let _ = writeln!(
                    w,
                    "{:.1},{:.1},{:.1},{},{}",
                    to_us(qpc as f64),
                    gpu_us(start),
                    gpu_us(end),
                    spans.kinds[i],
                    thread
                );
            }
        }
        if csv().is_some() {
            let mut q = 0i64;
            // SAFETY: plain query of the performance counter.
            unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut q) };
            // SAFETY: plain query of the calling thread's id.
            let t = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            spans.cpu[i] = (q, t);
        }
        let took = spans.sums.add(start, end);
        spans.sums.by_kind[usize::from(spans.kinds[i]).min(3)] += took;
        spans.kinds[i] = TITLE_KIND.get().min(3) as u8;
        Some([spans.lists[2 * i].clone(), spans.lists[2 * i + 1].clone()])
    }

    fn make_spans(&self) -> windows::core::Result<Spans> {
        let device = &self.device;
        // SAFETY: plain object creation; lists of one allocator recorded one
        // after the other.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: 2 * SPANS as u32,
                    NodeMask: 0,
                },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = self.read_back_buffer(16 * SPANS as u64).ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            std::ptr::write_bytes(data.cast::<u8>(), 0, 16 * SPANS);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let mut lists = Vec::with_capacity(2 * SPANS);
            for i in 0..2 * SPANS as u32 {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i);
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i, 1, &back, u64::from(i) * 8);
                list.Close()?;
                lists.push(list.cast()?);
            }
            let (mut g0, mut q0) = (0u64, 0u64);
            self.queue.GetClockCalibration(&mut g0, &mut q0)?;
            let unix0 = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_micros() as i64);
            let mut qf = 0i64;
            windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut qf);
            let gf = self.queue.GetTimestampFrequency()? as f64;
            #[cfg(feature = "diagnostics")]
            tracing::info!(target: "victory::passes", g0, unix0, gf, "GPU span clock");
            Ok(Spans {
                cpu: vec![(0, 0); SPANS],
                calib: (g0, q0 as i64, qf as f64, unix0, gf),
                _allocator: allocator,
                _heap: heap,
                _back: back,
                data: data as usize,
                lists,
                ticks_per_ms: self.queue.GetTimestampFrequency()? as f64 / 1000.0,
                next: 0,
                kinds: vec![0; SPANS],
                sums: Sums::default(),
            })
        }
    }
}

/// The GPU timestamps the title was given since the last frame-rate line:
/// how many, how often a later one was 1 ms or more after the one before
/// (written with another submission), and where the first few lie.
static STAMPED: Mutex<(u64, u64, u64, Vec<usize>)> = Mutex::new((0, 0, 0, Vec::new()));

/// The title's GPU timestamp at `at` was given the value `now` (ticks of 10
/// ns).
pub(crate) fn stamped(at: usize, now: u64) {
    if !on() {
        return;
    }
    let mut s = STAMPED.lock().unwrap_or_else(|e| e.into_inner());
    s.0 += 1;
    s.1 += u64::from(now.saturating_sub(s.2) > 100_000);
    s.2 = now;
    if s.3.len() < 64 && !s.3.contains(&at) {
        s.3.push(at);
        tracing::info!(address = format_args!("{at:#x}"), now, "a GPU timestamp of the title");
    }
}

/// The viewports' sizes seen (each said once): whether the title draws its
/// scene at sizes of its choice.
pub(crate) fn viewport(width: u32, height: u32) {
    if !on() || width < 1024 || height < 576 {
        return;
    }
    static SEEN: Mutex<Vec<(u32, u32)>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 200 && !seen.contains(&(width, height)) {
        seen.push((width, height));
        tracing::info!(width, height, "a viewport of the title");
    }
}

/// For the frame-rate line: what the stamps read since the last one say, per
/// frame (they are of some [`SPANS`] submissions ago).
pub(super) fn line(frames: f64) {
    #[cfg(feature = "diagnostics")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        crate::list::log_named_texture_transitions(frames);
        let merged = crate::indirect::batch::COMBINED_CALLS.swap(0, Relaxed);
        let kept = crate::indirect::batch::KEPT_AFTER_COPY.swap(0, Relaxed);
        tracing::info!(target: "victory::passes", frames, merged, kept, "indirect command consolidation");
    }
    #[cfg(feature = "diagnostics")]
    if crate::indirect::batch::measure_empty() {
        let [empty, executions] = super::BATCH_COUNTS.each_ref().map(|counter| {
            counter.swap(0, std::sync::atomic::Ordering::Relaxed)
        });
        if executions != 0 {
            tracing::info!(target: "victory::passes", frames, empty, executions, "GPU indirect batch work");
        }
    }
    {
        let mut s = STAMPED.lock().unwrap_or_else(|e| e.into_inner());
        if s.0 > 0 {
            tracing::info!(
                "GPU timestamps the title asked for per frame: {:.1}, in {:.1} groups written at one time",
                s.0 as f64 / frames,
                s.1 as f64 / frames
            );
        }
        (s.0, s.1) = (0, 0);
    }
    let mut made = SPANS_MADE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(spans)) = made.as_mut() else {
        return;
    };
    let last = spans.sums.last;
    let s = std::mem::replace(&mut spans.sums, Sums { last, ..Sums::default() });
    let ms = |ticks: u64| ticks as f64 / spans.ticks_per_ms / frames;
    tracing::info!(
        "the card's own stamps per frame: {:.1} submissions, working {:.1} ms (of the title's drawing queue {:.1}, \
         its compute queue {:.1}, its copy queue {:.1}, parts of several joined {:.1}), idle between them {:.1} ms, the longest {:.1} ms",
        s.count as f64 / frames,
        ms(s.busy),
        ms(s.by_kind[0]),
        ms(s.by_kind[2]),
        ms(s.by_kind[3]),
        ms(s.by_kind[1]),
        ms(s.between),
        s.longest as f64 / spans.ticks_per_ms
    );
}

#[cfg(test)]
mod tests {
    use super::Sums;

    #[test]
    fn submissions_add_up_without_counting_anything_twice() {
        let mut s = Sums::default();
        s.add(100, 150);
        s.add(140, 200); // began before the last one ended
        s.add(260, 270);
        assert_eq!((s.count, s.busy, s.between, s.longest, s.last), (3, 110, 60, 50, 270));
        // Never written, or nonsense: nothing.
        s.add(0, 0);
        s.add(300, 290);
        assert_eq!(s.count, 3);
        // Whole inside the last one.
        s.add(265, 268);
        assert_eq!((s.count, s.busy, s.between), (4, 110, 60));
    }
}

/// Prelude stamps (`VICTORY_PRELUDE_STAMPS=1`): a timestamp at the start and
/// at the end of every state prelude (`super::PreludePlan::record_into`). The
/// start is written once the work before it is done (the title list ahead),
/// the end once the prelude's barriers and copies are: the difference is
/// what the prelude adds to the card's time in the flow of the frame.
const PRELUDE_SLOTS: usize = 8192;
const PRELUDE_KINDS: usize = 8;

pub(super) enum AuxiliaryWork {
    BufferUpload = 3,
    Hash = 4,
    Compare = 5,
    BufferReadback = 6,
    ConstantCopy = 7,
}

/// The same direct-queue stamps for host lists outside title recordings.
pub(super) fn auxiliary_stamp(list: &ID3D12GraphicsCommandList, slot: Option<usize>, work: AuxiliaryWork) -> Option<usize> {
    prelude_stamp(list, slot, work as u8)
}

fn prelude_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_PRELUDE_STAMPS").is_some_and(|v| v == "1"))
}

struct PreludeStamps {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    data: usize,
    ticks_per_ms: f64,
    next: usize,
    kinds: Vec<u8>,
    /// By kind (0 barriers only, 1 with uploads, 2 with twin copies):
    /// preludes read and their ticks.
    count: [u64; PRELUDE_KINDS],
    ticks: [u64; PRELUDE_KINDS],
    longest: u64,
}

// SAFETY: free-threaded objects and a mapping only read behind a lock.
unsafe impl Send for PreludeStamps {}

static PRELUDES: Mutex<Option<Option<PreludeStamps>>> = Mutex::new(None);

/// Stamps around a prelude being recorded into `list`: call with `end`
/// false first, then true with the slot it gave. `kind`: as
/// [`PreludeStamps::kinds`].
pub(super) fn prelude_stamp(list: &ID3D12GraphicsCommandList, slot: Option<usize>, kind: u8) -> Option<usize> {
    if !prelude_on() {
        return None;
    }
    let mut made = PRELUDES.lock().unwrap_or_else(|e| e.into_inner());
    let p = made
        .get_or_insert_with(|| {
            let host = super::host()?;
            make_prelude_stamps(host).inspect_err(|e| tracing::warn!(error = %e, "no prelude stamps")).ok()
        })
        .as_mut()?;
    match slot {
        None => {
            let i = p.next;
            p.next = (i + 1) % PRELUDE_SLOTS;
            // That slot's stamps are of preludes long run: read them.
            // SAFETY: inside the mapping; written by the card at whole words.
            let (start, end) = unsafe {
                let at = (p.data as *mut u64).add(2 * i);
                let read = (at.read_volatile(), at.add(1).read_volatile());
                at.write_volatile(0);
                at.add(1).write_volatile(0);
                read
            };
            if start != 0 && end >= start {
                let k = usize::from(p.kinds[i]);
                p.count[k] += 1;
                p.ticks[k] += end - start;
                if k < 3 {
                    p.longest = p.longest.max(end - start);
                }
            }
            p.kinds[i] = kind;
            // SAFETY: an open list; the heap's index is ours.
            unsafe { list.EndQuery(&p.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * i as u32) };
            Some(i)
        }
        Some(i) => {
            // SAFETY: as above; two stamps resolved into their place.
            unsafe {
                list.EndQuery(&p.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * i as u32 + 1);
                list.ResolveQueryData(&p.heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * i as u32, 2, &p.back, 16 * i as u64);
            }
            Some(i)
        }
    }
}

fn make_prelude_stamps(host: &Host) -> windows::core::Result<PreludeStamps> {
    // SAFETY: plain object creation and a fresh mapping.
    unsafe {
        let mut heap: Option<ID3D12QueryHeap> = None;
        host.device.CreateQueryHeap(
            &D3D12_QUERY_HEAP_DESC {
                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                Count: 2 * PRELUDE_SLOTS as u32,
                NodeMask: 0,
            },
            &mut heap,
        )?;
        let heap = heap.ok_or_else(windows::core::Error::empty)?;
        let back = host.read_back_buffer(16 * PRELUDE_SLOTS as u64).ok_or_else(windows::core::Error::empty)?;
        let mut data = std::ptr::null_mut();
        back.Map(0, None, Some(&mut data))?;
        std::ptr::write_bytes(data.cast::<u8>(), 0, 16 * PRELUDE_SLOTS);
        Ok(PreludeStamps {
            heap,
            back,
            data: data as usize,
            ticks_per_ms: host.queue.GetTimestampFrequency()? as f64 / 1000.0,
            next: 0,
            kinds: vec![0; PRELUDE_SLOTS],
            count: [0; PRELUDE_KINDS],
            ticks: [0; PRELUDE_KINDS],
            longest: 0,
        })
    }
}

/// For the frame-rate line: what the prelude stamps read since the last one
/// add up to, per frame.
pub(super) fn prelude_line(frames: f64) {
    if !prelude_on() {
        return;
    }
    let mut made = PRELUDES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(p)) = made.as_mut() else {
        return;
    };
    let ms = |t: u64| t as f64 / p.ticks_per_ms / frames;
    let n = |c: u64| c as f64 / frames;
    tracing::info!(
        "preludes on the card per frame (VICTORY_PRELUDE_STAMPS): {:.2} ms in {:.1}; barriers only {:.2} ms in {:.1}, with uploads {:.2} ms in {:.1}, with twin copies {:.2} ms in {:.1}; the longest {:.3} ms",
        ms(p.ticks[..3].iter().sum()),
        n(p.count[..3].iter().sum()),
        ms(p.ticks[0]),
        n(p.count[0]),
        ms(p.ticks[1]),
        n(p.count[1]),
        ms(p.ticks[2]),
        n(p.count[2]),
        p.longest as f64 / p.ticks_per_ms
    );
    tracing::info!(target: "victory::passes", frames,
        buffer_upload_ms = ms(p.ticks[3]), hash_ms = ms(p.ticks[4]), compare_ms = ms(p.ticks[5]),
        buffer_readback_ms = ms(p.ticks[6]), constant_copy_ms = ms(p.ticks[7]),
        "auxiliary GPU commands per frame");
    p.count = [0; PRELUDE_KINDS];
    p.ticks = [0; PRELUDE_KINDS];
    p.longest = 0;
}
