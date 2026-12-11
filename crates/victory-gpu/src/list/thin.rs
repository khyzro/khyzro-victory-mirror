//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, Weak, mpsc};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

mod cull_order;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 384;

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    geometry: Vec<(usize, Arc<crate::bvh_geometry::Capture>)>,
    cost: u64,
    closed: bool,
    submitted: bool,
    cull_bound: bool,
    has_cull: bool,
    // Topology, stencil reference and depth bounds are literal values.
    fixed: [Option<[u64; 2]>; 3],
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
            for later in recording.later_parts() {
                later.abandoned.store(true, Release);
            }
            cull_order::cancel(&recording);
        }
        self.words.clear();
        self.geometry.clear();
        self.cost = 0;
        self.fixed = [None; 3];
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        let mut recording = Recording::new(kind);
        recording.order_began = cull_order::begin();
        self.cull_bound = recording.order_began != 0 && cull_order::culls(pipeline);
        self.has_cull = false;
        self.recording = Some(Arc::new(recording));
        self.closed = false;
        self.submitted = false;
        self.put(RESET, &[pipeline as u64]);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        self.put_geometry(op, args, None);
    }

    #[inline]
    fn put_geometry(&mut self, op: u64, args: &[u64], geometry: Option<Arc<crate::bvh_geometry::Capture>>) {
        let Some(recording) = &self.recording else { return };
        if self.closed {
            return;
        }
        if (op == Plain::DISPATCH as u64 || op == Plain::DISPATCH_X as u64)
            && super::empty_dispatch([args[0] as u32, args[1] as u32, args[2] as u32])
        {
            return;
        }
        // These setters have no descriptor lifetime or resource work.
        // Keep the last value across draws, but reset it with the title list.
        let fixed = match op {
            n if n == Plain::TOPOLOGY as u64 => Some(0),
            n if n == Plain::STENCIL_REF as u64 => Some(1),
            n if n == Plain::DEPTH_BOUNDS as u64 => Some(2),
            _ => None,
        };
        if let Some(index) = fixed {
            let value = [args[0], args.get(1).copied().unwrap_or(0)];
            if self.fixed[index] == Some(value) {
                #[cfg(feature = "diagnostics")]
                super::FIXED_REPEATS.fetch_add(1, Relaxed);
                return;
            }
            self.fixed[index] = Some(value);
        }
        if op == Plain::SET_PIPELINE as u64 && recording.order_began != 0 {
            self.cull_bound = args.first().is_some_and(|&pipeline| cull_order::culls(pipeline as This));
        } else if self.cull_bound && [
            Plain::DISPATCH as u64,
            Plain::DISPATCH_X as u64,
            Plain::DISPATCH_MESH as u64,
            Plain::DISPATCH_MESH_X as u64,
            Plain::EXECUTE_INDIRECT as u64,
        ].contains(&op) {
            if !self.has_cull {
                recording.producer_hint.store(true, std::sync::atomic::Ordering::Release);
            }
            if !self.has_cull && cull_order::producer_first() {
                // (`VICTORY_THIN_PRODUCER_FIRST`: translated ahead of the rest from its first
                // culling dispatch on, not only once a later recording parks behind it.)
                recording.cull_preferred.store(true, std::sync::atomic::Ordering::Release);
            }
            self.has_cull = true;
        }
        if let Some(geometry) = geometry {
            self.geometry.push((self.words.len(), geometry));
        }
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        self.cost += command_cost(op);
        if self.words.len() >= CHUNK && op != CLOSE {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        let at = self.words.len();
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        self.cost += command_cost(op);
        if self.words.len() >= CHUNK {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(CHUNK + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        let geometry = std::mem::take(&mut self.geometry);
        let cost = std::mem::take(&mut self.cost);
        CHUNKS.fetch_add(1, Relaxed);
        let seq = recording.handed.fetch_add(1, Relaxed);
        if crate::live::THIN_SPLIT_CHECK.get() || (recording.kind == 0 && crate::live::THIN_SPLIT.get()) {
            ahead_hand(recording, seq, &words);
        }
        // (Once the recording is split, what follows goes to the second
        // thread's part: `Recording::split`.)
        // (A part gets a later one under its own lock, once: seen without
        // one under that lock, it is the last.)
        let mut target = recording.clone();
        #[cfg(all(windows, feature = "diagnostics"))]
        let feed_since;
        let schedule = loop {
            let next = {
                let mut inner = held(&target.inner);
                match inner.child.clone() {
                    Some(child) => child,
                    None => {
                        inner.chunks.push_back(CommandChunk { words, geometry, cost });
                        inner.queued_cost += cost;
                        #[cfg(all(windows, feature = "diagnostics"))]
                        {
                            feed_since = std::mem::take(&mut inner.producer_feed_since);
                        }
                        // Native q2 needs the complete recording to rule out
                        // graphics commands before taking a COMPUTE list.
                        let ready = self.closed || !native_q2_recording(recording.kind) || recording.force_direct.load(Relaxed);
                        break ready && !std::mem::replace(&mut inner.scheduled, true);
                    }
                }
            };
            target = next;
        };
        #[cfg(all(windows, feature = "diagnostics"))]
        if feed_since != 0 && let Some(trace) = long_ops::ProducerTrace::of(&target) {
            trace.since("awaiting title chunk", feed_since);
        }
        if schedule {
            schedule_recording(target);
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        // Fast path for empty command lists (e.g. hundreds of boot-time pool
        // lists created and immediately closed with zero recorded commands):
        // mark done without allocating a 1+ MB D3D12 `HostList`/CommandAllocator.
        if let Some(recording) = &self.recording
            && self.words.len() == 2
            && (self.words[0] & 0xffff) == RESET
        {
            let mut inner = held(&recording.inner);
            if inner.back == 0 && inner.chunks.is_empty() && !inner.scheduled {
                inner.closed = true;
                recording.done.store(true, Release);
                recording.moved.notify_all();
                drop(inner);
                self.words.clear();
                self.cost = 0;
                self.closed = true;
                return;
            }
        }
        if let Some(recording) = &self.recording {
            recording.title_closed.store(micros_now(), Relaxed);
        }
        if self.has_cull && let Some(recording) = &self.recording {
            cull_order::close(recording);
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
        #[cfg(all(windows, feature = "diagnostics"))]
        if let Some(recording) = &self.recording
            && let Some(trace) = long_ops::ProducerTrace::of(recording)
        {
            trace.since("title close to final handoff", recording.title_closed.load(Relaxed));
        }
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());

/// State only used by the worker following this recording.
#[derive(Default)]
struct AheadCursor {
    next: u64,
    shadow: crate::draw::checkpoint::TitleShadow,
}

/// Piece boundaries the translating thread can use while the worker follows more words.
#[derive(Default)]
struct Ahead {
    marks: VecDeque<(u64, [u64; crate::draw::checkpoint::PARTS])>,
    /// The same, whole, where pieces not taken yet begin (`VICTORY_THIN_SPLIT`):
    /// where a second thread can begin.
    snaps: VecDeque<(u64, crate::draw::checkpoint::TitleShadow)>,
}

struct AheadJob {
    recording: Weak<Recording>,
    seq: u64,
    words: Vec<u64>,
}

/// Each recording stays with one worker so pieces are followed in order.
static AHEAD: LazyLock<Vec<mpsc::SyncSender<AheadJob>>> = LazyLock::new(|| {
    const PENDING_PIECES: usize = 256;
    let count = victory_core::env::var("VICTORY_THIN_FOLLOW_THREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4usize)
        .clamp(1, 32);
    let mut senders = Vec::with_capacity(count);
    for i in 0..count {
        let (send, receive) = mpsc::sync_channel(PENDING_PIECES);
        match std::thread::Builder::new()
            .name(format!("victory-ahead-{i}"))
            .spawn(move || ahead_worker(receive))
        {
            Ok(_) => senders.push(send),
            Err(error) => tracing::warn!(%error, "a thread reading lists ahead was not made"),
        }
    }
    tracing::info!(threads = senders.len(), "list words followed ahead for splits (VICTORY_THIN_SPLIT)");
    senders
});

fn ahead_hand(recording: &Arc<Recording>, seq: u64, words: &[u64]) {
    if recording.ahead_failed.load(Acquire) || AHEAD.is_empty() {
        return;
    }
    static NEXT_WORKER: AtomicUsize = AtomicUsize::new(0);
    let worker = *recording.ahead_worker.get_or_init(|| NEXT_WORKER.fetch_add(1, Relaxed) % AHEAD.len());
    post_ahead(&AHEAD[worker], recording, seq, words);
}

fn post_ahead(queue: &mpsc::SyncSender<AheadJob>, recording: &Arc<Recording>, seq: u64, words: &[u64]) {
    let job = AheadJob { recording: Arc::downgrade(recording), seq, words: words.to_vec() };
    if queue.try_send(job).is_err() {
        // A missing piece invalidates any later split points for this recording.
        recording.ahead_failed.store(true, Release);
    }
}

fn ahead_worker(queue: mpsc::Receiver<AheadJob>) {
    while let Ok(job) = queue.recv() {
        let Some(recording) = job.recording.upgrade() else { continue };
        if recording.done() || recording.abandoned.load(Acquire) {
            continue;
        }
        let check = crate::live::THIN_SPLIT_CHECK.get();
        let split = crate::live::THIN_SPLIT.get();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            recording.follow_piece(job.seq, &job.words, check, split);
        })).is_err() {
            recording.ahead_failed.store(true, Release);
            tracing::warn!("a thread reading a list ahead panicked");
        }
    }
}

impl Recording {
    fn follow_piece(&self, seq: u64, words: &[u64], check: bool, split: bool) {
        if self.ahead_failed.load(Acquire) {
            return;
        }
        let mut cursor = held(&self.ahead_cursor);
        if seq != cursor.next {
            self.ahead_failed.store(true, Release);
            return;
        }
        let taken = self.taken.load(Relaxed);
        let snapshot = (split && self.kind == 0 && seq > taken).then(|| cursor.shadow.clone());
        if snapshot.is_some() || (check && seq != 0) {
            let mut ahead = held(&self.ahead);
            if check && seq != 0 && ahead.marks.len() < 4096 {
                ahead.marks.push_back((seq, cursor.shadow.digest()));
            }
            if let Some(shadow) = snapshot {
                while ahead.snaps.front().is_some_and(|s| s.0 < taken) || ahead.snaps.len() >= 256 {
                    ahead.snaps.pop_front();
                }
                ahead.snaps.push_back((seq, shadow));
            }
        }
        follow_words(words, &mut cursor.shadow);
        cursor.next += 1;
    }

    #[cfg(windows)]
    fn split_point(&self, seq: u64, inner: &Inner, current: u64, target: u64) -> Option<(u64, crate::draw::checkpoint::TitleShadow)> {
        let ahead = self.ahead.try_lock().ok()?;
        if self.ahead_failed.load(Acquire) {
            return None;
        }
        let mut snapshots = ahead.snaps.iter().skip_while(|(at, _)| *at <= seq + 1).peekable();
        let index = weighted_cut(inner.chunks.iter().map(|chunk| chunk.cost), current, inner.queued_cost, target, |from| {
            let seq = seq + 1 + from as u64;
            while snapshots.peek().is_some_and(|(at, _)| *at < seq) {
                snapshots.next();
            }
            snapshots.peek().is_some_and(|(at, _)| *at == seq)
        })?;
        let at = seq + 1 + index as u64;
        ahead.snaps.iter().find(|(seq, _)| *seq == at).map(|(_, shadow)| (at, shadow.clone()))
    }
}

/// What words of a stream set that [`crate::draw::State`] keeps of the
/// title's calls, followed into `shadow` as [`translate`] reads them
/// (`VICTORY_THIN_SPLIT_CHECK`).
#[cfg(windows)]
fn follow_words(stream: &[u64], shadow: &mut crate::draw::checkpoint::TitleShadow) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;
    fn items<T>(w: &[u64], from: usize, count: usize) -> &[T] {
        let p: *const T = at(w, from, count);
        if p.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the stream holds them, as `translate` reads them.
        unsafe { std::slice::from_raw_parts(p, count) }
    }
    let mut i = 0;
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let Some(w) = stream.get(i + 1..i + 1 + len) else { return };
        i += 1 + len;
        let word = |k: usize| w.get(k).copied().unwrap_or(0);
        let n = word(0) as usize;
        match op {
            RESET => shadow.reset(word(0)),
            n2 if n2 == Plain::SET_PIPELINE as u64 => shadow.set_pipeline(word(0)),
            n2 if n2 == Plain::SAMPLE_MASK as u64 => {
                if super::sample_mask_on() {
                    shadow.set_sample_mask(word(0));
                }
            }
            n2 if n2 == Plain::TOPOLOGY as u64 => shadow.set_topology(word(0) as u32),
            n2 if n2 == Plain::STENCIL_REF as u64 => shadow.set_stencil_ref(word(0) as u32),
            n2 if n2 == Plain::DEPTH_BOUNDS as u64 => shadow.set_depth_bounds(Word::unword(word(0)), Word::unword(word(1))),
            n2 if n2 == Plain::GRAPHICS_TABLE as u64 => shadow.set_table(false, word(0) as u32, word(1)),
            n2 if n2 == Plain::COMPUTE_TABLE as u64 => shadow.set_table(true, word(0) as u32, word(1)),
            n2 if n2 == Plain::GRAPHICS_VIEW as u64 => shadow.set_view(false, word(0) as u32, word(1)),
            n2 if n2 == Plain::COMPUTE_VIEW as u64 => shadow.set_view(true, word(0) as u32, word(1)),
            n2 if n2 == Plain::GRAPHICS_CONSTANT as u64 => shadow.set_constants(false, word(0) as u32, &[word(1) as u32], word(2) as u32),
            n2 if n2 == Plain::COMPUTE_CONSTANT as u64 => shadow.set_constants(true, word(0) as u32, &[word(1) as u32], word(2) as u32),
            VIEWPORTS => shadow.set_viewports(items::<D3D12_VIEWPORT>(w, 1, n)),
            SCISSORS => shadow.set_scissors(items::<RECT>(w, 1, n)),
            BLEND_FACTOR => shadow.set_blend_factor(items::<[f32; 4]>(w, 1, n).first()),
            HEAPS => shadow.set_heaps(items::<u64>(w, 1, n)),
            COMPUTE_CONSTANTS => shadow.set_constants(true, w[0] as u32, items::<u32>(w, 2, w[1] as usize), (w[0] >> 32) as u32),
            GRAPHICS_CONSTANTS => shadow.set_constants(false, w[0] as u32, items::<u32>(w, 2, w[1] as usize), (w[0] >> 32) as u32),
            INDEX_BUFFER => shadow.set_index_buffer(items::<crate::draw::IndexView>(w, 1, n).first()),
            VERTEX_BUFFERS => {
                let (start, count) = (w[0] as u32, (w[0] >> 32) as u32);
                if w[1] != 0 {
                    shadow.set_vertex_buffers(start, Some(items::<crate::draw::VertexView>(w, 2, count as usize)), count);
                } else {
                    shadow.set_vertex_buffers(start, None, count);
                }
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                shadow.set_targets(&handles[..n.min(8)], depth);
            }
            _ => {}
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Priority {
    Recording,
    Submitted,
    CullProducer,
}

struct Scheduled {
    recording: Arc<Recording>,
    priority: Priority,
}

struct WaitingLists {
    incoming: mpsc::Receiver<Scheduled>,
    ready: VecDeque<Arc<Recording>>,
    urgent: VecDeque<Arc<Recording>>,
}

struct TranslationQueue {
    sender: mpsc::Sender<Scheduled>,
    waiting: Mutex<WaitingLists>,
    changed: AtomicU32,
    urgent_count: AtomicUsize,
    idle_workers: AtomicUsize,
}

impl TranslationQueue {
    fn new() -> Self {
        let (sender, incoming) = mpsc::channel();
        Self {
            sender,
            waiting: Mutex::new(WaitingLists {
                incoming,
                ready: VecDeque::new(),
                urgent: VecDeque::new(),
            }),
            changed: AtomicU32::new(0),
            urgent_count: AtomicUsize::new(0),
            idle_workers: AtomicUsize::new(0),
        }
    }

    /// A recording thread can post work while a worker holds the queue lock.
    fn post(&self, recording: Arc<Recording>, priority: Priority) {
        if priority != Priority::Recording {
            self.urgent_count.fetch_add(1, Relaxed);
        }
        // The receiver lives with the sender in this queue.
        self.sender.send(Scheduled { recording, priority }).expect("translation queue receiver");
        self.wake(false);
    }

    fn waiting_lists(&self) -> std::sync::MutexGuard<'_, WaitingLists> {
        let mut lists = held(&self.waiting);
        while let Ok(Scheduled { recording, priority }) = lists.incoming.try_recv() {
            match priority {
                Priority::CullProducer => lists.urgent.push_front(recording),
                Priority::Submitted => lists.urgent.push_back(recording),
                Priority::Recording if urgent_on() && recording.submitted_at.load(Relaxed) != 0 => {
                    // Submission can happen after the recording was posted.
                    self.urgent_count.fetch_add(1, Relaxed);
                    lists.urgent.push_back(recording);
                }
                Priority::Recording => lists.ready.push_back(recording),
            }
        }
        lists
    }

    fn take_urgent(&self, lists: &mut WaitingLists) -> Option<Arc<Recording>> {
        let recording = lists.urgent.pop_front()?;
        self.urgent_count.fetch_sub(1, Relaxed);
        Some(recording)
    }

    fn prefer_cull(&self, lists: &mut WaitingLists, recording: &Arc<Recording>, reorder_urgent: bool) {
        let is_recording = |queued: &Arc<Recording>| Arc::ptr_eq(queued, recording);
        if reorder_urgent && let Some(at) = lists.urgent.iter().position(is_recording) {
            if at > 0 && let Some(recording) = lists.urgent.remove(at) {
                lists.urgent.push_front(recording);
            }
        } else if let Some(at) = lists.ready.iter().position(is_recording)
            && let Some(recording) = lists.ready.remove(at)
        {
            lists.urgent.push_front(recording);
            self.urgent_count.fetch_add(1, Relaxed);
        }
    }

    // Workers read the generation before checking for work. A post between
    // that check and the wait changes the value and prevents the wait.
    fn wait_for_change(&self, observed: u32, track_idle: bool) -> bool {
        use windows_sys::Win32::System::Threading::WaitOnAddress;
        if track_idle {
            self.idle_workers.fetch_add(1, Relaxed);
        }
        // SAFETY: both pointers address aligned 32-bit values valid for the call.
        let changed = unsafe {
            WaitOnAddress(
                self.changed.as_ptr().cast(),
                std::ptr::addr_of!(observed).cast(),
                size_of::<u32>(),
                IDLE_MS,
            ) != 0
        };
        if track_idle {
            self.idle_workers.fetch_sub(1, Relaxed);
        }
        changed
    }

    fn wake(&self, all: bool) {
        use windows_sys::Win32::System::Threading::{WakeByAddressAll, WakeByAddressSingle};
        self.changed.fetch_add(1, Release);
        // SAFETY: this atomic is the address workers wait on and lives as long as the queue.
        unsafe {
            if all {
                WakeByAddressAll(self.changed.as_ptr().cast());
            } else {
                WakeByAddressSingle(self.changed.as_ptr().cast());
            }
        }
    }
}

static TRANSLATIONS: LazyLock<TranslationQueue> = LazyLock::new(TranslationQueue::new);

fn urgent_on() -> bool {
    crate::toggled!("VICTORY_THIN_URGENT")
}

/// The submitting thread may help with urgent work while waiting for a list.
fn try_pop_urgent() -> Option<Arc<Recording>> {
    if TRANSLATIONS.urgent_count.load(Relaxed) == 0 {
        return None;
    }
    let mut lists = TRANSLATIONS.waiting_lists();
    TRANSLATIONS.take_urgent(&mut lists)
}

/// The title submitted this recording. Promote it ahead of open lists.
fn hurry(recording: &Arc<Recording>) {
    if !urgent_on() {
        return;
    }
    let mut lists = TRANSLATIONS.waiting_lists();
    if let Some(at) = lists.ready.iter().position(|r| Arc::ptr_eq(r, recording))
        && let Some(r) = lists.ready.remove(at)
    {
        lists.urgent.push_back(r);
        TRANSLATIONS.urgent_count.fetch_add(1, Relaxed);
        HURRIED.fetch_add(1, Relaxed);
    }
}

fn schedule_recording(recording: Arc<Recording>) {
    recording.queued_at.store(micros_now(), Relaxed);
    let priority = if cull_order::preferred(&recording) {
        Priority::CullProducer
    } else if urgent_on() && recording.submitted_at.load(Relaxed) != 0 {
        Priority::Submitted
    } else {
        Priority::Recording
    };
    TRANSLATIONS.post(recording, priority);
}

fn hurry_cull(recording: &Arc<Recording>) {
    static REORDER_URGENT: OnceLock<bool> = OnceLock::new();
    let reorder_urgent = *REORDER_URGENT.get_or_init(|| crate::switch::on("VICTORY_THIN_CULL_URGENT_FRONT"));
    let later = recording.later_parts();
    let mut lists = TRANSLATIONS.waiting_lists();
    for part in later.iter().rev().chain(std::iter::once(recording)) {
        TRANSLATIONS.prefer_cull(&mut lists, part, reorder_urgent);
    }
    drop(lists);
    TRANSLATIONS.wake(true);
}

fn resume_ordered(recordings: impl DoubleEndedIterator<Item = Arc<Recording>>) {
    let mut lists = TRANSLATIONS.waiting_lists();
    let now = micros_now();
    for recording in recordings.rev() {
        recording.queued_at.store(now, Relaxed);
        // A parked recording is always a root.
        if recording.cull_preferred.load(Acquire) || (urgent_on() && recording.submitted_at.load(Relaxed) != 0) {
            lists.urgent.push_front(recording);
            TRANSLATIONS.urgent_count.fetch_add(1, Relaxed);
        } else {
            lists.ready.push_front(recording);
        }
    }
    drop(lists);
    TRANSLATIONS.wake(true);
}

/// Recordings moved ahead since the last line ([`hurry`]).
static HURRIED: AtomicU64 = AtomicU64::new(0);

std::thread_local! {
    /// This thread translates lists (one of [`start`]'s).
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Its number from 1 among them ([`lane`]); 0 on every other thread.
    static LANE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// This thread's number among those that translate lists, from 1; 0 for any
/// other thread.
#[inline]
pub(crate) fn lane() -> usize {
    LANE.get()
}

/// What a translating thread spends its time on besides translating, for the
/// line ([`timed`]): making a texture's host copy, making a buffer's (or a
/// window's), taking staging for an upload, waiting for new memory to be
/// mapped (inside the others), waiting for the buffer maps' locks; and the
/// locks it waited for ([`locked`]): a shard of a heap's queue of textures
/// picked by index, a slot's (`Made`), the map of placed textures, the
/// runtime's changes of mapping (a texture copied back); and read-back
/// buffers made by the driver (it waits for the card's paging there).
#[derive(Clone, Copy)]
pub(crate) enum Cost {
    Texture,
    Buffer,
    Staging,
    Mapped,
    Lock,
    TextureQueue,
    Slot,
    Placed,
    Mapping,
    ReadBack,
    Windows,
}

/// Per [`Cost`]: since the last line, times and microseconds, and the
/// longest.
static COSTS: [[AtomicU64; 3]; 11] = [const { [const { AtomicU64::new(0) }; 3] }; 11];

/// `m` locked, the wait timed as `cost` on a translating thread when it is
/// taken by another ([`timed`]; nothing is timed when it is free).
#[inline]
pub(crate) fn locked<T>(m: &Mutex<T>, cost: Cost) -> std::sync::MutexGuard<'_, T> {
    match m.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let _wait = timed(cost);
            held(m)
        }
    }
}

/// Times the scope it lives in, on a translating thread only.
pub(crate) struct Timed(Option<(Cost, std::time::Instant)>);

impl Drop for Timed {
    fn drop(&mut self) {
        if let Some((cost, since)) = self.0 {
            let us = since.elapsed().as_micros() as u64;
            let c = &COSTS[cost as usize];
            c[0].fetch_add(1, Relaxed);
            c[1].fetch_add(us, Relaxed);
            c[2].fetch_max(us, Relaxed);
            if matches!(cost, Cost::Lock | Cost::TextureQueue | Cost::Slot | Cost::Placed | Cost::Mapping | Cost::Windows) {
                WAITED.set(WAITED.get() + us);
            }
        }
    }
}

std::thread_local! {
    /// Microseconds this translating thread waited for the locks [`Timed`]
    /// times, since it began: what of a list's time went to them
    /// ([`LONGEST`]).
    static WAITED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// [`Timed`] for `cost`.
#[inline]
pub(crate) fn timed(cost: Cost) -> Timed {
    Timed(TRANSLATOR.get().then(|| (cost, std::time::Instant::now())))
}

/// Whether this thread translates lists.
#[inline]
pub(crate) fn translating() -> bool {
    TRANSLATOR.get()
}

/// Tests: this thread is taken for one that translates lists.
#[cfg(test)]
pub(crate) fn translate_here(on: bool) {
    TRANSLATOR.set(on);
}

/// The costs' part of the line, per frame.
fn costs_line(frames: f64) -> String {
    const NAMES: [&str; 11] = [
        "textures made",
        "buffers made",
        "staging",
        "mapped waits (inside those)",
        "title buffers map lock waits (shadow BUFFERS)",
        "texture queue lock waits",
        "slot lock waits",
        "placed textures lock waits",
        "mapping lock waits",
        "read-back buffers made",
        "windows map lock waits (shadow LOOSE)",
    ];
    let mut out = String::new();
    for (name, c) in NAMES.iter().zip(&COSTS) {
        let (n, us, most) = (c[0].swap(0, Relaxed), c[1].swap(0, Relaxed), c[2].swap(0, Relaxed));
        if !out.is_empty() {
            out.push_str(", ");
        }
        out.push_str(&format!(
            "{name} {:.1} in {:.2} ms (longest {:.1} ms)",
            n as f64 / frames,
            us as f64 / 1000.0 / frames,
            most as f64 / 1000.0
        ));
    }
    out
}
/// Milliseconds a translating thread waits before releasing its cached resources.
const IDLE_MS: u32 = 250;
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// Since the last line: recordings the title submitted before they were
/// translated, the microseconds they were late in all, the most of one: what
/// the submitting thread can have stood waiting for us (the card's line
/// counts it as the title not having submitted).
static LATE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the overlay: [`STATS`] and [`LATE`] as they stand (the line takes
/// them every second); `None` when the line is not made.
pub(crate) fn peek() -> Option<([u64; 4], [u64; 3])> {
    (wanted() && on()).then(|| (STATS.each_ref().map(|s| s.load(Relaxed)), LATE.each_ref().map(|s| s.load(Relaxed))))
}

/// Resets the per-second [`STATS`] and [`LATE`] counters when the verbose
/// stats log line is skipped (release builds) so the overlay shows the last
/// second rather than a cumulative lifetime total and frozen startup spike.
pub(crate) fn reset_line() {
    if !wanted() || !on() {
        return;
    }
    for s in &STATS {
        s.swap(0, Relaxed);
    }
    for l in &LATE {
        l.swap(0, Relaxed);
    }
}
/// The clock of [`Recording::submitted_at`].
static EPOCH: std::sync::LazyLock<std::time::Instant> = std::sync::LazyLock::new(std::time::Instant::now);

/// `VICTORY_THIN_CSV=<file>`: one line per recording translated to its end (unix µs: made,
/// closed by the title, submitted, first translated, finished; then µs translating, calls,
/// pieces, most pieces queued behind its thread, pieces taken that deep, kind, whether a later
/// part of a split one, which part).
fn thin_csv() -> Option<&'static Mutex<(std::io::BufWriter<std::fs::File>, f64)>> {
    static OUT: OnceLock<Option<Mutex<(std::io::BufWriter<std::fs::File>, f64)>>> = OnceLock::new();
    OUT.get_or_init(|| {
        let path = victory_core::env::var_os("VICTORY_THIN_CSV")?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(path).ok()?);
        use std::io::Write;
        let _ = writeln!(f, "made_us,closed_us,submitted_us,began_us,finished_us,busy_us,calls,pieces,backlog,deep,kind,is_part,part,queued_us,parked,producer,parked_at_us,waited_us,recording,recording_birth,parent_recording,parent_birth,translated_cost");
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_micros() as f64);
        Some(Mutex::new((f, unix - micros_now() as f64)))
    })
    .as_ref()
}

/// Writes out the recordings' file (each frame line).
pub(crate) fn flush_thin_csv() {
    #[cfg(all(windows, feature = "diagnostics"))]
    long_ops::flush();
    if let Some(out) = thin_csv() {
        use std::io::Write;
        let _ = held(out).0.flush();
    }
}

fn micros_now() -> u64 {
    (EPOCH.elapsed().as_micros() as u64).max(1)
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    /// An external API needs the open list before its remaining commands
    /// are known. It must retain a DIRECT recording.
    force_direct: AtomicBool,
    /// Stamped at the start of a root recording only.
    order_began: u64,
    cull_close: AtomicU64,
    cull_preferred: AtomicBool,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// When the title submitted it ([`micros_now`]; 0: not yet).
    submitted_at: AtomicU64,
    /// When it last went among the recordings waiting for a thread
    /// ([`micros_now`]; 0: never), for [`QUEUED`].
    queued_at: AtomicU64,
    /// Microseconds its translation took so far, calls translated, and when
    /// its first words began to be translated (0: not yet): [`LONGEST`].
    busy: AtomicU64,
    calls: AtomicU64,
    translated_cost: AtomicU64,
    began: AtomicU64,
    /// Of that: draws, dispatches and indirect executions translated, and
    /// microseconds its threads waited for locks meanwhile ([`WAITED`]).
    work: AtomicU64,
    waited: AtomicU64,
    /// Pieces handed over, pieces taken to translate (in order, so a piece
    /// numbered below `taken` is translated or being translated).
    handed: AtomicU64,
    taken: AtomicU64,
    /// Pieces queued behind its thread when it took one: the most; the first
    /// piece taken with [`DEEP`] or more behind it (`u64::MAX`: none), and
    /// pieces taken so (where a second thread could have begun).
    backlog: AtomicU64,
    deep_from: AtomicU64,
    deep: AtomicU64,
    /// Its words read ahead of its translation ([`ahead_hand`]).
    ahead_cursor: Mutex<AheadCursor>,
    ahead: Mutex<Ahead>,
    ahead_worker: OnceLock<usize>,
    ahead_failed: AtomicBool,
    /// Of the later part of a split recording: the recording it is part of
    /// ([`Recording::split`]); the records its targets were given at its
    /// start (its state points into them).
    parent: OnceLock<Weak<Recording>>,
    records: Mutex<Box<[u64]>>,
    /// Of a split recording: parts not translated to their end yet.
    segments_left: AtomicU32,
    /// Of a later part: the number its first piece has in the whole
    /// recording, and which part it is (1: the first later one).
    base: AtomicU64,
    part: AtomicU32,
    /// Claimed once by an R2 `SubmissionPrep` (prevents background inspection
    /// if the same recording is ever submitted twice without reset).
    prep_claimed: AtomicBool,
    /// `VICTORY_THIN_CSV`: when it was made and when the title closed it ([`micros_now`]).
    created: AtomicU64,
    title_closed: AtomicU64,
    /// `VICTORY_THIN_CSV`: when it was parked behind a culling producer (0: never).
    pub(super) parked_at: AtomicU64,
    /// `VICTORY_THIN_CSV`: closed as a culling producer ([`cull_order::close`]).
    pub(super) was_producer: AtomicBool,
    /// It made a culling dispatch while recorded (known before its close).
    pub(super) producer_hint: AtomicBool,
}

/// Since the last line, of the recordings translated to their end: the one
/// that took longest to translate (microseconds on its threads, its calls,
/// microseconds from its first words translated to its end), and how many
/// took over [`LONG_LIST_US`]. A recording is translated by one thread at a
/// time, in order: such a list is what the submitting thread waits for
/// while the other threads have nothing to do.
static LONGEST: Mutex<Longest> = Mutex::new(Longest { busy: 0, calls: 0, span: 0, work: 0, waited: 0, kind: 0, pieces: 0, backlog: 0, deep_from: 0, deep: 0 });

/// What [`LONGEST`] keeps of a recording: microseconds translating, calls,
/// microseconds from its first words to its end, draws and dispatches,
/// microseconds waited for locks, and the kind of list (0 direct, 2 compute,
/// 3 copy).
#[derive(Clone, Copy, Default)]
struct Longest {
    busy: u64,
    calls: u64,
    span: u64,
    work: u64,
    waited: u64,
    kind: u32,
    /// Its pieces, the most queued behind its thread, the first taken with
    /// [`DEEP`] or more behind it, pieces taken so.
    pieces: u64,
    backlog: u64,
    deep_from: u64,
    deep: u64,
}
static LONG_LISTS: AtomicU64 = AtomicU64::new(0);
/// Pieces queued behind a translating thread from which a second could take
/// the rest ([`Recording::deep`]).
const DEEP: u64 = 4;
/// Pieces queued behind a translating thread from which a second takes
/// some (`VICTORY_THIN_SPLIT`).
const SPLIT_MIN_DEFAULT: u64 = 8;
const SPLIT_UNIT_COST: u64 = 128;

struct CommandChunk {
    words: Vec<u64>,
    // Command offsets survive recording splits because a whole chunk moves.
    geometry: Vec<(usize, Arc<crate::bvh_geometry::Capture>)>,
    cost: u64,
}

#[inline]
fn command_cost(op: u64) -> u64 {
    match op {
        op if op == Plain::EXECUTE_INDIRECT as u64 => 24,
        op if op == Plain::DRAW as u64 || op == Plain::DRAW_INDEXED as u64
            || op == Plain::DISPATCH as u64 || op == Plain::DISPATCH_X as u64
            || op == Plain::DISPATCH_MESH as u64 || op == Plain::DISPATCH_MESH_X as u64 => 12,
        op if op == Plain::GRAPHICS_TABLE as u64 || op == Plain::COMPUTE_TABLE as u64 => 4,
        _ => 1,
    }
}

/// Select a checkpoint separating two useful pieces of translation work.
fn weighted_cut(
    costs: impl Iterator<Item = u64>,
    current: u64,
    queued: u64,
    target: u64,
    mut has_checkpoint: impl FnMut(usize) -> bool,
) -> Option<usize> {
    let total = current + queued;
    let mut before = current;
    let mut best = None;
    for (index, cost) in costs.enumerate() {
        if index != 0 && before >= SPLIT_UNIT_COST && total - before >= SPLIT_UNIT_COST && has_checkpoint(index) {
            let distance = before.abs_diff(target);
            if best.is_none_or(|(_, old)| distance < old) {
                best = Some((index, distance));
            }
        }
        before += cost;
    }
    best.map(|(index, _)| index)
}
/// [`SPLIT_MIN_DEFAULT`] unless `VICTORY_THIN_SPLIT_MIN` (2..=64) says otherwise.
fn split_min() -> u64 {
    static MIN: OnceLock<u64> = OnceLock::new();
    *MIN.get_or_init(|| {
        victory_core::env::var("VICTORY_THIN_SPLIT_MIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(SPLIT_MIN_DEFAULT).clamp(2, 64)
    })
}
/// Since the last line: recordings split, pieces moved to second threads,
/// second parts begun with a state not the title's, splits not made for
/// want of where to begin.
static SPLITS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// The most parts a recording is split into (`VICTORY_THIN_SPLIT_PARTS`,
/// 4; each later part can be split again while it has [`split_min`]
/// pieces behind its thread).
fn split_parts() -> u32 {
    static PARTS: OnceLock<u32> = OnceLock::new();
    *PARTS.get_or_init(|| victory_core::env::var("VICTORY_THIN_SPLIT_PARTS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(4u32).clamp(2, 16))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CullTailSplit {
    Early,
    Closed,
    Adaptive,
}

/// Chunks handed over after an early split all go to its last part.
/// Reserve that split until close, or use it while open when work can finish sooner.
fn cull_tail_split() -> CullTailSplit {
    static MODE: OnceLock<CullTailSplit> = OnceLock::new();
    *MODE.get_or_init(|| match victory_core::env::var_os("VICTORY_THIN_TAIL_SPLIT") {
        None => CullTailSplit::Closed,
        Some(value) if value == "0" => CullTailSplit::Early,
        Some(value) if value == "2" => {
            tracing::info!(target: "victory::thin_tail_split", "adaptive culling split enabled");
            CullTailSplit::Adaptive
        }
        Some(_) => CullTailSplit::Closed,
    })
}

thread_local! {
    // Per worker, since a driver stall on one worker need not slow the others.
    static CULL_SPLIT_SETUP_US: std::cell::Cell<u64> = const { std::cell::Cell::new(1_000) };
}

/// Allow some margin for waking the other worker and finishing a split list.
const CULL_TAIL_GAIN_US: u64 = 1_000;
const CULL_TAIL_JOIN_US: u64 = 250;
const LONG_LIST_US: u64 = 8_000;
/// Since the last line: submitted recordings that waited for a thread
/// (in the translation queue after submission), the microseconds
/// they waited in all, the most of one. Waits here are what more threads
/// would take away; the rest of the lateness is translation itself.
static QUEUED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[derive(Default)]
struct Inner {
    chunks: VecDeque<CommandChunk>,
    queued_cost: u64,
    #[cfg(all(windows, feature = "diagnostics"))]
    producer_feed_since: u64,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is queued or being translated.
    scheduled: bool,
    /// The title needs the open back list for a synchronous host API call.
    waiting_for_back: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// The part of it a second thread translates, once split
    /// ([`Recording::split`]), and whether this one's part is translated.
    child: Option<Arc<Recording>>,
    first_done: bool,
    /// Callbacks invoked once `closed` becomes true (used by R2 / M4 to detect
    /// the exact instant all recordings of a submission finish translating).
    on_done: Vec<Box<dyn FnOnce() + Send>>,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            created: AtomicU64::new(micros_now()),
            title_closed: AtomicU64::new(0),
            parked_at: AtomicU64::new(0),
            was_producer: AtomicBool::new(false),
            producer_hint: AtomicBool::new(false),
            kind,
            force_direct: AtomicBool::new(false),
            order_began: 0,
            cull_close: AtomicU64::new(0),
            cull_preferred: AtomicBool::new(false),
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            submitted_at: AtomicU64::new(0),
            queued_at: AtomicU64::new(0),
            busy: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            translated_cost: AtomicU64::new(0),
            began: AtomicU64::new(0),
            work: AtomicU64::new(0),
            waited: AtomicU64::new(0),
            handed: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            backlog: AtomicU64::new(0),
            deep_from: AtomicU64::new(u64::MAX),
            deep: AtomicU64::new(0),
            ahead_cursor: Mutex::default(),
            ahead: Mutex::default(),
            ahead_worker: OnceLock::new(),
            ahead_failed: AtomicBool::new(false),
            parent: OnceLock::new(),
            records: Mutex::default(),
            segments_left: AtomicU32::new(0),
            base: AtomicU64::new(0),
            part: AtomicU32::new(0),
            prep_claimed: AtomicBool::new(false),
        }
    }

    /// Claims exclusive R2 background-planning ownership of this recording's
    /// backing list (returns `false` if already claimed by an earlier submit).
    pub(crate) fn claim_prep(&self) -> bool {
        !self.prep_claimed.swap(true, AcqRel)
    }

    /// Registers `f` to run once this recording finishes translating (or runs
    /// `f` immediately on the calling thread if it is already translated).
    pub(crate) fn on_done(&self, f: impl FnOnce() + Send + 'static) {
        if self.done.load(Acquire) {
            f();
            return;
        }
        let mut inner = held(&self.inner);
        if self.done.load(Acquire) {
            drop(inner);
            f();
            return;
        }
        inner.on_done.push(Box::new(f));
    }

    /// A thread took it to translate: how long it stood waiting for one
    /// after it was submitted ([`QUEUED`]).
    fn picked(&self) {
        let submitted = self.submitted_at.load(Relaxed);
        if submitted == 0 {
            return;
        }
        let since = submitted.max(self.queued_at.load(Relaxed));
        let waited = micros_now().saturating_sub(since);
        QUEUED[0].fetch_add(1, Relaxed);
        QUEUED[1].fetch_add(waited, Relaxed);
        QUEUED[2].fetch_max(waited, Relaxed);
    }

    /// Translated to its end: noted for [`LONGEST`].
    fn finished(&self) {
        if let Some(out) = thin_csv() {
            let now = micros_now();
            let mut o = held(out);
            let base = o.1;
            let u = |t: u64| if t == 0 { 0.0 } else { base + t as f64 };
            let is_part = self.parent.get().is_some();
            let (recording, birth) = self.trace_key();
            let (parent, parent_birth) = self.parent.get().and_then(Weak::upgrade)
                .map_or((0, 0), |parent| parent.trace_key());
            use std::io::Write;
            let _ = writeln!(
                o.0,
                "{:.0},{:.0},{:.0},{:.0},{:.0},{},{},{},{},{},{},{},{},{:.0},{},{},{:.0},{},{},{},{},{},{}",
                u(self.created.load(Relaxed)),
                u(self.title_closed.load(Relaxed)),
                u(self.submitted_at.load(Relaxed)),
                u(self.began.load(Relaxed)),
                u(now),
                self.busy.load(Relaxed),
                self.calls.load(Relaxed),
                self.handed.load(Relaxed),
                self.backlog.load(Relaxed),
                self.deep.load(Relaxed),
                self.kind,
                u8::from(is_part),
                self.part.load(Relaxed),
                u(self.queued_at.load(Relaxed)),
                u8::from(self.cull_preferred.load(Relaxed)) + 2 * u8::from(self.order_began != 0),
                u8::from(self.was_producer.load(Relaxed)),
                u(self.parked_at.load(Relaxed)),
                self.waited.load(Relaxed),
                recording,
                birth,
                parent,
                parent_birth,
                self.translated_cost.load(Relaxed),
            );
        }
        let busy = self.busy.load(Relaxed);
        if busy > LONG_LIST_US {
            LONG_LISTS.fetch_add(1, Relaxed);
        }
        let span = micros_now().saturating_sub(self.began.load(Relaxed));
        let mut longest = held(&LONGEST);
        if busy > longest.busy {
            *longest = Longest {
                busy,
                calls: self.calls.load(Relaxed),
                span,
                work: self.work.load(Relaxed),
                waited: self.waited.load(Relaxed),
                kind: self.kind,
                pieces: self.handed.load(Relaxed),
                backlog: self.backlog.load(Relaxed),
                deep_from: self.deep_from.load(Relaxed),
                deep: self.deep.load(Relaxed),
            };
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Link the recording to queue traces even after its address is reused.
    pub(crate) fn trace_key(&self) -> (usize, u64) {
        (std::ptr::from_ref(self) as usize, self.created.load(Relaxed))
    }

    /// Before piece `seq` is translated into `back`: what the words before
    /// it say the title set, against the state they left
    /// (`VICTORY_THIN_SPLIT_CHECK`).
    #[cfg(windows)]
    fn check(&self, seq: u64, back: This) {
        use crate::draw::checkpoint::{COUNTS, compared};
        let mark = {
            let mut ahead = held(&self.ahead);
            while ahead.marks.front().is_some_and(|m| m.0 < seq) {
                ahead.marks.pop_front();
            }
            ahead.marks.front().filter(|m| m.0 == seq).map(|m| m.1)
        };
        let (Some(mark), Some(state)) = (mark, super::title_digest(back)) else {
            COUNTS[2].fetch_add(1, Relaxed);
            return;
        };
        compared(mark, state);
    }

    /// With [`split_min`] or more pieces queued behind this thread after
    /// piece `seq` (`left` of them): a second thread takes those from about
    /// the middle on, and what the title hands over from now on, into a
    /// list of ours of its own begun where they begin (what the title set
    /// there, followed from the words: [`Ahead::snaps`]). Its host lists
    /// run after this one's ([`super::join_split`]). Once per recording.
    #[cfg(windows)]
    fn split(self: &Arc<Self>, seq: u64, left: u64, current: u64, consumed: u64) {
        #[cfg(feature = "diagnostics")]
        let trace = long_ops::ProducerTrace::of(self);
        if self.abandoned.load(Acquire) {
            return;
        }
        {
            let inner = held(&self.inner);
            if inner.child.is_some() || inner.waiting_for_back {
                return;
            }
        }
        let part = self.part.load(Relaxed);
        let parts = split_parts();
        if part + 1 >= parts {
            return;
        }
        // (Pieces are numbered in the whole recording, whose first part
        // follows what the title set.)
        let Some(root) = self.root() else { return };
        let mode = cull_tail_split();
        let producer = mode != CullTailSplit::Early && root.producer_hint.load(Acquire);
        let reserves_tail = parts > 2 && part + 2 == parts && producer;
        let while_open = reserves_tail && root.title_closed.load(Relaxed) == 0;
        let estimate = if while_open {
            if mode != CullTailSplit::Adaptive || seq < 2
                || TRANSLATIONS.idle_workers.load(Relaxed) <= TRANSLATIONS.urgent_count.load(Relaxed)
            {
                return;
            }
            let chunk_us = self.busy.load(Relaxed) / seq;
            let cost_us = CULL_SPLIT_SETUP_US.get() + CULL_TAIL_JOIN_US;
            if ((left + 1) / 2).saturating_mul(chunk_us) < cost_us + CULL_TAIL_GAIN_US {
                return;
            }
            Some((chunk_us, cost_us))
        } else {
            None
        };
        let split_start = (mode == CullTailSplit::Adaptive && producer).then(std::time::Instant::now);
        let seq = seq + self.base.load(Relaxed);
        #[cfg(feature = "diagnostics")]
        let checkpoint_phase = trace.map(|trace| trace.span("copy split checkpoint"));
        let split = {
            let inner = held(&self.inner);
            // After close, budget the remaining command cost across the
            // remaining parts, including work this worker already translated.
            // While the title is still recording, only its queued work is known.
            let total = current + inner.queued_cost;
            let target = if root.title_closed.load(Relaxed) != 0 {
                (consumed + total).div_ceil(u64::from(parts - part)).saturating_sub(consumed)
            } else {
                total.div_ceil(2)
            };
            root.split_point(seq, &inner, current, target)
        };
        let Some((at, shadow)) = split else {
            SPLITS[3].fetch_add(1, Relaxed);
            return;
        };
        #[cfg(feature = "diagnostics")]
        drop(checkpoint_phase);
        let prediction = if let Some((chunk_us, cost_us)) = estimate {
            // The current chunk was already removed from the queue and stays here.
            let here = at - seq;
            let there = left + 1 - here;
            let serial_us = (left + 1).saturating_mul(chunk_us);
            let parallel_us = here.max(there).saturating_mul(chunk_us).saturating_add(cost_us);
            if serial_us.saturating_sub(parallel_us) < CULL_TAIL_GAIN_US {
                return;
            }
            Some((serial_us, parallel_us))
        } else {
            None
        };
        let child = Arc::new(Recording::new(self.kind));
        let _ = child.parent.set(Arc::downgrade(self));
        child.base.store(at, Relaxed);
        child.part.store(part + 1, Relaxed);
        #[cfg(feature = "diagnostics")]
        let allocate_phase = trace.map(|trace| trace.span("allocate split backing list"));
        let back = back_list(self.kind, false);
        #[cfg(feature = "diagnostics")]
        drop(allocate_phase);
        held(&child.inner).back = back as usize;
        let mut records = Box::default();
        #[cfg(feature = "diagnostics")]
        let restore_phase = trace.map(|trace| trace.span("restore split D3D12 state"));
        if !super::begin_split(back, &shadow, &mut records) {
            SPLITS[2].fetch_add(1, Relaxed);
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!("a split list's second part began with a state other than the title's; aborting split (VICTORY_THIN_SPLIT)"));
            return;
        }
        #[cfg(feature = "diagnostics")]
        drop(restore_phase);
        *held(&child.records) = records;
        child.submitted_at.store(self.submitted_at.load(Relaxed), Relaxed);
        self.segments_left.store(2, Release);
        let moved = {
            let mut inner = held(&self.inner);
            let from = (at - seq - 1) as usize;
            let seq = seq - self.base.load(Relaxed);
            let _ = seq;
            let mut later = held(&child.inner);
            if inner.waiting_for_back || from >= inner.chunks.len() {
                drop(later);
                drop(inner);
                self.segments_left.store(0, Release);
                return;
            }
            later.chunks = inner.chunks.split_off(from);
            later.queued_cost = later.chunks.iter().map(|chunk| chunk.cost).sum();
            inner.queued_cost -= later.queued_cost;
            later.scheduled = true;
            let moved = later.chunks.len() as u64;
            drop(later);
            inner.child = Some(child.clone());
            moved
        };
        if self.abandoned.load(Acquire) {
            child.abandoned.store(true, Release);
        }
        SPLITS[0].fetch_add(1, Relaxed);
        SPLITS[1].fetch_add(moved, Relaxed);
        SPLITS[4].fetch_max(u64::from(part) + 2, Relaxed);
        schedule_recording(child);
        if let Some(start) = split_start {
            let elapsed = start.elapsed().as_micros() as u64;
            CULL_SPLIT_SETUP_US.set((7 * CULL_SPLIT_SETUP_US.get() + elapsed) / 8);
        }
        if let Some((serial_us, parallel_us)) = prediction {
            static EARLY_SPLITS: AtomicU64 = AtomicU64::new(0);
            let count = EARLY_SPLITS.fetch_add(1, Relaxed) + 1;
            if count.is_power_of_two() {
                tracing::info!(target: "victory::thin_tail_split", count, parts,
                    queued_chunks = left, moved_chunks = moved, serial_us, parallel_us,
                    "adaptive culling split used before title close");
            }
        } else if reserves_tail {
            static REPORTED: std::sync::Once = std::sync::Once::new();
            REPORTED.call_once(|| tracing::info!(target: "victory::thin_tail_split", parts,
                queued_chunks = left, moved_chunks = moved, "last culling split used after title close"));
        }
    }

    /// One part of a split recording is translated to its end: with both,
    /// the second's host lists join the first's, and it is done.
    fn segment_done(&self) {
        if self.segments_left.fetch_sub(1, AcqRel) != 1 {
            return;
        }
        let (first, child) = {
            let inner = held(&self.inner);
            (inner.back as This, inner.child.clone())
        };
        let Some(child) = child else { return };
        let second = held(&child.inner).back as This;
        #[cfg(all(windows, feature = "diagnostics"))]
        let join_phase = long_ops::ProducerTrace::of(self).map(|trace| trace.span("join completed lists"));
        #[cfg(windows)]
        super::join_split(first, second);
        #[cfg(all(windows, feature = "diagnostics"))]
        drop(join_phase);
        self.whole(held(&self.inner));
    }

    /// Waits until it is translated. While waiting on a non-translator thread
    /// (such as `victory-submit`), helps translate any unstarted `URGENT`
    /// recordings instead of sleeping idle.
    pub(crate) fn wait(&self) {
        while !self.done() {
            if !TRANSLATOR.get()
                && let Some(urgent) = try_pop_urgent()
            {
                urgent.picked();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| urgent.run())).is_err() {
                    crate::host::fail(format_args!("a thread helping translate urgent lists panicked"));
                }
                crate::host::flush_retired_local();
                continue;
            }
            let inner = held(&self.inner);
            if !self.done() {
                drop(self.moved.wait(inner).unwrap_or_else(|e| e.into_inner()));
            }
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates what there is. Unsubmitted recordings yield between chunks
    /// when submitted `URGENT` recordings are waiting for a worker.
    fn run(self: &Arc<Self>) {
        #[cfg(all(windows, feature = "diagnostics"))]
        let trace = long_ops::ProducerTrace::of(self);
        #[cfg(all(windows, feature = "diagnostics"))]
        if let Some(trace) = trace {
            trace.since("waiting for translation worker", self.queued_at.load(Relaxed));
        }
        if self.order_began != 0 && self.taken.load(Relaxed) == 0 && cull_order::park(self) {
            return;
        }
        loop {
            #[cfg(all(windows, feature = "diagnostics"))]
            let take_phase = trace.map(|trace| trace.span("take chunk and backing list"));
            let (chunk, back, seq, left, queued_cost) = {
                let mut inner = held(&self.inner);
                if self.submitted_at.load(Relaxed) == 0
                    && self.calls.load(Relaxed) < 512
                    && TRANSLATIONS.urgent_count.load(Relaxed) > 0
                    && !inner.chunks.is_empty()
                    && !cull_order::preferred(self)
                {
                    drop(inner);
                    #[cfg(all(windows, feature = "diagnostics"))]
                    {
                        drop(take_phase);
                        if trace.is_some() {
                            self.queued_at.store(micros_now(), Relaxed);
                        }
                    }
                    TRANSLATIONS.post(self.clone(), Priority::Recording);
                    return;
                }
                // Pieces queued behind the one taken now.
                let left = inner.chunks.len().saturating_sub(1) as u64;
                let mut seq = 0;
                let Some(chunk) = inner.chunks.pop_front().inspect(|_| {
                    seq = self.taken.fetch_add(1, Relaxed);
                    self.backlog.fetch_max(left, Relaxed);
                    if left >= DEEP {
                        self.deep.fetch_add(1, Relaxed);
                        self.deep_from.fetch_min(seq, Relaxed);
                    }
                }) else {
                    inner.scheduled = false;
                    #[cfg(all(windows, feature = "diagnostics"))]
                    if trace.is_some() && inner.child.is_none() && !inner.closed {
                        inner.producer_feed_since = micros_now();
                    }
                    if inner.waiting_for_back {
                        self.moved.notify_all();
                    }
                    // (Split: this part is all there is of it.)
                    if inner.child.is_some() && !std::mem::replace(&mut inner.first_done, true) {
                        drop(inner);
                        #[cfg(all(windows, feature = "diagnostics"))]
                        drop(take_phase);
                        self.segment_done();
                    }
                    return;
                };
                if inner.back == 0 {
                    let compute = native_q2_recording(self.kind)
                        && !self.force_direct.load(Relaxed)
                        && compute_stream(&chunk.words)
                        && inner.chunks.iter().all(|chunk| compute_stream(&chunk.words))
                        && crate::host::host().is_some_and(|host| host.compute_queue_available());
                    inner.back = back_list(self.kind, compute) as usize;
                }
                inner.queued_cost -= chunk.cost;
                (chunk, inner.back as This, seq, left, inner.queued_cost)
            };
            #[cfg(all(windows, feature = "diagnostics"))]
            drop(take_phase);
            #[cfg(windows)]
            if seq > 0 && crate::live::THIN_SPLIT_CHECK.get() && self.parent.get().is_none() {
                self.check(seq, back);
            }
            #[cfg(windows)]
            if left >= 2 && queued_cost >= split_min() * SPLIT_UNIT_COST
                && crate::live::THIN_SPLIT.get() && self.kind == 0
            {
                self.split(seq, left, chunk.cost, self.translated_cost.load(Relaxed));
            }
            let began = std::time::Instant::now();
            if self.began.load(Relaxed) == 0 {
                self.began.store(micros_now(), Relaxed);
            }
            let waited = WAITED.get();
            #[cfg(all(windows, feature = "diagnostics"))]
            let translation_phase = trace.map(|trace| trace.span("translate chunk"));
            let (calls, closed, work) = {
                #[cfg(all(windows, feature = "diagnostics"))]
                let _span = long_ops::Chunk::start(self, seq);
                translate(back, &chunk, || self.abandoned.load(Acquire))
            };
            self.work.fetch_add(work, Relaxed);
            self.waited.fetch_add(WAITED.get().saturating_sub(waited), Relaxed);
            let us = began.elapsed().as_micros() as u64;
            STATS[0].fetch_add(calls, Relaxed);
            STATS[1].fetch_add(us, Relaxed);
            self.busy.fetch_add(us, Relaxed);
            self.calls.fetch_add(calls, Relaxed);
            #[cfg(all(windows, feature = "diagnostics"))]
            drop(translation_phase);
            let mut inner = held(&self.inner);
            self.translated_cost.fetch_add(chunk.cost, Relaxed);
            inner.kept.push(chunk.words);
            if closed {
                self.whole(inner);
            }
        }
    }

    /// Translated to its end, with its later parts joined to it: a later
    /// part tells the one before it ([`Recording::segment_done`]); the
    /// recording is done.
    fn whole(&self, mut inner: std::sync::MutexGuard<'_, Inner>) {
        if let Some(parent) = self.parent.get().and_then(Weak::upgrade) {
            inner.closed = true;
            let kept = std::mem::take(&mut inner.kept);
            self.done.store(true, Release);
            self.moved.notify_all();
            drop(inner);
            give_back(kept);
            self.finished();
            parent.segment_done();
            return;
        }
        self.complete(inner);
    }

    /// The first part of a recording (itself if it is not a later one).
    fn root(self: &Arc<Self>) -> Option<Arc<Recording>> {
        let mut at = self.clone();
        while let Some(parent) = at.parent.get() {
            at = parent.upgrade()?;
        }
        Some(at)
    }

    /// Its later parts, in order.
    fn later_parts(&self) -> Vec<Arc<Recording>> {
        let mut out: Vec<Arc<Recording>> = Vec::new();
        let mut next = held(&self.inner).child.clone();
        while let Some(c) = next {
            next = held(&c.inner).child.clone();
            out.push(c);
        }
        out
    }

    /// Translated to its end (all parts of a split one, joined).
    fn complete(&self, mut inner: std::sync::MutexGuard<'_, Inner>) {
        {
            {
                inner.closed = true;
                let kept = std::mem::take(&mut inner.kept);
                let callbacks = std::mem::take(&mut inner.on_done);
                self.done.store(true, Release);
                self.moved.notify_all();
                drop(inner);
                for cb in callbacks {
                    cb();
                }
                cull_order::complete(self);
                #[cfg(feature = "diagnostics")]
                if self.kind == 2 && q2_overlap_census_enabled() {
                    record_q2_overlap(&kept, self.force_direct.load(Relaxed));
                }
                give_back(kept);
                STATS[2].fetch_add(1, Relaxed);
                self.finished();
                let at = self.submitted_at.load(Relaxed);
                if at != 0 {
                    let late = micros_now().saturating_sub(at);
                    LATE[0].fetch_add(1, Relaxed);
                    LATE[1].fetch_add(late, Relaxed);
                    LATE[2].fetch_max(late, Relaxed);
                }
                crate::queue::line_moved();
            }
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        cull_order::complete(self);
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).map(|chunk| chunk.words).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            // Drop any unsubmitted `HostList` (D3D12 command allocator) before
            // caching the backing shell in `BACKS`, so abandoned recordings do
            // not hoard hundreds of MB of command allocators.
            // SAFETY: `inner.back` is exclusively owned by this dropped `Recording`.
            unsafe {
                let back = &mut *(inner.back as *mut List);
                back.host = None;
                back.earlier.clear();
                back.gate.clear();
            }
            const BACKS_MOST: usize = 256;
            let keep = {
                let mut backs = held(&BACKS);
                if backs.len() < BACKS_MOST {
                    backs.push(inner.back);
                    true
                } else {
                    false
                }
            };
            if !keep {
                // SAFETY: `back_list` created this with `Box::into_raw(boxed_lazy(..))`.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed (no host command allocator until its first `reset`).
fn back_list(kind: u32, compute: bool) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        let list = unsafe { &mut *(back as *mut List) };
        list.kind = kind;
        list.native_compute = compute;
        return back as This;
    }
    let mut list = super::boxed_lazy(kind);
    list.native_compute = compute;
    Box::into_raw(list).cast_const().cast()
}

fn native_q2_recording(kind: u32) -> bool {
    kind == 2 && crate::host::native_q2()
}

fn compute_stream(words: &[u64]) -> bool {
    if let Err(op) = scan_compute_stream(words, |signature| {
        crate::signature::layout(signature).is_some_and(|(_, arguments)| {
            matches!(arguments, [[2 | 105, ..]])
        })
    }, |_| {}) {
        static NOTED: AtomicU64 = AtomicU64::new(0);
        if NOTED.fetch_add(1, Relaxed) < 8 {
            tracing::info!(op, "q2 recording contains a DIRECT command");
        }
        return false;
    }
    true
}

fn scan_compute_stream(
    mut words: &[u64],
    compute_indirect: impl Fn(This) -> bool,
    mut visit: impl FnMut(u64),
) -> Result<(), u64> {
    while let Some(&head) = words.first() {
        let op = head & 0xffff;
        let count = (head >> 16) as usize;
        let args = &words[1..1 + count];
        let compute = match op {
            RESET | CLOSE | UPLOAD | HEAPS | COMPUTE_CONSTANTS | BARRIER_GROUPS | COPY_TEXTURE => true,
            o if o == Plain::EXECUTE_INDIRECT as u64 => compute_indirect(args[0] as This),
            BARRIER => {
                // SAFETY: the recorder copied these exact Barrier records.
                let count = args[0] as usize;
                let barriers = if count == 0 { &[][..] } else {
                    unsafe { std::slice::from_raw_parts(at::<super::Barrier>(args, 1, count), count) }
                };
                barriers.iter().all(|b| b.kind != 0 || crate::host::texture_state(b.last as u32) & !0x0cc8 == 0)
            }
            o => [
                Plain::COMPUTE_TABLE, Plain::COMPUTE_CONSTANT, Plain::COMPUTE_VIEW, Plain::SET_PIPELINE,
                Plain::DISPATCH, Plain::DISPATCH_X, Plain::COPY_BUFFER, Plain::COPY_RESOURCE,
                Plain::COPY_RESOURCE_X, Plain::COPY_MEMORY, Plain::SYNC, Plain::WRITE32,
                Plain::WRITE64, Plain::WAIT_VALUE, Plain::WAIT_VALUE64,
            ].iter().any(|plain| *plain as u64 == o),
        };
        if !compute {
            return Err(op);
        }
        visit(op);
        words = &words[1 + count..];
    }
    Ok(())
}

#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy)]
enum Q2Overlap {
    ForcedDirect,
    DirectOpcode,
    UnknownIndirect,
    NoDispatch,
    ExplicitOrdering,
    UnprovedResources,
}

#[cfg(feature = "diagnostics")]
static Q2_OVERLAP: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

#[cfg(feature = "diagnostics")]
fn q2_overlap_census_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_Q2_OVERLAP_CENSUS"))
}

/// Examine completed guest recordings without changing their backing queue.
/// COMPUTE legality alone says nothing about resources shared with DIRECT.
#[cfg(feature = "diagnostics")]
fn record_q2_overlap(chunks: &[Vec<u64>], forced_direct: bool) {
    let category = if forced_direct {
        Q2Overlap::ForcedDirect
    } else {
        let mut dispatch = false;
        let mut indirect = false;
        let mut explicit_order = false;
        let compatible = chunks.iter().all(|words| {
            // A signature pointer from a translated list can already have been released.
            scan_compute_stream(words, |_| true, |op| match op {
                o if o == Plain::DISPATCH as u64 || o == Plain::DISPATCH_X as u64 => dispatch = true,
                o if o == Plain::EXECUTE_INDIRECT as u64 => indirect = true,
                o if o == Plain::WAIT_VALUE as u64 || o == Plain::WAIT_VALUE64 as u64
                    || o == Plain::WRITE32 as u64 || o == Plain::WRITE64 as u64 => explicit_order = true,
                _ => {}
            }).is_ok()
        });
        if !compatible {
            Q2Overlap::DirectOpcode
        } else if indirect {
            Q2Overlap::UnknownIndirect
        } else if !dispatch {
            Q2Overlap::NoDispatch
        } else if explicit_order {
            Q2Overlap::ExplicitOrdering
        } else {
            Q2Overlap::UnprovedResources
        }
    };
    Q2_OVERLAP[category as usize].fetch_add(1, Relaxed);
}

#[cfg(feature = "diagnostics")]
fn q2_overlap_line(frames: f64) {
    let [forced_direct, direct_opcode, unknown_indirect, no_dispatch, explicit_ordering, unproved_resources] =
        Q2_OVERLAP.each_ref().map(|count| count.swap(0, Relaxed));
    tracing::info!(
        target: "victory::q2_overlap", frames,
        completed = forced_direct + direct_opcode + unknown_indirect + no_dispatch + explicit_ordering + unproved_resources,
        forced_direct, direct_opcode, unknown_indirect, no_dispatch, explicit_ordering, unproved_resources,
        "completed q2 recordings by compute compatibility and ordering requirement"
    );
}

fn start() {
    if crate::live::THIN_SPLIT.get() || crate::live::THIN_SPLIT_CHECK.get() {
        LazyLock::force(&AHEAD);
    }
    let threads = victory_core::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    let track_idle = cull_tail_split() == CullTailSplit::Adaptive;
    for i in 0..threads {
        let worker = move || {
            crate::cores::translates();
            crate::queue::no_drain_here();
            TRANSLATOR.set(true);
            LANE.set(i + 1);
            loop {
                let recording = loop {
                    let observed = TRANSLATIONS.changed.load(Acquire);
                    let next = {
                        let mut lists = TRANSLATIONS.waiting_lists();
                        TRANSLATIONS.take_urgent(&mut lists).or_else(|| lists.ready.pop_front())
                    };
                    if let Some(recording) = next {
                        break recording;
                    }
                    if !TRANSLATIONS.wait_for_change(observed, track_idle) {
                        crate::shadow::let_go_held();
                        crate::host::flush_retired_local();
                    }
                };
                recording.picked();
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
                crate::host::flush_retired_local();
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (VICTORY_THIN=1)");
    if cull_order::enabled() {
        tracing::info!("tree culling replays before later recordings (VICTORY_THIN_ORDER=1)");
    }
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            if let Some(r) = &front.recording
                && !r.done()
            {
                r.submitted_at.store(micros_now(), Relaxed);
                for later in r.later_parts() {
                    later.submitted_at.store(micros_now(), Relaxed);
                }
            }
            front.close();
            front.submitted = true;
            let recording = front.recording.clone();
            if let Some(r) = &recording
                && !r.done()
            {
                hurry(r);
                for later in r.later_parts() {
                    hurry(&later);
                }
            }
            recording
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    #[cfg(feature = "diagnostics")]
    if q2_overlap_census_enabled() {
        q2_overlap_line(frames);
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let late = [LATE[0].swap(0, Relaxed), LATE[1].swap(0, Relaxed), LATE[2].swap(0, Relaxed)];
    let queued = [QUEUED[0].swap(0, Relaxed), QUEUED[1].swap(0, Relaxed), QUEUED[2].swap(0, Relaxed)];
    let longest = std::mem::take(&mut *held(&LONGEST));
    cull_order::line(frames);
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}; \
         submitted before translated: {:.1} lists, {:.1} ms late in all, the latest {:.1} ms, moved ahead (VICTORY_THIN_URGENT) {:.1}; \
         of them waiting for a thread {:.1} ms in all, the longest {:.1} ms; the longest list since the last line {:.1} ms translating ({} calls, {} of them draws and dispatches, {:.1} ms waiting for locks, a {} list; {:.1} ms from its first words translated to its end; {} pieces, at most {} queued behind its thread, {} pieces taken with {} or more behind, from piece {}), \
         {:.2} lists over {} ms a frame; per-draw work found done (VICTORY_DRAW_MEMO): {}; split check (VICTORY_THIN_SPLIT_CHECK): {}; split (VICTORY_THIN_SPLIT): {}; \
         on these threads (all of them, per frame): {}; {}; read backs given a buffer let go of before {} of {} since the start (VICTORY_READ_BACK_POOL), \
         copies of textures back asked for during a change of mapping, not waited for, {} (VICTORY_TEXBACK_NOWAIT); \
         since the start: textures' mapped bytes answered from what the thread kept {} of {} (VICTORY_MAPPED_CACHE), \
         lists' maps of table entries taken from those of lists gone {}, kept {} (VICTORY_MEMO_ROOMS); \
         big blocks taken from those kept {}, made {}, kept {}, given back {} (VICTORY_BIG_KEEP)",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3],
        late[0] as f64 / frames,
        late[1] as f64 / 1000.0 / frames,
        late[2] as f64 / 1000.0,
        HURRIED.swap(0, Relaxed) as f64 / frames,
        queued[1] as f64 / 1000.0 / frames,
        queued[2] as f64 / 1000.0,
        longest.busy as f64 / 1000.0,
        longest.calls,
        longest.work,
        longest.waited as f64 / 1000.0,
        match longest.kind {
            0 => "direct",
            2 => "compute",
            3 => "copy",
            _ => "other",
        },
        longest.span as f64 / 1000.0,
        longest.pieces,
        longest.backlog,
        longest.deep,
        DEEP,
        if longest.deep_from == u64::MAX { String::from("none") } else { longest.deep_from.to_string() },
        LONG_LISTS.swap(0, Relaxed) as f64 / frames,
        LONG_LIST_US / 1000,
        crate::draw::memo_line(frames),
        crate::draw::checkpoint::line(frames),
        {
            let v = SPLITS.each_ref().map(|c| c.swap(0, Relaxed));
            if !crate::live::THIN_SPLIT.get() && v[0] == 0 {
                String::from("off")
            } else {
                format!(
                    "{:.2} splits, {:.1} pieces to later parts' threads, later parts begun wrong {}, not split for want of a checkpoint {:.2}, at most {} parts of one list (of {})",
                    v[0] as f64 / frames,
                    v[1] as f64 / frames,
                    v[2],
                    v[3] as f64 / frames,
                    v[4],
                    split_parts()
                )
            }
        },
        costs_line(frames),
        crate::shadow::held_line(frames),
        crate::host::READ_BACK_COUNTS[0].load(Relaxed),
        crate::host::READ_BACK_COUNTS[0].load(Relaxed) + crate::host::READ_BACK_COUNTS[1].load(Relaxed),
        crate::texback::AMID_CHANGE.load(Relaxed),
        crate::texture::MAPPED_CACHE[0].load(Relaxed),
        crate::texture::MAPPED_CACHE[0].load(Relaxed) + crate::texture::MAPPED_CACHE[1].load(Relaxed),
        crate::draw::ROOM_COUNTS[0].load(Relaxed),
        crate::draw::ROOM_COUNTS[1].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[0].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[1].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[2].load(Relaxed),
        crate::bigalloc::KEPT_COUNTS[3].load(Relaxed)
    );
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Lets a host API record at the current position of the title's open list.
/// The caller is the sole writer of this list until its API call returns.
/// Only preceding chunks of this recording have to finish translation.
pub(crate) fn for_external(this: This) -> Option<This> {
    if this.is_null() {
        return None;
    }
    if super::host_list(this).is_some() {
        return Some(this);
    }
    let front = front(this);
    if front.closed {
        return None;
    }
    let mut recording = front.recording.clone()?;
    if native_q2_recording(recording.kind) {
        recording.force_direct.store(true, Relaxed);
        let mut inner = held(&recording.inner);
        let ready = !inner.chunks.is_empty() && !std::mem::replace(&mut inner.scheduled, true);
        drop(inner);
        if ready {
            schedule_recording(recording.clone());
        }
    }
    front.hand_over();
    // Follow any split chain until we own the tail part with no active
    // translator (`!scheduled && child.is_none()`).
    loop {
        let mut inner = held(&recording.inner);
        if let Some(child) = inner.child.clone() {
            drop(inner);
            recording = child;
            continue;
        }
        if inner.scheduled {
            inner.waiting_for_back = true;
            inner = recording
                .moved
                .wait_while(inner, |i| i.scheduled && i.child.is_none())
                .unwrap_or_else(|e| e.into_inner());
            inner.waiting_for_back = false;
            if let Some(child) = inner.child.clone() {
                drop(inner);
                recording = child;
                continue;
            }
        }
        return (inner.back != 0).then_some(inner.back as This);
    }
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[derive(Clone, Copy)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(extern "system" fn $name(this: This $(, $a: $t)*) {
            let front = front(this);
            let args = [$(Word::word($a)),*];
            if matches!(Plain::$op, Plain::DISPATCH | Plain::DISPATCH_X | Plain::EXECUTE_INDIRECT) {
                front.put_geometry(Plain::$op as u64, &args, crate::bvh_geometry::recording(this as usize));
            } else {
                front.put(Plain::$op as u64, &args);
            }
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC sync = super::sync, (flags: u32, control: u32, address: u64, size: u64);
    SAMPLE_MASK sample_mask = super::sample_mask_x, (mask: u64);
    VRS_RATE vrs_rate_words = super::guest_vrs::record_rate, (rate: u32, combiners: u64);
    VRS_IMAGE vrs_image_words = super::guest_vrs::record_image, (resource: u64, serial: u64, width: u64, height: u64, format: u64, shape: u64);
}

extern "system" fn vrs_rate(this: This, rate: u32, combiners: *const u32) {
    if super::guest_vrs::enabled() {
        vrs_rate_words(this, rate, super::guest_vrs::copy_combiners(combiners));
    }
}

extern "system" fn vrs_image(this: This, resource: This) {
    if super::guest_vrs::enabled() {
        let [resource, serial, width, height, format, shape] = super::guest_vrs::image_words(resource);
        vrs_image_words(this, resource, serial, width, height, format, shape);
    }
}

/// Ends a [`misc_name`] stamp when the command is recorded.
#[cfg(all(windows, feature = "diagnostics"))]
struct MiscEnd<'a>(Option<(&'a crate::host::HostList, Option<u32>)>);

#[cfg(all(windows, feature = "diagnostics"))]
impl Drop for MiscEnd<'_> {
    fn drop(&mut self) {
        if let Some((h, at)) = self.0 {
            h.rt_end(at);
        }
    }
}

/// The name of a title command that is not a draw or dispatch, for its stamp.
#[cfg(all(windows, feature = "diagnostics"))]
fn misc_name(op: u64) -> Option<&'static str> {
    Some(match op {
        o if o == Plain::COPY_BUFFER as u64 => "CopyBufferRegion",
        o if o == Plain::COPY_RESOURCE as u64 || o == Plain::COPY_RESOURCE_X as u64 => "CopyResource",
        o if o == Plain::COPY_MEMORY as u64 => "CopyMemory",
        o if o == Plain::RESOLVE as u64 => "Resolve",
        o if o == Plain::RESOLVE_QUERIES as u64 => "ResolveQueries",
        o if o == Plain::WRITE32 as u64 || o == Plain::WRITE64 as u64 => "WriteValue",
        o if o == Plain::WAIT_VALUE as u64 || o == Plain::WAIT_VALUE64 as u64 => "WaitValue",
        o if o == Plain::SYNC as u64 => "Sync",
        CLEAR_RTV => "ClearRtv",
        CLEAR_DSV => "ClearDsv",
        COPY_TEXTURE => "CopyTextureRegion",
        BARRIER => "Barrier",
        BARRIER_GROUPS => "BarrierGroups",
        _ => return None,
    })
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
/// As [`super::allocate_upload`]: 32-bit size and alignment.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let align = (alignment as usize).max(16);
    let Some(len) = (size as usize).checked_add(align) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
/// `(count, carried)`, and with `VICTORY_PRECISE_BARRIERS=1` the groups and
/// their barriers ([`super::groups::blobs`]); without them the translator
/// drains.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    // SAFETY: the title passes `count` groups, or null.
    let blobs = if super::groups::on() { unsafe { super::groups::blobs(count, groups.cast()) } } else { None };
    match blobs {
        Some(blobs) => front(this).put_with(BARRIER_GROUPS, &[u64::from(count), 1], &blobs),
        None => front(this).put(BARRIER_GROUPS, &[u64::from(count), 0]),
    }
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) mod long_ops;

#[cfg(all(windows, feature = "diagnostics"))]
fn cpu_op_name(op: u64) -> &'static str {
    match op {
        RESET => "Reset",
        CLOSE => "Close",
        TARGETS => "Targets",
        HEAPS => "DescriptorHeaps",
        o if o == Plain::EXECUTE_INDIRECT as u64 => "ExecuteIndirect",
        o if o == Plain::DISPATCH_MESH as u64 || o == Plain::DISPATCH_MESH_X as u64 => "DispatchMesh",
        o if o == Plain::DISPATCH as u64 || o == Plain::DISPATCH_X as u64 => "Dispatch",
        o if WORK_OPS.contains(&o) => "Draw",
        _ => misc_name(op).unwrap_or("State"),
    }
}

/// Finds a run inside one translated list. Every intervening operation,
/// including a state change or barrier, ends the run.
#[cfg(windows)]
fn indirect_run(w: &[u64], mut rest: &[u64], offsets: &mut [u64; 16]) -> usize {
    let tag = Plain::EXECUTE_INDIRECT as u64 | (6 << 16);
    let [signature, 1, arguments, at, 0, _] = *w else { return 0 };
    offsets[0] = at;
    let mut records = 1;
    for offset in &mut offsets[1..] {
        if rest.len() < 7 || rest[0] != tag || rest[1..4] != [signature, 1, arguments] || rest[5] != 0 {
            break;
        }
        *offset = rest[4];
        records += 1;
        rest = &rest[7..];
    }
    records
}

#[cfg(windows)]
fn merge_indirect(list: This, w: &[u64], rest: &[u64]) -> Option<(u32, usize)> {
    // The common singleton path does not need to ask the signature table.
    if w.len() != 6 || w[1] != 1 || w[4] != 0
        || rest.first().is_none_or(|op| *op != (Plain::EXECUTE_INDIRECT as u64 | (6 << 16)))
    {
        return None;
    }
    let (stride, args) = crate::signature::layout(w[0] as This)?;
    let [[kind, ..]] = args else { return None };
    if stride == 0 || !matches!(*kind, 0 | 1 | 10) {
        return None;
    }
    #[cfg(feature = "diagnostics")]
    if crate::flash::on() {
        return None;
    }
    let mut offsets = [0; 16];
    let records = indirect_run(w, rest, &mut offsets);
    if records < 2 {
        return None;
    }
    let offsets = &mut offsets[..records];
    let (address, size) = crate::resource::buffer_bytes(w[2] as This)?;
    let first = *offsets.iter().min()?;
    let end = offsets.iter().max()?.checked_add(u64::from(stride))?;
    let bytes = end - first;
    // Avoid scanning large gaps and keep every record in the same host copy.
    if bytes > 64 * 1024 || end > size {
        return None;
    }
    for offset in offsets.iter_mut() {
        *offset = (address as u64).checked_add(*offset)?;
        if !offset.is_multiple_of(4) {
            return None;
        }
    }
    crate::shadow::peek((address as u64).checked_add(first)?, bytes)?;
    let extra = (records - 1) * 7;
    let mut merged = false;
    super::with_state(list, |host, state| {
        if state.can_merge_indirect(*kind) {
            merged = state.execute_indirect_run(host, *kind, stride, offsets, &rest[extra..]);
        }
    });
    merged.then_some((records as u32, extra))
}

#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn clamp_source_census() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CLAMP_SOURCE_LOOKAHEAD_CENSUS"))
}

#[cfg(windows)]
fn clamp_census_enabled() -> bool {
    #[cfg(feature = "diagnostics")]
    { clamp_source_census() }
    #[cfg(not(feature = "diagnostics"))]
    { false }
}

/// Only state that is known to be passive can be crossed. A new pipeline,
/// barrier, copy, or opaque command starts a new eligibility interval.
#[cfg(windows)]
fn clamp_passive_state(op: u64) -> bool {
    matches!(op, VIEWPORTS | SCISSORS | BLEND_FACTOR | HEAPS | GRAPHICS_CONSTANTS | COMPUTE_CONSTANTS | INDEX_BUFFER | VERTEX_BUFFERS)
        || matches!(op, o if [
            Plain::TOPOLOGY, Plain::STENCIL_REF, Plain::DEPTH_BOUNDS, Plain::COMPUTE_TABLE,
            Plain::GRAPHICS_TABLE, Plain::COMPUTE_CONSTANT, Plain::GRAPHICS_CONSTANT,
            Plain::COMPUTE_VIEW, Plain::GRAPHICS_VIEW, Plain::SAMPLE_MASK,
        ].iter().any(|plain| *plain as u64 == o))
}

/// Observes at most two resident source buffers for a writer-free pipeline.
/// Arguments beyond the current translation chunk or an opaque operation
/// are absent. The census compares this bound to the complete actual batch.
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) fn clamp_upcoming_sources(tail: &[u64], first: u64, compute: bool) -> [u64; 2] {
    resolve_clamp_sources(tail, first, compute, None).unwrap_or([first, 0])
}

/// A production candidate requires a writer-free sequence ending at a real
/// list boundary. A chunk ending by itself is only useful for the census.
#[cfg(windows)]
pub(crate) fn closed_clamp_sources(
    tail: &[u64], first: u64, compute: bool, current_pipeline: usize,
) -> Option<[u64; 2]> {
    resolve_clamp_sources(tail, first, compute, Some(current_pipeline))
}

#[cfg(windows)]
fn resolve_clamp_sources(tail: &[u64], first: u64, compute: bool, closed_pipeline: Option<usize>) -> Option<[u64; 2]> {
    let mut last_signature = None;
    let mut last_buffer = None;
    scan_clamp_sources(tail, first, closed_pipeline, |signature, resource, offset| {
        let stride = match last_signature {
            Some((name, stride)) if name == signature => stride,
            _ => {
                let (stride, [[kind, ..]]) = crate::signature::layout(signature as This)? else { return None };
                if stride == 0 || (compute && !matches!(*kind, 2 | 105))
                    || (!compute && !matches!(*kind, 0 | 1 | 10))
                {
                    return None;
                }
                last_signature = Some((signature, stride));
                stride
            }
        };
        let (source, size) = match last_buffer {
            Some((name, source, size)) if name == resource => (source, size),
            _ => {
                let buffer = crate::shadow::barrier_copy(resource as This).filter(|b| !b.in_place())?;
                let (_, size) = buffer.span();
                if closed_pipeline.is_some() && !crate::shadow::barrier_range(resource as This, 0, size)
                    .is_some_and(|owner| Arc::ptr_eq(&owner, &buffer))
                {
                    return None;
                }
                let source = buffer.id();
                last_buffer = Some((resource, source, size));
                (source, size)
            }
        };
        (offset % 4 == 0 && offset.checked_add(u64::from(stride)).is_some_and(|end| end <= size))
            .then_some(source)
    })
}

#[cfg(windows)]
fn scan_clamp_sources(
    mut tail: &[u64], first: u64, closed_pipeline: Option<usize>,
    mut resolve: impl FnMut(u64, u64, u64) -> Option<u64>,
) -> Option<[u64; 2]> {
    let mut sources = [first, 0];
    for _ in 0..48 {
        let Some((&head, words)) = tail.split_first() else { break };
        let op = head & 0xffff;
        let Some((words, rest)) = words.split_at_checked((head >> 16) as usize) else { break };
        tail = rest;
        if matches!(op, CLOSE | RESET) {
            return Some(sources);
        }
        if clamp_passive_state(op)
            || (op == Plain::SET_PIPELINE as u64
                && closed_pipeline.is_some_and(|pipeline| words == [pipeline as u64]))
        {
            continue;
        }
        if op != Plain::EXECUTE_INDIRECT as u64 { break; }
        let [signature, 1, resource, offset, 0, _] = *words else { break };
        let Some(source) = resolve(signature, resource, offset) else { break };
        if !sources.contains(&source) {
            if sources[1] != 0 { break; }
            sources[1] = source;
        }
    }
    closed_pipeline.is_none().then_some(sources)
}

/// Makes the calls in a stream. Once `left` says so only what must not be lost is done.
fn translate(list: This, chunk: &CommandChunk, left: impl Fn() -> bool) -> (u64, bool, u64) {
    let stream = &chunk.words;
    let mut geometry = chunk.geometry.iter().peekable();
    let (mut i, mut calls, mut closed, mut work) = (0, 0, false, 0);
    let mut skip = left();
    #[cfg(windows)]
    let mut state_hold = {
        #[cfg(feature = "diagnostics")]
        let _span = long_ops::Span::begin("StateLock", false);
        super::StateHold::acquire(list)
    };
    while i < stream.len() {
        let capture = geometry.next_if(|(offset, _)| *offset == i);
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: a list of ours.
            let uploads = unsafe { &(*list.cast::<List>()).uploads };
            held(uploads).push(block);
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        let _geometry = capture.map(|(_, geometry)| crate::bvh_geometry::dispatch_scope(geometry.clone()));
        work += u64::from(WORK_OPS.contains(&op));
        #[cfg(windows)]
        if op == Plain::EXECUTE_INDIRECT as u64
            && chunk.geometry.is_empty()
            && let Some((records, extra)) = merge_indirect(list, w, &stream[i..])
        {
            let saved = u64::from(records - 1);
            i += extra;
            work += saved;
            let old = calls;
            calls += saved;
            if old / 64 != calls / 64 {
                skip = left();
            }
            #[cfg(feature = "diagnostics")]
            crate::indirect::batch::COMBINED_CALLS.fetch_add(saved, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        #[cfg(all(windows, feature = "diagnostics"))]
        let _cpu = long_ops::Span::begin(cpu_op_name(op), false);
        // Diagnostics: the title's commands other than draws and dispatches
        // get stamps of their own in the pass trace (`Pass::Other`).
        #[cfg(all(windows, feature = "diagnostics"))]
        let misc = misc_name(op).and_then(|what| super::host_list(list).map(|h| (h, h.misc_begin(what))));
        #[cfg(all(windows, feature = "diagnostics"))]
        let _misc_end = MiscEnd(misc);
        #[cfg(windows)]
        if op == Plain::EXECUTE_INDIRECT as u64
            && (crate::indirect::lookahead_clamp_sources() || cfg!(feature = "diagnostics") && clamp_census_enabled())
            && let [signature, max, arguments, offset, count, count_offset] = *w
        {
            super::execute_indirect_with_tail(list, signature as This, max as u32, arguments as This,
                offset, count as This, count_offset, &stream[i..]);
            continue;
        }
        if run_plain(op, list, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                #[cfg(windows)]
                drop(state_hold.take());
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(list, allocator, w[0] as This);
                #[cfg(windows)]
                {
                    state_hold = super::StateHold::acquire(list);
                }
            }
            CLOSE => {
                #[cfg(windows)]
                drop(state_hold.take());
                super::close(list);
                closed = true;
            }
            BARRIER => {
                super::barrier(list, n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                let groups = if carried { super::groups::rebuild(n as u32, &w[2..]) } else { None };
                let at = groups.as_ref().map_or(std::ptr::null(), |g| g.as_ptr().cast());
                super::barrier_groups(list, n as u32, at);
            }
            VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
            HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(
                    list,
                    w[1..].as_ptr() as u64,
                    at_or(w, 1 + RECORD),
                    n as u32,
                    at(w, 1 + RECORD + 2, n),
                );
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    list,
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    list,
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed, work)
}

/// The calls that draw or dispatch ([`translate`]'s count of them).
const WORK_OPS: [u64; 7] = [
    Plain::DRAW as u64,
    Plain::DRAW_INDEXED as u64,
    Plain::DISPATCH as u64,
    Plain::DISPATCH_X as u64,
    Plain::DISPATCH_MESH as u64,
    Plain::DISPATCH_MESH_X as u64,
    Plain::EXECUTE_INDIRECT as u64,
];

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[126] = vrs_rate as *const ();
        f[127] = vrs_image as *const ();
        // (`OMSetSampleMaskX`: in order with the draws it is for.)
        f[142] = sample_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 50] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_view as *const ()),
    (44, graphics_view as *const ()),
    (45, compute_view as *const ()),
    (46, graphics_view as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

#[cfg(test)]
mod tests {
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    fn clamp_census_stops_at_producers_and_unresolved_sources() {
        use super::{Plain, scan_clamp_sources};
        let exec = Plain::EXECUTE_INDIRECT as u64 | (6 << 16);
        let state = Plain::GRAPHICS_CONSTANT as u64 | (3 << 16);
        let producer = Plain::DISPATCH as u64 | (3 << 16);
        let resolve = |_, resource, offset| (resource != 9 && offset % 4 == 0).then_some(resource);
        let tail = [state, 0, 9, 0, exec, 1, 1, 5, 32, 0, 0, producer, 1, 1, 1, exec, 1, 1, 7, 0, 0, 0];
        assert_eq!(scan_clamp_sources(&tail, 3, None, resolve), Some([3, 5]));
        assert_eq!(scan_clamp_sources(&tail, 3, Some(1), resolve), None);

        let ended = [exec, 1, 1, 5, 32, 0, 0, super::CLOSE];
        let chunk = &ended[..ended.len() - 1];
        assert_eq!(scan_clamp_sources(&ended, 3, Some(1), resolve), Some([3, 5]));
        assert_eq!(scan_clamp_sources(chunk, 3, Some(1), resolve), None);

        let unresolvable = [exec, 1, 1, 9, 0, 0, 0, exec, 1, 1, 7, 0, 0, 0];
        assert_eq!(scan_clamp_sources(&unresolvable, 3, None, resolve), Some([3, 0]));

        let counted = [exec, 1, 1, 5, 32, 4, 0, exec, 1, 1, 7, 0, 0, 0];
        assert_eq!(scan_clamp_sources(&counted, 3, None, resolve), Some([3, 0]));
    }

    #[cfg(windows)]
    #[test]
    fn only_consecutive_uncounted_indirect_records_form_a_run() {
        let tag = super::Plain::EXECUTE_INDIRECT as u64 | (6 << 16);
        let first = [9, 1, 7, 32, 0, 0];
        let next = [tag, 9, 1, 7, 64, 0, 0];
        let third = [tag, 9, 1, 7, 16, 0, 0];
        let mut rest = [next, third].concat();
        let mut offsets = [0; 16];
        assert_eq!(super::indirect_run(&first, &rest, &mut offsets), 3);
        assert_eq!(&offsets[..3], &[32, 64, 16]);
        rest[7] = super::BARRIER;
        assert_eq!(super::indirect_run(&first, &rest, &mut offsets), 2);
        let count = [tag, 9, 1, 7, 64, 13, 0];
        assert_eq!(super::indirect_run(&first, &count, &mut offsets), 1);
        let other_args = [tag, 9, 1, 8, 64, 0, 0];
        assert_eq!(super::indirect_run(&first, &other_args, &mut offsets), 1);
    }

    use super::*;

    #[test]
    fn posting_ahead_does_not_wait_for_the_snapshot_reader() {
        let (queue, jobs) = mpsc::sync_channel(1);
        let recording = Arc::new(Recording::new(0));
        std::thread::scope(|scope| {
            let reader = held(&recording.ahead);
            let recording = recording.clone();
            scope.spawn(move || post_ahead(&queue, &recording, 0, &[RESET, 0]));
            let got = jobs.recv_timeout(std::time::Duration::from_secs(2));
            drop(reader);
            let job = got.unwrap();
            assert_eq!(job.seq, 0);
            assert_eq!(job.words, [RESET, 0]);
        });
        assert!(!recording.ahead_failed.load(Acquire));
    }

    #[test]
    fn a_full_follow_queue_only_disables_splitting_for_that_recording() {
        let (queue, jobs) = mpsc::sync_channel(1);
        let stalled = Arc::new(Recording::new(0));
        let other = Arc::new(Recording::new(0));
        post_ahead(&queue, &stalled, 0, &[]);
        post_ahead(&queue, &stalled, 1, &[]);
        assert!(stalled.ahead_failed.load(Acquire));
        assert_eq!(jobs.try_recv().unwrap().seq, 0);
        post_ahead(&queue, &other, 0, &[]);
        assert!(!other.ahead_failed.load(Acquire));
        assert!(Arc::ptr_eq(&jobs.try_recv().unwrap().recording.upgrade().unwrap(), &other));
    }

    #[test]
    fn split_points_require_a_contiguous_recording_prefix() {
        let recording = Recording::new(0);
        recording.follow_piece(0, &[], true, true);
        recording.follow_piece(2, &[], true, true);
        recording.follow_piece(1, &[], true, true);
        assert!(recording.ahead_failed.load(Acquire));
        assert_eq!(held(&recording.ahead_cursor).next, 1);
        assert!(held(&recording.ahead).snaps.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_published_split_point_stays_available_during_following() {
        let recording = Recording::new(0);
        for seq in 0..3 {
            recording.follow_piece(seq, &[], false, true);
        }
        std::thread::scope(|scope| {
            let following = held(&recording.ahead_cursor);
            let (ready, point) = mpsc::channel();
            let recording = &recording;
            scope.spawn(move || {
                let inner = Inner {
                    chunks: (0..3).map(|_| CommandChunk { words: Vec::new(), geometry: Vec::new(), cost: 256 }).collect(),
                    queued_cost: 768,
                    ..Inner::default()
                };
                ready.send(recording.split_point(0, &inner, 256, 512).map(|(seq, _)| seq)).unwrap();
            });
            let result = point.recv_timeout(std::time::Duration::from_secs(2));
            drop(following);
            assert_eq!(result.unwrap(), Some(2));
        });
    }

    #[test]
    fn recording_can_post_while_a_worker_holds_the_queue() {
        let queue = TranslationQueue::new();
        let recording = Arc::new(Recording::new(0));
        let observed = queue.changed.load(Acquire);
        let (posted, received) = mpsc::channel();
        std::thread::scope(|scope| {
            let guard = held(&queue.waiting);
            let worker_queue = &queue;
            let recording = recording.clone();
            scope.spawn(move || {
                worker_queue.post(recording, Priority::Recording);
                posted.send(()).unwrap();
            });
            let result = received.recv_timeout(std::time::Duration::from_secs(2));
            drop(guard);
            result.unwrap();
        });
        assert!(queue.wait_for_change(observed, false));
        let mut lists = queue.waiting_lists();
        assert!(Arc::ptr_eq(&lists.ready.pop_front().unwrap(), &recording));
        assert!(lists.ready.is_empty());
    }

    #[test]
    fn posted_lists_keep_culling_and_submission_priority() {
        let queue = TranslationQueue::new();
        let normal = Arc::new(Recording::new(0));
        let submitted = Arc::new(Recording::new(0));
        let producer = Arc::new(Recording::new(0));
        queue.post(normal.clone(), Priority::Recording);
        queue.post(submitted.clone(), Priority::Submitted);
        queue.post(producer.clone(), Priority::CullProducer);

        let mut lists = queue.waiting_lists();
        assert!(Arc::ptr_eq(&queue.take_urgent(&mut lists).unwrap(), &producer));
        assert!(Arc::ptr_eq(&queue.take_urgent(&mut lists).unwrap(), &submitted));
        assert_eq!(queue.urgent_count.load(Relaxed), 0);
        assert!(Arc::ptr_eq(&lists.ready.pop_front().unwrap(), &normal));
    }

    #[test]
    fn culling_promotion_reorders_already_submitted_parts_without_counting_them_twice() {
        let queue = TranslationQueue::new();
        let earlier = Arc::new(Recording::new(0));
        let root = Arc::new(Recording::new(0));
        let part = Arc::new(Recording::new(0));
        queue.post(earlier.clone(), Priority::Submitted);
        queue.post(root.clone(), Priority::Submitted);
        queue.post(part.clone(), Priority::Submitted);
        let mut lists = queue.waiting_lists();

        queue.prefer_cull(&mut lists, &part, true);
        queue.prefer_cull(&mut lists, &root, true);
        assert_eq!(queue.urgent_count.load(Relaxed), 3);
        for expected in [&root, &part, &earlier] {
            assert!(Arc::ptr_eq(&queue.take_urgent(&mut lists).unwrap(), expected));
        }
        assert_eq!(queue.urgent_count.load(Relaxed), 0);
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// What the words of a stream set, followed as a split part begins from,
    /// is what the same calls set directly.
    #[test]
    fn following_a_stream_gives_what_the_title_set() {
        use crate::draw::checkpoint::TitleShadow;
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(RESET, &[0x1000]);
        f.put(Plain::SET_PIPELINE as u64, &[0x2000]);
        f.put(Plain::GRAPHICS_TABLE as u64, &[2, 0xabc0]);
        f.put(Plain::COMPUTE_VIEW as u64, &[1, 0x5000]);
        f.put(Plain::GRAPHICS_CONSTANT as u64, &[0, 7, 3]);
        f.put_with(GRAPHICS_CONSTANTS, &[1 | 2 << 32, 3], &[bytes_of([4u32, 5, 6].as_ptr(), 3)]);
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.put(Plain::STENCIL_REF as u64, &[9]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(VERTEX_BUFFERS, &[3 | 1 << 32, 0], &[]);
        let words = std::mem::take(&mut f.words);

        let mut followed = TitleShadow::default();
        follow_words(&words, &mut followed);

        let mut direct = TitleShadow::default();
        direct.reset(0x1000);
        direct.set_pipeline(0x2000);
        direct.set_table(false, 2, 0xabc0);
        direct.set_view(true, 1, 0x5000);
        direct.set_constants(false, 0, &[7], 3);
        direct.set_constants(false, 1, &[4, 5, 6], 2);
        direct.set_topology(4);
        direct.set_stencil_ref(9);
        // SAFETY: plain data of the same layout.
        direct.set_viewports(&[unsafe { std::mem::transmute::<[f32; 6], D3D12_VIEWPORT>(viewport) }]);
        direct.set_vertex_buffers(3, None, 1);
        assert_eq!(followed.digest(), direct.digest());

        // A call left out is told apart: the stream without its last two
        // (the viewports, 5 words, and the vertex buffers cleared, 3 words).
        let mut short = TitleShadow::default();
        follow_words(&words[..words.len() - 8], &mut short);
        assert_ne!(short.digest(), direct.digest());
    }

    /// Once a recording is split, what the title hands over goes to its last
    /// part, not to the part before it.
    #[test]
    fn hand_over_goes_to_the_last_part() {
        let first = Arc::new(Recording::new(0));
        let second = Arc::new(Recording::new(0));
        let third = Arc::new(Recording::new(0));
        held(&first.inner).child = Some(second.clone());
        held(&second.inner).child = Some(third.clone());
        // Already scheduled, so no new work is posted.
        for r in [&first, &second, &third] {
            held(&r.inner).scheduled = true;
        }
        let mut f = Front::default();
        f.recording = Some(first.clone());
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.hand_over();
        assert!(held(&first.inner).chunks.is_empty());
        assert!(held(&second.inner).chunks.is_empty());
        assert_eq!(held(&third.inner).chunks.len(), 1);
        assert_eq!(held(&third.inner).queued_cost, 1);
        let later: Vec<_> = first.later_parts().iter().map(Arc::as_ptr).collect();
        assert_eq!(later, [Arc::as_ptr(&second), Arc::as_ptr(&third)]);
        f.recording = None;
    }

    #[test]
    fn weighted_cut_balances_expensive_tail_and_needs_a_checkpoint() {
        let costs = [128, 128, 128, 768, 768];
        let queued = costs.iter().sum();
        let cut = |has_checkpoint: fn(usize) -> bool| weighted_cut(costs.into_iter(), 128, queued, 1024, has_checkpoint);
        assert_eq!(cut(|_| true), Some(4));
        assert_eq!(cut(|at| at != 4), Some(3));
        assert_eq!(cut(|_| false), None);
        assert_eq!(weighted_cut([100, 1].into_iter(), 128, 101, 128, |_| true), None);
        assert!(command_cost(Plain::EXECUTE_INDIRECT as u64) > command_cost(Plain::DRAW_INDEXED as u64));
        assert!(command_cost(Plain::DRAW_INDEXED as u64) > command_cost(Plain::GRAPHICS_TABLE as u64));
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        slot[1] = 99;
        assert_eq!(slot[1], 99);
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }

    /// R2 / M4: `Recording::on_done` invokes immediately if already done, or
    /// once translation completes; `claim_prep` succeeds at most once.
    #[test]
    fn recording_on_done_and_claim_prep() {
        let rec = Arc::new(Recording::new(0));
        assert!(rec.claim_prep());
        assert!(!rec.claim_prep(), "second claim on the same recording must fail");

        let fired = Arc::new(AtomicU64::new(0));
        let f1 = fired.clone();
        rec.on_done(move || {
            f1.fetch_add(1, Relaxed);
        });
        assert_eq!(fired.load(Relaxed), 0);

        // Simulate translation completion.
        let callbacks = {
            let mut inner = held(&rec.inner);
            inner.closed = true;
            rec.done.store(true, Release);
            std::mem::take(&mut inner.on_done)
        };
        for cb in callbacks {
            cb();
        }
        assert_eq!(fired.load(Relaxed), 1);

        // Registering after completion fires immediately on the caller thread.
        let f2 = fired.clone();
        rec.on_done(move || {
            f2.fetch_add(10, Relaxed);
        });
        assert_eq!(fired.load(Relaxed), 11);
    }
}
