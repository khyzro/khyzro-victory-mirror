//! Optional byte-for-byte snapshots of the Series X 90 MiB guest buffer.
//! Snapshot data is observation only. No scheduling decision uses it.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

pub(super) const BYTES: usize = 90 << 20;
const PAGE: usize = 4096;
const PAGES: usize = BYTES / PAGE;

struct Snapshot {
    frame: u64,
    contents: Vec<u8>,
    valid: Vec<bool>,
}

struct Trace {
    file: std::io::BufWriter<std::fs::File>,
    snapshots: HashMap<u64, Snapshot>,
    scratch: Vec<u8>,
}

fn trace() -> Option<&'static Mutex<Trace>> {
    static TRACE: OnceLock<Option<Mutex<Trace>>> = OnceLock::new();
    TRACE
        .get_or_init(|| {
            let path = victory_core::env::var_os("VICTORY_PAGE90_TRACE")?;
            let file = std::fs::File::create(path)
                .inspect_err(|e| tracing::warn!("page measurements: {e}"))
                .ok()?;
            Some(Mutex::new(Trace {
                file: std::io::BufWriter::new(file),
                snapshots: HashMap::new(),
                scratch: vec![0; 1 << 20],
            }))
        })
        .as_ref()
}

fn observed(previous: &mut [u8], current: &[u8], valid: &mut bool, readable: bool) -> (bool, bool) {
    let compared = readable && *valid;
    let changed = compared && previous != current;
    if readable && (changed || !*valid) {
        previous.copy_from_slice(current);
    }
    *valid = readable;
    (compared, changed)
}

fn mask(bits: &[u64]) -> String {
    let mut encoded = String::new();
    for (i, word) in bits.iter().enumerate().filter(|(_, w)| **w != 0) {
        let _ = write!(encoded, "{i}:{word:x} ");
    }
    encoded
}

pub(super) fn snapshot(id: u64, base: usize) {
    let Some(trace) = trace() else { return };
    let frame = crate::frame::current();
    let mut trace = trace.lock().unwrap_or_else(|e| e.into_inner());
    let Trace {
        file,
        snapshots,
        scratch,
    } = &mut *trace;
    let s = snapshots.entry(id).or_insert_with(|| Snapshot {
        frame: 0,
        contents: vec![0; BYTES],
        valid: vec![false; PAGES],
    });
    if frame.saturating_sub(s.frame) < 4 {
        return;
    }
    let prior = std::mem::replace(&mut s.frame, frame);
    let mut changed = vec![0u64; PAGES / 64];
    let mut unknown = vec![0u64; PAGES / 64];
    for (chunk, dest) in s.contents.chunks_mut(scratch.len()).enumerate() {
        let start = chunk * scratch.len();
        let src = (base + start) as *const u8;
        let all = crate::host::read_into(src, &mut scratch[..dest.len()]);
        for (n, d) in dest.chunks_mut(PAGE).enumerate() {
            let p = start / PAGE + n;
            let bytes = &mut scratch[n * PAGE..(n + 1) * PAGE];
            let valid = all || crate::host::read_into(src.wrapping_add(n * PAGE), bytes);
            let (compared, diff) = observed(d, bytes, &mut s.valid[p], valid);
            if diff {
                changed[p / 64] |= 1 << (p % 64);
            }
            if !compared {
                unknown[p / 64] |= 1 << (p % 64);
            }
        }
    }
    let _ = writeln!(
        file,
        "{frame},{prior},{id},{base:x},{},{}",
        mask(&changed),
        mask(&unknown)
    );
    let _ = file.flush();
}

pub(super) fn forget(id: u64) {
    if let Some(trace) = trace() {
        trace.lock().unwrap_or_else(|e| e.into_inner()).snapshots.remove(&id);
    }
}

pub(super) fn meters() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PAGE90_METERS"))
}

pub(super) fn sparse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PAGE90_SPARSE"))
}

pub(super) fn covered_runs(
    start: usize,
    end: usize,
    from: usize,
    to: usize,
    now: u64,
    ranged: u64,
    written: &[(usize, u64)],
    copied: &mut [u64],
    runs: &mut Vec<(usize, usize, bool)>,
    again: &mut Vec<(usize, u64)>,
) {
    let block = crate::watch::PAGE;
    for &(page, write) in written {
        let stamp = &mut copied[page - start / block];
        let taken = (*stamp).max(ranged);
        if write <= taken {
            continue;
        }
        let lo = (page * block).max(start);
        let hi = ((page + 1) * block).min(end);
        if from <= lo && hi <= to {
            *stamp = now;
        }
        again.push((page, taken));
        let (lo, hi) = (lo.max(from), hi.min(to));
        match runs.last_mut() {
            Some((_, last, true)) if *last == lo => *last = hi,
            _ => runs.push((lo, hi, true)),
        }
    }
}

#[test]
fn page90_sparse_plan_matches_all_blocks_and_partial_ends() {
    let block = crate::watch::PAGE;
    let (start, end) = (block + 127, 27 * block - 33);
    for phase in 0..40 {
        let from = start + phase * 1234;
        let to = end - (40 - phase) * 4967;
        let first = from / block;
        let last = (to - 1) / block;
        for floor in [1, 5, 13] {
            let mut dense = (1..27)
                .map(|p| ((p * 7 + phase) % 17) as u64)
                .collect::<Vec<_>>();
            let mut sparse = dense.clone();
            let mut expected = Vec::new();
            let mut pages = Vec::new();
            let mut writes = Vec::new();
            for page in first..=last {
                let write = ((page * 3 + phase) % 21) as u64;
                if write > floor {
                    writes.push((page, write));
                }
                let taken = floor.max(dense[page - 1]);
                if write <= taken {
                    continue;
                }
                pages.push((page, taken));
                let a = (page * block).max(start);
                let b = ((page + 1) * block).min(end);
                if a >= from && b <= to {
                    dense[page - 1] = 25;
                }
                expected.push((a.max(from), b.min(to)));
            }
            let (mut runs, mut again) = (Vec::new(), Vec::new());
            covered_runs(
                start,
                end,
                from,
                to,
                25,
                floor,
                &writes,
                &mut sparse,
                &mut runs,
                &mut again,
            );
            let actual = runs
                .into_iter()
                .flat_map(|(a, b, _)| {
                    (a / block..=(b - 1) / block)
                        .map(move |p| ((p * block).max(a), ((p + 1) * block).min(b)))
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
            assert_eq!(again, pages);
            assert_eq!(sparse, dense);
        }
    }
}

#[test]
fn first_and_unreadable_pages_are_distinct_from_identical_pages() {
    let (mut bytes, mut valid) = ([0, 0], false);
    assert_eq!(
        observed(&mut bytes, &[0, 1], &mut valid, true),
        (false, false)
    );
    assert_eq!(
        observed(&mut bytes, &[0, 1], &mut valid, true),
        (true, false)
    );
    assert_eq!(
        observed(&mut bytes, &[1, 1], &mut valid, true),
        (true, true)
    );
    assert_eq!(
        observed(&mut bytes, &[0, 0], &mut valid, false),
        (false, false)
    );
    assert_eq!(
        observed(&mut bytes, &[1, 0], &mut valid, true),
        (false, false)
    );
}
