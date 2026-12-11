//! Prepare the GPU-written-buffer comparison after the ready title lists are submitted.
//! The compare is already a separate ExecuteCommandLists call. The results, allocator
//! and list stay reserved by the same CardPlan until its original fence lands.
use super::*;
use std::sync::atomic::AtomicU64;

enum Mode {
    Off,
    On,
    Alternate { from: u64 },
}

fn mode() -> &'static Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    MODE.get_or_init(
        || match victory_core::env::var("VICTORY_SEND_BEFORE_COMPARE").as_deref() {
            Ok("1") => Mode::On,
            Ok("ab") => Mode::Alternate {
                from: victory_core::env::var("VICTORY_SEND_BEFORE_COMPARE_AB_FROM_FRAME")
                    .ok()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            },
            _ => Mode::Off,
        },
    )
}

static ARMS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) fn alternating() -> bool {
    matches!(mode(), Mode::Alternate { .. })
}

/// Wall time after submitting the title portion, and the part still counted as idle by
/// the existing end-of-submission fence observer. The second value bounds its skew;
/// only a hardware queue trace can tell if the title finished before the compare.
static TAIL_WALL_NS: AtomicU64 = AtomicU64::new(0);
static TAIL_OBSERVER_NS: AtomicU64 = AtomicU64::new(0);

pub(super) struct TailSample(std::time::Instant, Option<u64>);

impl TailSample {
    pub(super) fn begin() -> Option<Self> {
        if let Mode::Alternate { from } = mode()
            && crate::frame::current() >= *from
        {
            return Some(Self(
                std::time::Instant::now(),
                crate::idle_profile::total_idle_ns(),
            ));
        }
        None
    }

    pub(super) fn end(self) {
        TAIL_WALL_NS.fetch_add(self.0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        if let Some((start, end)) = self.1.zip(crate::idle_profile::total_idle_ns()) {
            TAIL_OBSERVER_NS.fetch_add(end.saturating_sub(start), Ordering::Relaxed);
        }
    }
}

pub(super) fn take_tail() -> [u64; 2] {
    [
        TAIL_WALL_NS.swap(0, Ordering::Relaxed),
        TAIL_OBSERVER_NS.swap(0, Ordering::Relaxed),
    ]
}

pub(super) fn take_arms() -> [u64; 2] {
    ARMS.each_ref().map(|v| v.swap(0, Ordering::Relaxed))
}

pub(super) fn enabled() -> bool {
    match mode() {
        Mode::Off => false,
        Mode::On => true,
        Mode::Alternate { from } => {
            let frame = crate::frame::current();
            let enabled = frame >= *from && matches!((frame / 48) % 4, 1 | 2);
            ARMS[usize::from(enabled)].fetch_add(1, Ordering::Relaxed);
            enabled
        }
    }
}

pub(super) struct Pending {
    pub(super) root: ID3D12RootSignature,
    pub(super) pipeline: ID3D12PipelineState,
    pub(super) results: u64,
    pub(super) grouped: Option<Vec<CardCompareRun>>,
    /// The pipeline reads the dirty bits (`CardWork::dirty`).
    pub(super) dirty: bool,
}

pub(super) fn record(
    check: &Prelude,
    ranges: &[CardRange],
    grouped: Option<&[CardCompareRun]>,
    flown: bool,
    root: &ID3D12RootSignature,
    pipeline: &ID3D12PipelineState,
    results: u64,
    dirty: bool,
) {
    let (allocator, list) = check;
    // SAFETY: the allocator and list have finished their last submission. Their new
    // submission retains every referenced buffer, and the result slots are reserved.
    let recorded = unsafe {
        (|| -> windows::core::Result<()> {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            // What the submission's shaders wrote, first.
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                        pResource: std::mem::ManuallyDrop::new(None),
                    }),
                },
            }]);
            list.SetComputeRootSignature(root);
            list.SetPipelineState(pipeline);
            list.SetComputeRootUnorderedAccessView(3, results);
            if dirty {
                list.SetComputeRootUnorderedAccessView(4, super::dirty_bits().unwrap_or(0));
            }
            let dispatch = |shadow: &crate::shadow::Shadow,
                            span: &crate::shadow::CardSpan,
                            at: u32,
                            picked: bool,
                            gated: bool,
                            clear: bool| {
                let (Some((_, Some(before), _)), size) =
                    (shadow.card_sides(), shadow.card_hash_size())
                else {
                    return;
                };
                list.SetComputeRootShaderResourceView(1, shadow.buffer.GetGPUVirtualAddress());
                list.SetComputeRootUnorderedAccessView(2, before.GetGPUVirtualAddress());
                // (What is only looked at keeps its hashes: what
                // changed there is the next declared range's to land.)
                let mode = if flown && !picked { 2 } else { 1 };
                // The copy's piece 0 among the dirty bits: its title
                // address in 64 KiB (`super::dirty_bits`). Gated only where
                // the hashes are kept.
                let gate = match (gated, mode == 2, super::dirty_check()) {
                    (true, true, false) => 1,
                    (true, true, true) => 2,
                    (false, _, _) if clear => 3,
                    _ => 0,
                };
                if gate == 1 || gate == 2 {
                    super::DIRTY_GATED.fetch_add(u64::from(span.pieces), Ordering::Relaxed);
                }
                let marks = dirty.then(|| ((shadow.span().0 >> 16) as u32, gate));
                card_pass(list, span, size as u32, at, mode, marks);
                if gate != 3 {
                    CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                }
            };
            // Whole compares first; behind a barrier the gated ones, and
            // behind another their pieces' bits cleared (`super::dirty_bits`).
            let runs: Vec<(&crate::shadow::Shadow, &crate::shadow::CardSpan, u32, bool, bool)> = match grouped {
                Some(runs) => runs.iter().map(|r| (&*r.shadow, &r.span, r.at, r.picked, r.gated && flown && !r.picked)).collect(),
                None => ranges
                    .iter()
                    .filter(|r| r.compared)
                    .map(|r| (&*r.shadow, &r.span, r.at, r.picked, r.gated && flown && !r.picked))
                    .collect(),
            };
            let barrier = || {
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                            pResource: std::mem::ManuallyDrop::new(None),
                        }),
                    },
                }])
            };
            for &(shadow, span, at, picked, _) in runs.iter().filter(|r| !r.4) {
                dispatch(shadow, span, at, picked, false, false);
            }
            if runs.iter().any(|r| r.4) {
                barrier();
                for &(shadow, span, at, picked, _) in runs.iter().filter(|r| r.4) {
                    dispatch(shadow, span, at, picked, true, false);
                }
                barrier();
                for &(shadow, span, at, picked, _) in runs.iter().filter(|r| r.4) {
                    dispatch(shadow, span, at, picked, false, true);
                }
            }
            list.Close()
        })()
    };
    if let Err(error) = recorded {
        fail(format_args!(
            "the compare of host copies in the card's memory could not be recorded ({error})"
        ));
    }
}

static DEFERRED: AtomicU64 = AtomicU64::new(0);
static RECORD_NS: AtomicU64 = AtomicU64::new(0);

impl Pending {
    pub(super) fn finish(self, plan: &CardPlan) {
        let began = std::time::Instant::now();
        let _stage = crate::idle_profile::Stage::enter("recording trailing compare");
        let (true, check) = plan.lists.last().expect("a reserved compare list") else {
            unreachable!("the compare is the plan's trailing list");
        };
        record(
            check,
            &plan.ranges,
            self.grouped.as_deref(),
            true,
            &self.root,
            &self.pipeline,
            self.results,
            self.dirty,
        );
        let ns = began.elapsed().as_nanos() as u64;
        DEFERRED.fetch_add(1, Ordering::Relaxed);
        RECORD_NS.fetch_add(ns, Ordering::Relaxed);
        // The regular "preparing" interval ends before sending. This is still CPU
        // preparation even though the GPU can now execute the preceding title lists.
        SUBMISSION_US[0].fetch_add(ns / 1000, Ordering::Relaxed);
    }
}

pub(super) fn report(frames: u32) {
    let submissions = DEFERRED.swap(0, Ordering::Relaxed);
    let record_ns = RECORD_NS.swap(0, Ordering::Relaxed);
    if submissions != 0 {
        tracing::info!(target: "victory_gpu::host", frames, submissions, record_ns, "title lists sent before CPU compare recording");
    }
}
