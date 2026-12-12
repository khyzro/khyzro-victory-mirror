//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(super) const fn own() -> bool {
    true
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    short(at, len)
}

/// Title bytes merged under flights' writes (`Shadow::merge_under_writes`) go
/// in by whole words so they dispatch as pairs instead of single-byte copies.
pub(crate) const fn words_under() -> bool {
    true
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let code = compile(SCATTER, windows::core::s!("main"), windows::core::s!("cs_5_1")).ok()?;
        // SAFETY: the code lives through the calls; the root signature is
        // inside it.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).ok()?;
            let pso: ID3D12PipelineState = host
                .device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .ok()?;
            name(&pso, || "victory: changed words sent to the card".into());
            Some(Pass { root, pso })
        }
    })
    .as_ref()
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    /// When its submission came back (`crate::host::now_ms`).
    used: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

// Observed RT submission sizes. At most 448 MiB of dedicated idle backing.
const LARGE_SIZES: [u64; 3] = [64 << 20, 128 << 20, 256 << 20];
static LARGE_SPARE: Mutex<[Option<Memory>; LARGE_SIZES.len()]> = Mutex::new([const { None }; LARGE_SIZES.len()]);

fn large_reserve_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let native = victory_core::config::native_1440p60_defaults();
        let requested = victory_core::env::var_os("VICTORY_SEND_LARGE_RESERVE");
        let on = !on_card()
            && !crate::residency::limited_host_ram()
            && requested.as_deref().map_or(native, |value| value != "0");
        if on {
            let source = if requested.is_some() { "environment" } else { "profile" };
            tracing::info!(
                target: "victory::send_snapshot",
                source,
                "large send snapshot reserve enabled (64/128/256 MiB)"
            );
        }
        on
    })
}

fn large_reserve_slot(size: u64) -> Option<usize> {
    LARGE_SIZES.iter().position(|&candidate| candidate == size)
}

fn reserve_under_pressure() -> bool {
    crate::commit::pressed() || crate::residency::pressured()
}

/// At most this much is kept (of the card's memory, with [`on_card`]).
fn kept() -> u64 {
    if on_card() { 64 << 20 } else { 128 << 20 }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_SEND_BAR").is_some_and(|v| v == "1"))
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    // Keep the allocation class deterministic so a small send cannot take
    // the backing needed by the next large, already-translated submission.
    let allocation = size.max(8 << 20).next_power_of_two();
    if let Some(slot) = large_reserve_slot(allocation) && large_reserve_on() {
        let spare = LARGE_SPARE.lock().unwrap_or_else(|e| e.into_inner())[slot].take();
        if let Some(spare) = spare {
            #[cfg(feature = "diagnostics")]
            crate::timeline::told("send snapshot: large reserve hit", size as usize, allocation);
            return Some(spare);
        }
        #[cfg(feature = "diagnostics")]
        crate::timeline::told("send snapshot: large reserve miss", size as usize, allocation);
    }
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    // By doubles, so that the next of about this size finds it: what
    // submissions send differs from frame to frame.
    make_memory(host, size, allocation)
}

fn make_memory(host: &Host, requested: u64, size: u64) -> Option<Memory> {
    let mut allocating = crate::timeline::span("send snapshot: allocate and map upload buffer");
    allocating.args(requested, size);
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => host.upload_buffer(size)?,
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
        used: 0,
    })
}

/// Move the driver allocation and residency wait out of the first large
/// submission. Keep one buffer of each observed class for that use.
pub(super) fn prime_large_reserve(host: &Host) {
    if !large_reserve_on() {
        return;
    }
    for (slot, size) in LARGE_SIZES.into_iter().enumerate() {
        if reserve_under_pressure() {
            break;
        }
        let buffer = make_memory(host, size, size);
        tracing::info!(target: "victory::send_snapshot", bytes = size, ready = buffer.is_some(), "startup send snapshot reserve");
        LARGE_SPARE.lock().unwrap_or_else(|e| e.into_inner())[slot] = buffer;
    }
}

/// The submission has run.
pub(super) fn give_back(mut memory: Memory) {
    memory.used = super::now_ms();
    if let Some(slot) = large_reserve_slot(memory.size) && large_reserve_on() && !reserve_under_pressure() {
        let mut reserve = LARGE_SPARE.lock().unwrap_or_else(|e| e.into_inner());
        if reserve[slot].is_none() {
            reserve[slot] = Some(memory);
            return;
        }
    }
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Lets go of memory no submission used for a while, past 64 MB of it
/// (`crate::vram::trim_idle`): a submission that sends more than 256 MB leaves
/// a buffer of 512 MB behind, kept for the run before.
pub(super) fn trim() {
    if large_reserve_on() && reserve_under_pressure() {
        let gone = std::mem::take(&mut *LARGE_SPARE.lock().unwrap_or_else(|e| e.into_inner()));
        for memory in gone.into_iter().flatten() {
            crate::vram::TRIMMED[1].fetch_add(memory.size, Ordering::Relaxed);
        }
    }
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    let now = super::now_ms();
    let things: Vec<(u64, u64)> = spare.iter().map(|m| (m.size, now.saturating_sub(m.used))).collect();
    let mut go = crate::vram::idle_beyond(&things, 32 << 20);
    go.sort_unstable_by_key(|&i| std::cmp::Reverse(i));
    for i in go {
        // (Not in use: its submission ran.)
        let gone = spare.remove(i);
        crate::vram::TRIMMED[usize::from(!on_card())].fetch_add(gone.size, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
    /// Bytes of memory used.
    used: u64,
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    // Runs of whole words of the copy: only those are pairs. (A byte beside
    // them in a word may be the card's.)
    let short = |&(a, b): &(usize, usize)| short(a, b - a);
    let mut at = 0u64;
    let mut copies = Vec::with_capacity(dirty.len());
    for (_, ranges) in dirty {
        let mut runs = Vec::new();
        for &(a, b) in ranges.iter().filter(|r| !short(r)) {
            runs.push((a, at, b - a));
            at += ((b - a) as u64).next_multiple_of(16);
        }
        let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    if at == 0 {
        return None;
    }
    let memory = memory(host, at)?;
    let mut moves: Vec<(usize, usize, usize)> = Vec::new();
    let mut work: Vec<(usize, &[(usize, usize)], usize)> = Vec::new();
    for ((shadow, ranges), copy) in dirty.iter().zip(&copies) {
        let from = shadow.card_data() as usize;
        moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, memory.data + to as usize, n)));
        // (80,000 runs of some words a frame: in pieces of work.)
        let mut to = memory.data + copy.pairs.0 as usize;
        for ranges in ranges.chunks(RUNS_AT_A_TIME) {
            let words: usize = ranges.iter().filter(|r| short(r)).map(|r| (r.1 - r.0) / 4).sum();
            if words > 0 {
                work.push((from, ranges, to));
                to += words * 8;
            }
        }
    }
    let one = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|r| short(r)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's mapping (its CPU side, which
                // the thread that asked, and waits, alone writes in these
                // ranges) and inside the memory, which has room for every
                // pair, a piece of work's behind the last one's.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    crate::land::each_under(work.len(), &one);
    STATS[0].fetch_add(moves.iter().map(|m| m.2 as u64).sum(), Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    STATS[2].fetch_add(copies.iter().map(|c| u64::from(c.pairs.1)).sum(), Ordering::Relaxed);
    crate::shadow::copy_all(moves);
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own { memory, copies, used: at })
}

impl Own {
    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, Vec<(usize, usize)>)],
        looked: impl Fn(&Shadow) -> bool,
        from: Option<&ID3D12Resource>,
    ) {
        // (With `crate::host::upq`: a copy of the memory in the card's.)
        let source = from.unwrap_or(&self.memory.buffer);
        #[cfg(feature = "diagnostics")]
        crate::memory::name_rt_state(source, || "RT shadow upload compute source".into());
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        // Multiple chunks of a reserved arena share one underlying `ID3D12Resource`,
        // so track transitions per unique resource pointer to avoid duplicate barriers.
        let mut by_buf: Vec<(*mut std::ffi::c_void, &ID3D12Resource, bool, bool, bool)> = Vec::new();
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            let card_off = shadow.card_offset();
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, card_off + a as u64, source, from, n as u64) };
            }
            let has_dest = looked(shadow) || !copy.runs.is_empty();
            let has_pairs = copy.pairs.1 > 0;
            let hashed = shadow.card_sides().is_some_and(|(_, before, _)| before.is_some())
                && (!copy.runs.is_empty() || has_pairs);
            let raw = shadow.buffer.as_raw();
            if let Some(entry) = by_buf.iter_mut().find(|e| e.0 == raw) {
                entry.2 |= has_dest;
                entry.3 |= has_pairs;
                entry.4 |= hashed;
            } else {
                by_buf.push((raw, &shadow.buffer, has_dest, has_pairs, hashed));
            }
        }
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for &(_, buffer, has_dest, has_pairs, hashed) in &by_buf {
            let mut state = has_dest.then_some(dest);
            if has_pairs {
                if let Some(was) = state {
                    first.push(transition(buffer, was, write));
                }
                state = Some(write);
            }
            if let Some(was) = state
                && (hashed || has_pairs)
            {
                last.push(transition(buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                list.ResourceBarrier(&first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, source.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer.GetGPUVirtualAddress() + shadow.card_offset());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                list.ResourceBarrier(&last);
            }
        }
    }

    /// The memory and the bytes of it used.
    pub(super) fn source(&self) -> (&ID3D12Resource, u64) {
        (&self.memory.buffer, self.used)
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.memory
    }
}
