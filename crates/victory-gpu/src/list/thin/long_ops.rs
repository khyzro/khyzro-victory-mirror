//! Slow CPU operations in split graphics lists, alongside the recording CSV.

use std::cell::Cell;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Output {
    file: BufWriter<std::fs::File>,
    unix_base: f64,
}

/// Process-relative start and end of an explicit CPU diagnosis interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TraceWindow { start_ms: u64, end_ms: u64 }

impl TraceWindow {
    fn parse(text: &str) -> Option<Self> {
        let (start, end) = text.split_once(',')?;
        let millis = |text: &str| {
            let seconds = text.trim().parse::<f64>().ok()?;
            (seconds.is_finite() && seconds >= 0.0 && seconds < u64::MAX as f64 / 1000.0)
                .then(|| (seconds * 1000.0).round() as u64)
        };
        let (start_ms, end_ms) = (millis(start)?, millis(end)?);
        (start_ms < end_ms).then_some(Self { start_ms, end_ms })
    }

    fn contains(self, now_ms: u64) -> bool {
        self.start_ms <= now_ms && now_ms < self.end_ms
    }
}

fn requested_window() -> Option<TraceWindow> {
    static WINDOW: OnceLock<Option<TraceWindow>> = OnceLock::new();
    *WINDOW.get_or_init(|| {
        let text = victory_core::env::var("VICTORY_THIN_TRACE_WINDOW").ok()?;
        let parsed = TraceWindow::parse(&text);
        if let Some(window) = parsed {
            tracing::info!(start_ms = window.start_ms, end_ms = window.end_ms, "bounded command translation timing enabled");
        } else {
            tracing::warn!("invalid VICTORY_THIN_TRACE_WINDOW; expected start,end in seconds");
        }
        parsed
    })
}

fn output() -> Option<&'static Mutex<Output>> {
    static OUT: OnceLock<Option<Mutex<Output>>> = OnceLock::new();
    OUT.get_or_init(|| {
        let path = PathBuf::from(victory_core::env::var_os("VICTORY_THIN_CSV")?).with_extension("ops.csv");
        let mut file = BufWriter::with_capacity(64 * 1024, std::fs::File::create(path).ok()?);
        writeln!(file, "start_us,recording_us,worker,chunk,op,wall_us,wait_us,binding_us,cpu_us").ok()?;
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Mutex::new(Output { file, unix_base: unix.as_micros() as f64 - super::micros_now() as f64 }))
    }).as_ref()
}

pub(super) fn flush() {
    if let Some(out) = output() {
        let _ = super::held(out).file.flush();
    }
}

thread_local! {
    static CURRENT: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    static BINDING_US: Cell<u64> = const { Cell::new(0) };
}

pub(super) struct Chunk(Option<Span>);

impl Chunk {
    pub(super) fn start(recording: &super::Recording, chunk: u64) -> Self {
        let selected = match requested_window() {
            // High-draw scene transitions can stall in the first part, an
            // unsplit list or a compute list. Cover all kinds in the window.
            Some(window) => window.contains(crate::host::coarse_ms()),
            None => recording.kind == 0 && recording.parent.get().is_some(),
        };
        if !selected || output().is_none() {
            return Self(None);
        }
        CURRENT.set(Some((recording.created.load(super::Relaxed), chunk)));
        Self(Span::begin("chunk", true))
    }
}

impl Drop for Chunk {
    fn drop(&mut self) {
        if self.0.is_some() {
            CURRENT.set(None);
        }
    }
}

pub(crate) struct Binding(Option<Instant>);

pub(crate) fn binding() -> Binding {
    Binding(CURRENT.get().is_some().then(Instant::now))
}

impl Drop for Binding {
    fn drop(&mut self) {
        if let Some(start) = self.0 {
            BINDING_US.set(BINDING_US.get() + start.elapsed().as_micros() as u64);
        }
    }
}

pub(crate) struct Span {
    recording: u64,
    chunk: u64,
    name: &'static str,
    wall_start: u64,
    waited: u64,
    binding: u64,
    cpu: Option<u64>,
}

fn cpu_time() -> u64 {
    let (user, kernel) = crate::copystat::thread_times();
    user + kernel
}

/// Slow boundaries outside translation itself, for a geometry-selection list
/// and its split parts. The recording birth shares the clock of the thin CSV.
#[derive(Clone, Copy)]
pub(super) struct ProducerTrace {
    recording: (usize, u64),
    part: u32,
}

impl ProducerTrace {
    pub(super) fn enabled() -> bool {
        if !tracing::enabled!(target: "victory::thin_producer_phase", tracing::Level::INFO) {
            return false;
        }
        let now = crate::host::coarse_ms();
        requested_window().map_or_else(|| (53_000..=97_000).contains(&now), |window| window.contains(now))
    }

    pub(super) fn of(recording: &super::Recording) -> Option<Self> {
        if recording.kind != 0 || !Self::enabled() || !Self::producer(recording) {
            return None;
        }
        Some(Self {
            recording: recording.trace_key(),
            part: recording.part.load(super::Relaxed),
        })
    }

    fn producer(recording: &super::Recording) -> bool {
        recording.producer_hint.load(super::Acquire)
            || recording.parent.get().and_then(super::Weak::upgrade)
                .is_some_and(|parent| Self::producer(&parent))
    }

    pub(super) fn since(self, phase: &'static str, start_us: u64) {
        if start_us == 0 {
            return;
        }
        let us = super::micros_now().saturating_sub(start_us);
        if us >= 750 {
            tracing::info!(target: "victory::thin_producer_phase", recording = ?self.recording,
                part = self.part, worker = super::lane(), phase, start_us, us,
                "geometry producer delayed");
        }
    }

    pub(super) fn span(self, phase: &'static str) -> ProducerSpan {
        ProducerSpan { trace: self, phase, start: super::micros_now() }
    }
}

pub(super) struct ProducerSpan {
    trace: ProducerTrace,
    phase: &'static str,
    start: u64,
}

impl Drop for ProducerSpan {
    fn drop(&mut self) {
        self.trace.since(self.phase, self.start);
    }
}

impl Span {
    pub(crate) fn begin(name: &'static str, chunk: bool) -> Option<Self> {
        let (recording, number) = CURRENT.get()?;
        Some(Self::at(name, recording, number, chunk))
    }

    /// The staging pool is shared with threads outside split recording.
    pub(crate) fn staging(name: &'static str) -> Option<Self> {
        let (recording, number) = match CURRENT.get() {
            Some(key) => key,
            None => {
                if requested_window().is_some_and(|window| !window.contains(crate::host::coarse_ms())) {
                    return None;
                }
                output()?;
                (0, 0)
            }
        };
        Some(Self::at(name, recording, number, false))
    }

    fn at(name: &'static str, recording: u64, number: u64, chunk: bool) -> Self {
        Self {
            recording, chunk: number, name,
            wall_start: super::micros_now(),
            waited: super::WAITED.get(),
            binding: BINDING_US.get(),
            cpu: chunk.then(cpu_time),
        }
    }
}

#[cfg(test)]
#[test]
fn explicit_trace_window_is_bounded_and_finite() {
    let window = TraceWindow::parse("154.5, 168.5").unwrap();
    assert!(!window.contains(154_499));
    assert!(window.contains(154_500));
    assert!(window.contains(168_499));
    assert!(!window.contains(168_500));
    for invalid in ["", "155", "168,155", "155,155", "NaN,168", "155,inf", "-1,168", "155,168,170"] {
        assert_eq!(TraceWindow::parse(invalid), None);
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let wall = super::micros_now().saturating_sub(self.wall_start);
        if wall < 1000 {
            return;
        }
        let waited = super::WAITED.get().saturating_sub(self.waited);
        let binding = BINDING_US.get().saturating_sub(self.binding);
        let cpu = self.cpu.map_or(0, |start| cpu_time().saturating_sub(start));
        let worker = super::lane();
        let Some(out) = output() else { return };
        let mut out = super::held(out);
        let start = out.unix_base + self.wall_start as f64;
        let made = out.unix_base + self.recording as f64;
        let _ = writeln!(out.file, "{start:.0},{made:.0},{worker},{},{},{wall},{waited},{binding},{cpu}", self.chunk, self.name);
    }
}
