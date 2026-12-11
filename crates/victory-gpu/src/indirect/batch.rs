//! Clamps of many executions in one pass: the arguments of every indirect
//! execution between two points where they may change are bounded together,
//! at the first of them.
//!
//! The executions that come after it are not known yet when the pass is
//! recorded, so it reads what to clamp from a table of jobs in upload
//! memory, which the CPU goes on filling while the list is recorded: the
//! pass is as wide as the table and its threads past the count do nothing.
//! An execution that asks for a record already in the table (the title's
//! tile classes) reads the same clamped one.
//!
//! What the records charge the list's budget is as for records clamped
//! alone, times the executions that read them.
//!
//! These switches change the pass's shape ([`Shape`]) while preserving the bounds:
//!
//! - `VICTORY_CLAMP_SCAN=1`: one group charges the budget with a prefix sum
//!   of its records' costs, and the budget's words are read with the table,
//!   not after it. The pass of 256 jobs in groups of 64 waited, one after
//!   the other, for the table's count (upload memory, across the bus), then
//!   for the job, then for the records, then for an atomic read of the
//!   budget and a compare and swap per group: some five trips to memory
//!   between two full waits, 218 times a frame in capture-2 (1.26 ms of the
//!   card's time and the waits around it, docs/card-time.md). Here the count
//!   and the job are read at once and the budget beside them: two trips.
//!   The passes of a list are ordered by the full waits before each, so the
//!   budget is read and written plainly. A record that does not fit takes
//!   the rest (`VICTORY_INDIRECT_REST=0` keeps the passes of 64). Replayed
//!   (`--clamp-scan`): 0.7-1.1 ms of the frame.
//! - `VICTORY_INDIRECT_BATCH_WIDE=1`: tables of 1,024 jobs read from up to 8
//!   host copies, where 256 and 4 ended batches with nothing of the title
//!   between them: in capture-2 24 of the 218 passes followed a full table
//!   and 7 a fifth source. Replayed without the 30 passes it saves
//!   (`--join-clamps`): 0.8 ms.
//! - `VICTORY_CLAMP_COMPACT_SCAN=1`: with the scan enabled, a 64-thread group
//!   processes only occupied tiles without changing the budget or the points
//!   where argument snapshots are taken.

use windows::Win32::Graphics::Direct3D12::*;

use super::{Clamp, uav_barrier};
use crate::host::transition;

/// The jobs of a pass of the default shape.
pub const JOBS: u32 = 256;
/// The jobs of a wide one (`VICTORY_INDIRECT_BATCH_WIDE=1`).
pub const WIDE_JOBS: u32 = 1024;
/// The bytes of a default table in upload memory: the count, then the jobs.
#[cfg(test)]
pub const TABLE: u64 = table_bytes(JOBS);
/// The bytes of a clamped record's place in the scratch buffer.
pub const SLOT: u32 = 32;
/// Count is beyond all five possible argument words and inside the slot.
pub const COUNT_OFFSET: u32 = SLOT - 4;

#[cfg(feature = "diagnostics")]
pub(crate) static COMBINED_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "diagnostics")]
pub(crate) static KEPT_AFTER_COPY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
static ENDED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
static PRIVATE_SOURCE_REUSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
static SEALED_SOURCE_OPENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn opened_sealed_source() {
    SEALED_SOURCE_OPENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
static LOOKAHEAD_SOURCE_EVENTS: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
pub(crate) fn clamp_lookahead_event(event: usize) {
    LOOKAHEAD_SOURCE_EVENTS[event].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
static BOUND_SOURCE_PROOF: [std::sync::atomic::AtomicU64; 13] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
static AUDITED_INDIRECT_PRODUCERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
pub(crate) fn audited_indirect_producer() {
    AUDITED_INDIRECT_PRODUCERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
static SOURCE_PREDICTIONS: [std::sync::atomic::AtomicU64; 7] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 7];

#[cfg(feature = "diagnostics")]
pub(crate) enum End {
    Producer,
    Sources,
    Records,
}

#[cfg(feature = "diagnostics")]
pub(crate) fn ended(reason: End) {
    ENDED[reason as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn log_ends(frames: f64) {
    super::log_selective(frames);
    super::log_mesh_only(frames);
    super::log_mesh_clamp(frames);
    super::log_terrain_producer(frames);
    let [producers, sources, records] = ENDED.each_ref().map(|count| count.swap(0, std::sync::atomic::Ordering::Relaxed));
    if producers + sources + records > 0 {
        tracing::info!(target: "victory::passes", frames, producers, sources, records, "indirect clamp batch ends");
    }
    let reused = PRIVATE_SOURCE_REUSES.swap(0, std::sync::atomic::Ordering::Relaxed);
    if reused != 0 {
        tracing::info!(target: "victory::passes", frames, reused, "indirect clamp private source waits reused");
    }
    let sealed = SEALED_SOURCE_OPENS.swap(0, std::sync::atomic::Ordering::Relaxed);
    if sealed != 0 {
        tracing::info!(target: "victory::passes", frames, sealed, "indirect clamp sealed source batches");
    }
    let [used_one, used_two, fallbacks] = LOOKAHEAD_SOURCE_EVENTS.each_ref()
        .map(|counter| counter.swap(0, std::sync::atomic::Ordering::Relaxed));
    if used_one + used_two + fallbacks != 0 {
        tracing::info!(target: "victory::passes", frames, used_one, used_two, fallbacks,
            "indirect clamp closed lookahead sources");
    }
    let [bound_reused, no_anchor, has_writer, mapping_changed, window, in_place, shared_view, unsupported_queue,
        placed_reused, placed_source_unknown, placed_writer_unknown, placed_no_anchor, placed_written] =
        BOUND_SOURCE_PROOF.each_ref().map(|counter| counter.swap(0, std::sync::atomic::Ordering::Relaxed));
    let audited_indirect = AUDITED_INDIRECT_PRODUCERS.swap(0, std::sync::atomic::Ordering::Relaxed);
    let bound_missed = no_anchor + has_writer + mapping_changed + unsupported_queue;
    let ownership_uncertain = window + in_place + shared_view;
    if bound_missed + bound_reused + ownership_uncertain + audited_indirect != 0 {
        tracing::info!(target: "victory::passes", frames, bound_missed, bound_reused, audited_indirect,
            no_anchor, has_writer, mapping_changed, unsupported_queue, ownership_uncertain,
            window, in_place, shared_view, "indirect clamp bound source wait reuse");
    }
    if placed_reused + placed_source_unknown + placed_writer_unknown + placed_no_anchor + placed_written != 0 {
        tracing::info!(target: "victory::passes", frames, placed_reused, placed_source_unknown,
            placed_writer_unknown, placed_no_anchor, placed_written, "indirect clamp placed source wait reuse");
    }
    let [one, two, many, eligible, matched_one, matched_two, missed] = SOURCE_PREDICTIONS.each_ref()
        .map(|counter| counter.swap(0, std::sync::atomic::Ordering::Relaxed));
    if one + two + many != 0 {
        tracing::info!(target: "victory::passes", frames, one, two, many, eligible,
            matched_one, matched_two, missed, "indirect clamp argument source census");
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn kept_after_copy() {
    KEPT_AFTER_COPY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn skip_empty() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_INDIRECT_BATCH_COUNT").is_none_or(|v| v != "0"))
}

pub(crate) fn measure_empty() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    cfg!(feature = "diagnostics")
        && *ON.get_or_init(|| victory_core::env::var_os("VICTORY_INDIRECT_BATCH_NOTES").is_some_and(|v| v == "1"))
}
/// The source buffers a pass of the default shape can read.
pub const SOURCES: usize = 4;
/// The sources of the wide shape.
pub const WIDE_SOURCES: usize = 8;
/// The job record uses four bits for the source index.
pub const MOST_SOURCES: usize = 16;
/// The most executions charged by one job: the most a record costs (2^26)
/// as often still fits 32 bits.
pub const TIMES: u32 = 31;

/// The bytes of a table of `jobs` jobs.
pub const fn table_bytes(jobs: u32) -> u64 {
    16 + 16 * jobs as u64
}

/// What a pass looks like: its jobs, the sources it reads, and how it charges
/// the budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub jobs: u32,
    pub sources: usize,
    /// One group, with a prefix sum ([`SCAN_BODY`]); else groups of 64.
    pub scan: bool,
}

impl Shape {
    /// The shape lists were recorded with before the switches.
    pub const OLD: Shape = Shape { jobs: JOBS, sources: SOURCES, scan: false };

    /// The shape this run's passes have (`VICTORY_CLAMP_SCAN`,
    /// `VICTORY_INDIRECT_BATCH_WIDE`).
    pub fn current() -> Shape {
        static SHAPE: std::sync::OnceLock<Shape> = std::sync::OnceLock::new();
        *SHAPE.get_or_init(|| {
            let on = |name: &str| victory_core::env::var_os(name).is_some_and(|v| v == "1");
            let epoch = on("VICTORY_CLAMP_EPOCH");
            let wide = epoch || on("VICTORY_INDIRECT_BATCH_WIDE");
            let scan = on("VICTORY_CLAMP_SCAN") && super::rest() == 1;
            let sources = if epoch { MOST_SOURCES } else if wide { WIDE_SOURCES } else { SOURCES };
            let shape = Shape { jobs: if wide { WIDE_JOBS } else { JOBS }, sources, scan };
            if shape != Shape::OLD {
                tracing::info!(
                    jobs = shape.jobs,
                    sources = shape.sources,
                    scan = shape.scan,
                    epoch,
                    "batched argument clamps: source count and dispatch shape"
                );
            }
            shape
        })
    }

    /// The bytes of its table.
    pub fn table(&self) -> u64 {
        table_bytes(self.jobs)
    }

    /// The groups the pass is dispatched with.
    pub fn groups(&self) -> u32 {
        if self.scan { 1 } else { self.jobs.div_ceil(64) }
    }

    /// Its HLSL.
    pub fn source(&self) -> String {
        self.source_for(false)
    }

    pub(crate) fn source_for(&self, notes: bool) -> String {
        self.source_for_scan(notes, crate::switch::on("VICTORY_CLAMP_COMPACT_SCAN"))
    }

    pub(super) fn source_for_scan(&self, notes: bool, compact: bool) -> String {
        let n = self.sources;
        let srvs: Vec<String> = (0..=n).map(|i| format!("SRV(t{i})")).collect();
        let mut s = format!("#define RS \"{}, UAV(u0), UAV(u1)\"\n#define JOBS {}u\n", srvs.join(", "), self.jobs);
        s += &format!("#define COUNT_OFFSET {COUNT_OFFSET}u\n#define BATCH_NOTES {}\n", u8::from(notes));
        s += &format!("#define VECTOR_RECORDS {}\n", u8::from(crate::toggled!("VICTORY_CLAMP_VECTORS")));
        for i in 0..n {
            s += &format!("ByteAddressBuffer src{i} : register(t{i});\n");
        }
        s += &format!(
            "// The count, dispatch dimensions, then per job: source (bits 0-3), kind\n\
             // (4-7), words (8-11) and the executions that read it (16-31); the\n\
             // record's offset in the source; its place in the scratch buffer; nothing.\n\
             ByteAddressBuffer jobs : register(t{n});\n"
        );
        s += "#if VECTOR_RECORDS\n";
        s += VECTOR_LOAD;
        s += "void load_record(uint source, uint at, uint words, inout uint record[5]) {\n    switch (source) {\n";
        for i in 0..n - 1 {
            s += &format!("    case {i}: read_record(src{i}, at, words, record); break;\n");
        }
        s += &format!("    default: read_record(src{}, at, words, record); break;\n    }}\n}}\n#endif\n", n - 1);
        s += "#if !VECTOR_RECORDS || (FAST_MESH_ARGS && ONE_DIM)\n";
        s += "uint load(uint source, uint at) {\n";
        for i in 0..n - 1 {
            s += &format!("    if (source == {i}) return src{i}.Load(at);\n");
        }
        s += &format!("    return src{}.Load(at);\n}}\n#endif\n", n - 1);
        s += LOAD_ARGS;
        s += OUT;
        s += STORE;
        s += BOUND;
        s += if !self.scan {
            BODY
        } else if compact {
            COMPACT_SCAN_BODY
        } else {
            SCAN_BODY
        };
        s
    }
}

/// The pass of the default shape, as lists were recorded with it.
#[cfg(test)]
pub fn old_source() -> String {
    Shape::OLD.source()
}

/// What a record of `kind` becomes and costs, as the clamp of one
/// execution (`super::SOURCE`) bounds them: `record`, `kind` and `words`
/// set, `cost` and `asked` out.
const BOUND: &str = r#"
static const uint BUDGET = 1u << 27;
static const uint GROUPS = 1u << 20;
void bound(uint kind, inout uint record[5], out uint cost, out uint asked) {
    cost = 0;
    asked = 0;
    if (kind <= 1) {
        if (record[0] >= 1u << 23) {
            record[0] = 0;
            record[1] = 0;
        }
        record[1] = min(record[1], (1u << 26) / max(record[0], 1u));
        cost = record[0] * record[1];
    } else if (kind == 2) {
        uint3 g = uint3(record[0], record[1], record[2]);
        g = min(g, uint3(g.x <= WIDEST ? WIDEST : 65535u, 65535u, 65535u));
        if ((g.y != 0 && g.x > GROUPS / g.y) || (g.z != 0 && g.x * g.y > GROUPS / g.z)) {
            g = uint3(0, 0, 0);
        }
        cost = g.x * g.y * g.z * 64u;
        record[0] = g.x;
        record[1] = g.y;
        record[2] = g.z;
    } else {
        if (record[0] > 65535u) {
            record[0] = 0;
            record[1] = 0;
            record[2] = 0;
        }
        asked = record[0];
#if FAST_MESH_ARGS && ONE_DIM
        if (record[0] != 0) {
            record[1] = 1u;
            record[2] = 1u;
            cost = record[0] << 7;
            return;
        }
#endif
        // The counts after the first mean nothing (`super::one_dim`).
        bool one = ONE_DIM && record[0] > 0;
        record[1] = one ? 1u : min(record[1], 1u);
        record[2] = one ? 1u : min(record[2], 1u);
        cost = record[0] * record[1] * record[2] * 128u;
    }
}
"#;

/// The views the passes write.
const OUT: &str = r#"
RWByteAddressBuffer dst_args : register(u0);
RWByteAddressBuffer budget : register(u1);
"#;

const VECTOR_LOAD: &str = r#"
void read_record(ByteAddressBuffer source, uint at, uint words, inout uint record[5]) {
    if (words >= 4) {
        uint4 value = source.Load4(at);
        record[0] = value.x;
        record[1] = value.y;
        record[2] = value.z;
        record[3] = value.w;
        if (words == 5) record[4] = source.Load(at + 16);
    } else if (words == 3) {
        uint3 value = source.Load3(at);
        record[0] = value.x;
        record[1] = value.y;
        record[2] = value.z;
    } else {
        for (uint i = 0; i < words; i++) record[i] = source.Load(at + i * 4);
    }
}
"#;

const LOAD_ARGS: &str = r#"
void load_args(uint kind, uint source, uint at, uint words, inout uint record[5]) {
#if FAST_MESH_ARGS && ONE_DIM
    if (kind == 10u && words == 3u) {
        record[0] = load(source, at);
        // The baseline keeps saturated Y/Z bytes when X is zero. Positive
        // X values use synthesized Y/Z; invalid X values clear all counts.
        if (record[0] == 0) {
            record[1] = load(source, at + 4);
            record[2] = load(source, at + 8);
        }
        return;
    }
#endif
#if VECTOR_RECORDS
    load_record(source, at, words, record);
#else
    for (uint w = 0; w < words; w++) record[w] = load(source, at + w * 4);
#endif
}
"#;

const STORE: &str = r#"
void store_record(uint at, uint words, uint record[5]) {
#if VECTOR_RECORDS
    if (words >= 4) {
        dst_args.Store4(at, uint4(record[0], record[1], record[2], record[3]));
        if (words == 5) dst_args.Store(at + 16, record[4]);
        return;
    }
    if (words == 3) {
        dst_args.Store3(at, uint3(record[0], record[1], record[2]));
        return;
    }
#endif
    for (uint i = 0; i < words; i++) dst_args.Store(at + i * 4, record[i]);
}
"#;

/// Groups of 64, each charging the budget with a compare and swap (after
/// [`OUT`] and [`BOUND`]).
const BODY: &str = r#"
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint count = jobs.Load(0);
    bool active = id.x < count;
    uint4 job = uint4(0, 0, 0, 0);
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = 0;
    uint words = 0;
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
    }
    if (active) {
        job = jobs.Load4(16 + id.x * 16);
        kind = (job.x >> 4) & 15;
        words = min((job.x >> 8) & 15, 5);
        load_args(kind, job.x & 15, job.y, words, record);
        bound(kind, record, cost, asked);
        cost *= job.x >> 16;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && kind > 2) {
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    uint first = id.x - gi;
    uint n = count > first ? min(64u, count - first) : 0u;
    if (gi == 0 && n > 0) {
        uint before;
        budget.InterlockedOr(0, 0, before);
        [allow_uav_condition]
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next < c) ? (REST ? BUDGET : next) : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            budget.InterlockedCompareExchange(0, before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        uint refused = 0;
        uint biggest = 0;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at < c) ? (REST ? BUDGET : at) : (at + c);
                refused += 1 - fit;
                biggest = max(biggest, c);
            }
            fits[k] = fit;
        }
        // Diagnostics: the records that run empty for want of budget, and
        // the largest cost there was (small ones are not told).
        uint told;
        if (refused > 0) {
            budget.InterlockedAdd(12, refused, told);
        }
        if (biggest >= (1u << 22)) {
            budget.InterlockedMax(16, biggest, told);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0 && all_asked > 0) {
        uint was;
        budget.InterlockedMax(4, largest_asked, was);
        budget.InterlockedAdd(8, all_asked, was);
    }
    if (!active) {
        return;
    }
    if (fits[gi] == 0) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    store_record(job.z, words, record);
    uint has_work = record[0] != 0 && record[1] != 0 && (kind <= 1 || record[2] != 0);
    dst_args.Store(job.z + COUNT_OFFSET, has_work);
#if BATCH_NOTES
    uint ignored;
    uint executions = job.x >> 16;
    if (has_work == 0) budget.InterlockedAdd(20, executions, ignored);
    budget.InterlockedAdd(24, executions, ignored);
#endif
}
"#;

/// One dispatch per producer interval, with a small group walking the live
/// records in order. The list's work budget uses the same ordered saturation
/// as SCAN_BODY. Small batches need just two full-group synchronizations.
const COMPACT_SCAN_BODY: &str = r#"
#define TILE 64u
groupshared uint costs[TILE];
groupshared uint asked_groups[TILE];
groupshared uint fits[TILE];
[RootSignature(RS)]
[numthreads(TILE, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex) {
    if (group.x != 0) return;
    uint count = min(jobs.Load(0), JOBS);
    uint4 before = uint4(0, 0, 0, 0);
    uint4 total = uint4(0, 0, 0, 0);
    uint old_biggest = 0;
    uint biggest = 0;
    if (lane == 0) {
        before = budget.Load4(0);
        total = before;
        old_biggest = budget.Load(16);
        biggest = old_biggest;
    }
    [loop]
    for (uint first = 0; first < count; first += TILE) {
        uint live = min(count - first, TILE);
        uint4 job = uint4(0, 0, 0, 0);
        uint record[5] = {0, 0, 0, 0, 0};
        uint cost = 0;
        uint asked = 0;
        uint kind = 0;
        uint words = 0;
        if (lane < live) {
            job = jobs.Load4(16 + (first + lane) * 16);
            kind = (job.x >> 4) & 15;
            words = min((job.x >> 8) & 15, 5);
            load_args(kind, job.x & 15, job.y, words, record);
            bound(kind, record, cost, asked);
            cost *= job.x >> 16;
        }
        costs[lane] = cost;
        asked_groups[lane] = asked;
        GroupMemoryBarrierWithGroupSync();
        if (lane == 0) {
            [loop]
            for (uint i = 0; i < live; i++) {
                uint work = costs[i];
                uint groups = asked_groups[i];
                bool fit = work <= BUDGET - total.x;
                fits[i] = fit;
                total.x = fit ? total.x + work : BUDGET;
                total.y = max(total.y, groups);
                total.z += min(groups, 1u << 24);
                total.w += !fit;
                biggest = max(biggest, work);
            }
        }
        GroupMemoryBarrierWithGroupSync();
        if (lane < live) {
            if (fits[lane] == 0) {
                record[0] = 0;
                record[1] = 0;
                if (kind > 1) record[2] = 0;
            }
            store_record(job.z, words, record);
            uint has_work = record[0] != 0 && record[1] != 0 && (kind <= 1 || record[2] != 0);
            dst_args.Store(job.z + COUNT_OFFSET, has_work);
#if BATCH_NOTES
            uint ignored;
            if (has_work == 0) budget.InterlockedAdd(20, job.x >> 16, ignored);
            budget.InterlockedAdd(24, job.x >> 16, ignored);
#endif
        }
    }
    if (lane == 0) {
        if (any(total != before)) budget.Store4(0, total);
        if (biggest >= (1u << 22) && biggest > old_biggest) budget.Store(16, biggest);
    }
}
"#;

/// One group: a prefix sum of the costs says which records fit (after
/// [`OUT`] and [`BOUND`]). Sums saturate at `SAT`, one past the budget: two
/// of them still fit 32 bits.
const SCAN_BODY: &str = r#"
static const uint SAT = BUDGET + 1u;
groupshared uint sums[JOBS];
groupshared uint before_all;
groupshared uint largest_asked;
groupshared uint all_asked;
groupshared uint refused_all;
groupshared uint biggest_all;
[RootSignature(RS)]
[numthreads(JOBS, 1, 1)]
void main(uint3 group : SV_GroupID, uint gi : SV_GroupIndex) {
    // The count and the job at once (the table is JOBS jobs long, so the
    // job is there to read whatever the count), and the budget's words
    // beside them. One group charges: lists recorded for passes of groups
    // of 64 dispatch more, which do nothing.
    uint count = jobs.Load(0);
    uint4 job = jobs.Load4(16 + gi * 16);
    uint4 noted = uint4(0, 0, 0, 0);
    uint biggest_noted = 0;
    if (gi == 0) {
        noted = budget.Load4(0);
        biggest_noted = budget.Load(16);
        largest_asked = 0;
        all_asked = 0;
        refused_all = 0;
        biggest_all = 0;
    }
    bool active = group.x == 0 && gi < count;
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = (job.x >> 4) & 15;
    uint words = active ? min((job.x >> 8) & 15, 5) : 0;
    load_args(kind, job.x & 15, job.y, words, record);
    if (active) {
        bound(kind, record, cost, asked);
        cost *= job.x >> 16;
    }
    sums[gi] = min(cost, SAT);
    if (gi == 0) {
        before_all = noted.x;
    }
    GroupMemoryBarrierWithGroupSync();
    uint was;
    if (active && kind > 2) {
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    // Inclusive prefix sums, in lane order.
    [unroll]
    for (uint d = 1; d < JOBS; d <<= 1) {
        uint add = gi >= d ? sums[gi - d] : 0u;
        GroupMemoryBarrierWithGroupSync();
        sums[gi] = min(sums[gi] + add, SAT);
        GroupMemoryBarrierWithGroupSync();
    }
    uint before = before_all;
    // A record fits whole after those before it, or runs empty; the first
    // that does not fit takes the rest, so none with a cost after it fits.
    bool fit = cost == 0 || before + sums[gi] <= BUDGET;
    if (active && !fit) {
        InterlockedAdd(refused_all, 1u, was);
    }
    if (active && cost > 0) {
        InterlockedMax(biggest_all, cost, was);
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && group.x == 0) {
        uint total = sums[JOBS - 1];
        uint next = before + total > BUDGET ? BUDGET : before + total;
        // Diagnostics as the passes of 64 note them: the largest group count
        // a mesh record asked for and the groups asked in all; the records
        // refused; the largest cost, if 2^22 or more.
        uint4 now = uint4(next, noted.y, noted.z, noted.w + refused_all);
        if (all_asked > 0) {
            now.y = max(now.y, largest_asked);
            now.z += all_asked;
        }
        if (any(now != noted)) {
            budget.Store4(0, now);
        }
        if (biggest_all >= (1u << 22) && biggest_all > biggest_noted) {
            budget.Store(16, biggest_all);
        }
    }
    if (!active) {
        return;
    }
    if (!fit) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    store_record(job.z, words, record);
    uint has_work = record[0] != 0 && record[1] != 0 && (kind <= 1 || record[2] != 0);
    dst_args.Store(job.z + COUNT_OFFSET, has_work);
#if BATCH_NOTES
    uint ignored;
    uint executions = job.x >> 16;
    if (has_work == 0) budget.InterlockedAdd(20, executions, ignored);
    budget.InterlockedAdd(24, executions, ignored);
#endif
}
"#;

/// The words of a record of `kind` (PC argument numbering).
pub fn words(kind: u32) -> Option<u32> {
    super::min_stride(kind).map(|bytes| bytes / 4)
}

/// A job's first word.
pub fn job(source: u32, kind: u32, times: u32) -> u32 {
    source | (kind << 4) | (words(kind).unwrap_or(0) << 8) | (times << 16)
}

/// The jobs of a pass as the CPU fills them ([`Shape::source`]), and where it
/// keeps which record is where.
#[derive(Default)]
pub struct Table {
    /// The table in upload memory ([`table_bytes`] of `jobs` bytes).
    at: usize,
    /// The place of the first clamped record in the scratch buffer.
    base: u32,
    /// The jobs it has room for.
    jobs: u32,
    /// A scan covers the complete table in one group.
    single_group: bool,
    /// The host copies it can read, by number ([`crate::shadow::Shadow::id`];
    /// 0: none).
    sources: [u64; MOST_SOURCES],
    /// How many executions each job is charged for so far.
    times: Vec<u32>,
    /// The job of a record (source, offset, kind).
    known: std::collections::HashMap<(u32, u32, u32), u32>,
    #[cfg(feature = "diagnostics")]
    mesh_jobs: u32,
}

#[cfg(feature = "diagnostics")]
impl Drop for Table {
    fn drop(&mut self) {
        if self.mesh_jobs != 0 {
            super::note_mesh_clamp(true, self.mesh_jobs);
        }
    }
}

impl Table {
    /// A table of [`JOBS`] jobs at `at`, with no job yet.
    ///
    /// # Safety
    /// As [`Table::with_jobs`]'s.
    #[cfg(test)]
    pub unsafe fn new<const N: usize>(at: *mut u8, base: u32, sources: [u64; N]) -> Table {
        // SAFETY: the caller's.
        unsafe { Table::with_jobs(at, base, &sources, JOBS) }
    }

    /// A table of `jobs` jobs at `at` that names `sources` (at most
    /// [`MOST_SOURCES`]), with no job yet.
    ///
    /// # Safety
    /// `at` is [`table_bytes`] of `jobs` bytes of mapped upload memory,
    /// 4-byte aligned, that live until the list that reads them is recorded
    /// and is not run before.
    pub unsafe fn with_jobs(at: *mut u8, base: u32, sources: &[u64], jobs: u32) -> Table {
        // SAFETY: the caller's.
        unsafe {
            let header = at.cast::<u32>();
            header.write_volatile(0);
            header.add(1).write_volatile(0);
            header.add(2).write_volatile(1);
            header.add(3).write_volatile(1);
        }
        let mut named = [0; MOST_SOURCES];
        for (to, from) in named.iter_mut().zip(sources) {
            *to = *from;
        }
        Table {
            at: at as usize,
            base,
            jobs,
            single_group: false,
            sources: named,
            times: Vec::new(),
            known: Default::default(),
            #[cfg(feature = "diagnostics")]
            mesh_jobs: 0,
        }
    }

    pub(crate) fn single_group(&mut self, enabled: bool) {
        debug_assert!(self.times.is_empty());
        self.single_group = enabled;
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn count_source_prediction(&self, predicted: Option<[u64; 2]>) {
        use std::sync::atomic::Ordering::Relaxed;
        let source_mask = self.known.keys().fold(0u16, |mask, &(source, _, _)| mask | (1 << source));
        let source_count = source_mask.count_ones() as usize;
        if source_count == 0 { return; }
        SOURCE_PREDICTIONS[source_count.min(3) - 1].fetch_add(1, Relaxed);
        let Some(predicted) = predicted else { return };
        SOURCE_PREDICTIONS[3].fetch_add(1, Relaxed);
        let fitted = self.sources.iter().enumerate().all(|(slot, id)|
            source_mask & (1 << slot) == 0 || predicted.contains(id));
        let result = if fitted { 4 + usize::from(predicted[1] != 0) } else { 6 };
        SOURCE_PREDICTIONS[result].fetch_add(1, Relaxed);
    }

    pub(crate) fn includes_source(&self, id: u64) -> bool {
        id != 0 && self.sources.contains(&id)
    }

    /// The place in the scratch buffer of the record of `kind` at `offset`
    /// of the host copy `id`, once the pass has run: a job of it is added if
    /// there is none. `None` if the pass cannot read that copy or has no
    /// room for another job.
    pub fn place(&mut self, id: u64, offset: u64, kind: u32) -> Option<u64> {
        let source = self.sources.iter().position(|&s| s == id && s != 0)? as u32;
        let offset = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4))?;
        offset.checked_add(words(kind)? * 4)?;
        let key = (source, offset, kind);
        let table = self.at as *mut u32;
        let base = self.base;
        let place = |i: u32| u64::from(base + i * SLOT);
        if let Some(&i) = self.known.get(&key)
            && self.times[i as usize] < TIMES
        {
            self.times[i as usize] += 1;
            // SAFETY: the job's own word of the table ([`Table::new`]).
            unsafe { table.add(4 + 4 * i as usize).write_volatile(job(source, kind, self.times[i as usize])) };
            return Some(place(i));
        }
        let i = self.times.len() as u32;
        if i == self.jobs {
            return None;
        }
        self.push_job(source, offset, kind);
        Some(place(i))
    }

    /// Packs a graphics run in its original execution order.
    pub(crate) fn place_run(&mut self, id: u64, offsets: &[u64], kind: u32) -> Option<u64> {
        let source = self.sources.iter().position(|&s| s == id && s != 0)? as u32;
        let bytes = words(kind)? * 4;
        if self.times.len() + offsets.len() > self.jobs as usize
            || offsets.iter().any(|&offset| offset % 4 != 0 || offset > u64::from(u32::MAX - bytes))
        {
            return None;
        }
        let at = u64::from(self.base + self.times.len() as u32 * SLOT);
        for &offset in offsets {
            // Each execution occupies its own slot, including repeated offsets.
            self.push_job(source, offset as u32, kind);
        }
        Some(at)
    }

    fn push_job(&mut self, source: u32, offset: u32, kind: u32) {
        #[cfg(feature = "diagnostics")]
        if kind == 10 {
            self.mesh_jobs += 1;
        }
        let i = self.times.len() as u32;
        self.times.push(1);
        self.known.insert((source, offset, kind), i);
        let table = self.at as *mut u32;
        // SAFETY: callers reserve a slot before writing.
        unsafe {
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(self.base + i * SLOT);
            to.add(3).write_volatile(0);
            if i.is_multiple_of(64) && (i == 0 || !self.single_group) {
                table.add(1).write_volatile(i / 64 + 1);
            }
            table.write_volatile(i + 1);
        }
    }
}

/// Whether the wait before a batch and its scratch buffer's move go with the
/// barriers held for the list's next use (`VICTORY_JOIN_CLAMP_BARRIERS=1`,
/// with `VICTORY_JOIN_BARRIERS=1`): one call with the title's barriers
/// before it instead of a call of its own. In capture-2 (barriers not
/// precise) 156 of the 218 passes came right after a barrier call of the
/// title's.
pub fn join_barriers() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_JOIN_CLAMP_BARRIERS").is_some_and(|v| v == "1"))
}

/// Records the pass of `shape` over the table at `jobs` (a host address)
/// into `dst`, which is in state `before` and left in `INDIRECT_ARGUMENT`:
/// after every earlier shader write (the title's argument passes), before
/// what reads the clamped records. `sources`: as many as the shape reads.
/// `held`: records the barriers before the pass (the list's own call, or
/// held with others, [`join_barriers`]).
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn record(
    c: &Clamp,
    shape: Shape,
    l: &ID3D12GraphicsCommandList,
    held: Option<&dyn Fn(&[D3D12_RESOURCE_BARRIER])>,
    (dst, before): (&ID3D12Resource, D3D12_RESOURCE_STATES),
    budget: u64,
    sources: &[u64],
    jobs: u64,
) {
    let after = transition(
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    );
    let first = [uav_barrier(), transition(dst, before, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)];
    // SAFETY: an open list; our root signature and pipeline; live buffers:
    // the sources and the table are read in the common state (promoted).
    unsafe {
        match held {
            Some(held) => held(&first),
            None => l.ResourceBarrier(&first),
        }
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        for i in 0..shape.sources {
            l.SetComputeRootShaderResourceView(i as u32, sources.get(i).or(sources.first()).copied().unwrap_or(0));
        }
        let n = shape.sources as u32;
        l.SetComputeRootShaderResourceView(n, jobs);
        l.SetComputeRootUnorderedAccessView(n + 1, dst.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(n + 2, budget);
        l.Dispatch(shape.groups(), 1, 1);
        // Nothing else the pass writes is read before the next full wait
        // (the budget, by the next pass): only the records have to be there.
        l.ResourceBarrier(&[after]);
    }
}

/// Same as [`record`], recording through [`crate::host::rec::Rec`] so that:
/// - when `join_first` ([`join_barriers`]) is set, `first` coalesces with
///   previously held barriers and flushes right before `Dispatch` (via `Deref`
///   on `rec`) instead of prematurely flushing before `record_rec` is entered;
/// - the trailing `dst: UAV -> INDIRECT_ARGUMENT` transition goes through
///   `rec.barriers` so it coalesces with following title barriers before the
///   next `ExecuteIndirect`.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_rec(
    c: &Clamp,
    shape: Shape,
    rec: &crate::host::rec::Rec,
    join_first: bool,
    (dst, before): (&ID3D12Resource, D3D12_RESOURCE_STATES),
    (budget, budget_buffer): (u64, &ID3D12Resource),
    sources: &[u64],
    jobs: u64,
    source_buffers: Option<&[&ID3D12Resource]>,
    small_cohort: bool,
    private_sources: bool,
    #[cfg(feature = "diagnostics")] bound_sources: Option<Result<(u64, BoundSources<'_>), crate::host::rec::ClampSourceStatus>>,
    dispatch: Option<(&ID3D12CommandSignature, &ID3D12Resource, u64)>,
) -> bool {
    let after = transition(
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    );
    let first = [uav_barrier(), transition(dst, before, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)];
    #[cfg(feature = "diagnostics")]
    let mut placed_reused = false;
    #[cfg(not(feature = "diagnostics"))]
    let placed_reused = false;
    // SAFETY: an open list; our root signature and pipeline; live buffers:
    // the sources and the table are read in the common state (promoted).
    unsafe {
        let reuse_budget = rec.reuse_clamp_budget();
        let all_sources_ordered = rec.has_clamp_dependency();
        let private_sources_ordered = !all_sources_ordered && private_sources && rec.has_private_clamp_dependency();
        #[cfg(feature = "diagnostics")]
        let bound_sources_ordered = !all_sources_ordered && !private_sources_ordered
            && bound_sources.is_some_and(|proof| {
                use crate::host::rec::ClampSourceStatus;
                let status = match proof {
                    Ok((mapping, BoundSources::Ordinary(sources))) => rec.bound_clamp_source_status(sources, mapping),
                    Ok((mapping, BoundSources::Placed(sources))) => rec.bound_clamp_placed_source_status(sources, mapping),
                    Err(status) => status,
                };
                BOUND_SOURCE_PROOF[status as usize].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                placed_reused = status == ClampSourceStatus::PlacedReused;
                placed_reused || status == ClampSourceStatus::Reused
            });
        #[cfg(not(feature = "diagnostics"))]
        let bound_sources_ordered = false;
        if all_sources_ordered || private_sources_ordered || bound_sources_ordered {
            #[cfg(feature = "diagnostics")]
            if private_sources_ordered {
                PRIVATE_SOURCE_REUSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            // The sources are ordered by a barrier on this list. The budget
            // belongs to this recording and is shared by successive clamps.
            let scoped = [crate::host::rec::named_uav(budget_buffer), first[1].clone()];
            rec.clamp_barriers(&scoped[usize::from(!reuse_budget)..]);
            #[cfg(feature = "diagnostics")]
            crate::timeline::told(
                if all_sources_ordered { "Clamp UAV wait: source ordering reused" }
                else if bound_sources_ordered { "Clamp UAV wait: bound source ordering reused" }
                else { "Clamp UAV wait: private source ordering reused" },
                0, 0,
            );
        } else if small_cohort && let Some(sources) = source_buffers {
            use std::mem::ManuallyDrop;
            let local = [crate::host::rec::named_uav(budget_buffer), first[1].clone()];
            rec.clamp_barriers(&local[usize::from(!reuse_budget)..]);
            let mut barriers = [D3D12_BUFFER_BARRIER::default(), D3D12_BUFFER_BARRIER::default()];
            let mut count = 0;
            for &source in sources {
                if source.GetDesc().Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
                    barriers[count] = D3D12_BUFFER_BARRIER {
                        SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING,
                        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                        pResource: ManuallyDrop::new(Some(std::ptr::read(source))),
                        Offset: 0, Size: u64::MAX,
                    };
                    count += 1;
                }
            }
            if count != 0 {
                let recorded = rec.scoped(&barriers[..count], &[], None);
                debug_assert!(recorded);
            }
            #[cfg(feature = "diagnostics")]
            crate::timeline::told("Clamp UAV wait: small cohort", count, 0);
        } else if crate::toggled!("VICTORY_BOUND_BARRIERS") {
            let scoped = source_buffers.and_then(|sources| rec.with_uav_scope(|dirty| {
                let mut scoped: [D3D12_RESOURCE_BARRIER; 17] = std::array::from_fn(|_| D3D12_RESOURCE_BARRIER::default());
                let mut count = 0;
                for resource in dirty {
                    if (resource == budget_buffer || sources.contains(&resource)) && resource != dst {
                        scoped[count] = crate::host::rec::named_uav(resource);
                        count += 1;
                    }
                }
                scoped[count] = first[1].clone();
                (scoped, count)
            }));
            if let Some((scoped, count)) = scoped {
                rec.clamp_barriers(&scoped[..=count]);
                #[cfg(feature = "diagnostics")]
                crate::timeline::told("Clamp UAV wait: bound", count, 0);
            } else if rec.with_uav_scope(|dirty| dirty.is_empty()) == Some(true) && rec.skip_clean_uav() {
                rec.clamp_barriers(&first[1..]);
                #[cfg(feature = "diagnostics")]
                crate::timeline::told("Clamp UAV wait: clean", 0, 0);
            } else {
                // Dependencies whose writer is outside the audited list still
                // need ordering. The guest source is read as an SRV.
                let coalesce_epoch = !rec.compute() && crate::host::rec::coalesce_global_epoch();
                let dependency = D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING,
                    SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
                    AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                    AccessAfter: if coalesce_epoch {
                        D3D12_BARRIER_ACCESS_SHADER_RESOURCE
                    } else {
                        D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                    },
                };
                if rec.global_from(&dependency, crate::host::rec::GlobalOrigin::Clamp) {
                    if coalesce_epoch && reuse_budget {
                        // The budget survives successive clamps. Only this
                        // private UAV needs the destination UAV ordering.
                        rec.clamp_barriers(&[crate::host::rec::named_uav(budget_buffer)]);
                    }
                    rec.clamp_barriers(&first[1..]);
                    #[cfg(feature = "diagnostics")]
                    crate::timeline::told("Clamp UAV wait: compute scope", 0, 0);
                } else {
                    rec.clamp_barriers(&first);
                }
            }
        } else if let Some(sources) = source_buffers.filter(|_| crate::host::rec::track_named_uavs()
            && crate::toggled!("VICTORY_CLAMP_SCOPED_UAV"))
        {
            // This is the host clamp's wait. It reads only these source
            // buffers and the budget, and the destination has its own
            // transition. In-place title views keep the original drain.
            let mut scoped = Vec::with_capacity(sources.len() + 2);
            for (i, &source) in sources.iter().enumerate() {
                if !sources[..i].contains(&source)
                    && source != budget_buffer
                    && source.GetDesc().Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)
                {
                    scoped.push(crate::host::rec::named_uav(source));
                }
            }
            scoped.push(crate::host::rec::named_uav(budget_buffer));
            scoped.push(first[1].clone());
            rec.clamp_barriers(&scoped);
        } else if join_first {
            let start = usize::from(rec.skip_clean_uav());
            rec.clamp_barriers(&first[start..]);
        } else {
            rec.ResourceBarrier(&first);
        }
        let s = rec.quiet();
        s.SetComputeRootSignature(&c.root);
        s.SetPipelineState(&c.pso);
        for i in 0..shape.sources {
            s.SetComputeRootShaderResourceView(i as u32, sources.get(i).or(sources.first()).copied().unwrap_or(0));
        }
        let n = shape.sources as u32;
        s.SetComputeRootShaderResourceView(n, jobs);
        s.SetComputeRootUnorderedAccessView(n + 1, dst.GetGPUVirtualAddress());
        s.SetComputeRootUnorderedAccessView(n + 2, budget);
        if let Some((signature, buffer, offset)) = dispatch {
            rec.clamp_commands(&[dst, budget_buffer], crate::host::rec::GpuWork::Indirect)
                .ExecuteIndirect(signature, 1, buffer, offset, None, 0);
        } else {
            rec.clamp_commands(&[dst, budget_buffer], crate::host::rec::GpuWork::Dispatch)
                .Dispatch(shape.groups(), 1, 1);
        }
        // Nothing else the pass writes is read before the next full wait
        // (the budget, by the next pass): only the records have to be there.
        rec.clamp_barriers(&[after]);
    }
    placed_reused
}

#[cfg(feature = "diagnostics")]
pub(super) enum BoundSources<'a> {
    Ordinary(&'a [&'a ID3D12Resource]),
    Placed(&'a [&'a std::sync::Arc<crate::shadow::Shadow>]),
}


#[cfg(test)]
mod run_tests {
    use super::*;

    #[test]
    fn sparse_run_preserves_order_and_checks_capacity_before_writing() {
        let mut memory = [0u32; 16];
        // SAFETY: four header words and three jobs, alive for the whole test.
        let mut table = unsafe { Table::with_jobs(memory.as_mut_ptr().cast(), 4096, &[7], 3) };
        assert_eq!(table.place_run(7, &[160, 12, 14], 10), None);
        assert_eq!(memory[0], 0);
        assert_eq!(table.place_run(7, &[160, 12, 160], 10), Some(4096));
        assert_eq!(&memory[4..16],
            &[job(0, 10, 1), 160, 4096, 0,
              job(0, 10, 1), 12, 4096 + SLOT, 0,
              job(0, 10, 1), 160, 4096 + 2 * SLOT, 0]);
        assert_eq!(memory[0], 3);
        assert_eq!(table.place_run(7, &[64], 10), None);
        assert_eq!(memory[0], 3);
    }
}
