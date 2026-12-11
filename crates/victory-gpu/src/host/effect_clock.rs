//! Sample individual commands on the regular graphics queue.
use super::*;
use std::collections::BTreeMap;

const QUERIES: u32 = 8192;
const STREAM_COPY: &str = "texture-stream-upload";
#[cfg(feature = "diagnostics")]
const STREAM_DRAW: &str = "rpf-first-draw";
#[cfg(feature = "diagnostics")]
const STREAM_MESH: &str = "rpf-first-mesh";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Off,
    Title,
    Variants,
    Compatibility,
    TextureStream,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| match victory_core::env::var_os("VICTORY_EFFECT_CLOCK").as_deref() {
        None => Mode::Off,
        Some(value) if value == "0" => Mode::Off,
        Some(value) if value == "gather" || value == "compute-variants" => Mode::Variants,
        Some(value) if value == "texture-stream" && !super::upload_use::gpu_index_probe() => {
            Mode::TextureStream
        }
        Some(value) if value == "compatibility" && !super::upload_use::gpu_index_probe() => {
            Mode::Compatibility
        }
        Some(_) => Mode::Title,
    })
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| mode() != Mode::Off || super::upload_use::gpu_index_probe())
}

/// The inclusive present range sampled by the command clock.
fn frame_window() -> &'static std::ops::RangeInclusive<u64> {
    static WINDOW: OnceLock<std::ops::RangeInclusive<u64>> = OnceLock::new();
    WINDOW.get_or_init(|| {
        let Ok(value) = victory_core::env::var("VICTORY_EFFECT_FRAMES") else {
            return 3500..=u64::MAX;
        };
        let window = value.split_once('-').and_then(|(first, last)| {
            let first = first.trim().parse::<u64>().ok()?;
            let last = last.trim().parse::<u64>().ok()?;
            (first <= last).then_some(first..=last)
        });
        window.unwrap_or_else(|| {
            tracing::warn!(%value, "invalid VICTORY_EFFECT_FRAMES; expected first-last");
            3500..=u64::MAX
        })
    })
}

pub(super) struct Clock {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    labels: Vec<(u64, &'static str, usize)>,
    names: std::collections::HashMap<usize, String>,
    stages: std::collections::HashMap<usize, Vec<std::sync::Arc<crate::pipeline::Shader>>>,
    mesh: Option<MeshCounters>,
}

impl Clock {
    pub(super) fn clear(&mut self) {
        self.labels.clear();
        self.names.clear();
        self.stages.clear();
        if let Some(mesh) = &mut self.mesh {
            mesh.commands.clear();
        }
    }
    fn make() -> Option<Self> {
        let host = host()?;
        let mut heap = None;
        unsafe {
            host.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: QUERIES,
                        NodeMask: 0,
                    },
                    &mut heap,
                )
                .ok()?;
        }
        Some(Self {
            heap: heap?,
            back: host.read_back_buffer(u64::from(QUERIES) * 8)?,
            labels: Vec::new(),
            names: Default::default(),
            stages: Default::default(),
            mesh: MeshCounters::make(),
        })
    }
}

struct MeshCounters {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    commands: Vec<usize>,
}

#[derive(Default)]
struct MeshWork {
    commands: u64,
    mesh_invocations: u64,
    primitives: u64,
    clipped_primitives: u64,
    pixel_invocations: u64,
    no_primitives: u64,
    no_primitives_ticks: u64,
    no_pixels: u64,
    no_pixels_ticks: u64,
}

impl MeshCounters {
    const STRIDE: usize = size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>();

    fn make() -> Option<Self> {
        static ON: OnceLock<bool> = OnceLock::new();
        if !*ON.get_or_init(|| crate::switch::on("VICTORY_EFFECT_MESH_COUNTS")) {
            return None;
        }
        let host = host()?;
        static SUPPORTED: OnceLock<bool> = OnceLock::new();
        let supported = *SUPPORTED.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
            let supported = unsafe {
                host.device.CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS9,
                    (&raw mut options).cast(),
                    size_of_val(&options) as u32,
                ).is_ok()
            } && options.MeshShaderPipelineStatsSupported.as_bool();
            tracing::info!(target: "victory_gpu::host", supported, "mesh workload counters");
            supported
        });
        if !supported {
            return None;
        }
        let count = QUERIES / 2;
        let mut heap = None;
        unsafe {
            host.device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS1,
                    Count: count,
                    NodeMask: 0,
                },
                &mut heap,
            ).ok()?;
        }
        Some(Self {
            heap: heap?,
            back: host.read_back_buffer(count as u64 * Self::STRIDE as u64)?,
            commands: Vec::new(),
        })
    }

    fn report(&self, clock: &Clock, ticks: &[u64], frequency: u64) {
        if self.commands.is_empty() {
            return;
        }
        let mut sums = BTreeMap::<_, MeshWork>::new();
        let mut data = std::ptr::null_mut();
        // The list's completion fence covers both the statistics and timestamp resolves.
        unsafe {
            let range = D3D12_RANGE { Begin: 0, End: self.commands.len() * Self::STRIDE };
            if self.back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return;
            }
            let rows = std::slice::from_raw_parts(
                data.cast::<D3D12_QUERY_DATA_PIPELINE_STATISTICS1>(),
                self.commands.len(),
            );
            for (&command, row) in self.commands.iter().zip(rows) {
                let [before, after] = [ticks[2 * command], ticks[2 * command + 1]];
                if before == 0 || after < before {
                    continue;
                }
                #[cfg(feature = "diagnostics")]
                if matches!(clock.labels[command].1, STREAM_DRAW | STREAM_MESH) {
                    tracing::info!(target:"victory_gpu::host", draw = clock.labels[command].2,
                        ia_primitives = row.IAPrimitives, mesh_invocations = row.MSInvocations,
                        primitives = row.MSPrimitives, pixel_invocations = row.PSInvocations,
                        "rpf draw workload");
                    continue;
                }
                let work = sums.entry(clock.labels[command]).or_default();
                work.commands += 1;
                work.mesh_invocations += row.MSInvocations;
                work.primitives += row.MSPrimitives;
                work.clipped_primitives += row.CPrimitives;
                work.pixel_invocations += row.PSInvocations;
                if row.MSPrimitives == 0 {
                    work.no_primitives += 1;
                    work.no_primitives_ticks += after - before;
                }
                if row.PSInvocations == 0 {
                    work.no_pixels += 1;
                    work.no_pixels_ticks += after - before;
                }
            }
            self.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        let micros = |ticks: u64| ticks as f64 * 1e6 / frequency as f64;
        for ((frame, kind, pipeline), work) in sums {
            tracing::info!(target: "victory_gpu::host", frame, kind, pipeline = %clock.names[&pipeline],
                count = work.commands, mesh = work.mesh_invocations, primitives = work.primitives,
                clipped = work.clipped_primitives, pixels = work.pixel_invocations,
                no_primitives = work.no_primitives, no_primitives_us = micros(work.no_primitives_ticks),
                no_pixels = work.no_pixels, no_pixels_us = micros(work.no_pixels_ticks), "GPU mesh workload");
        }
    }
}

impl HostList {
    pub(crate) fn clock_command(&self, pipeline: usize, kind: &'static str, record: impl FnOnce()) {
        self.clock_selected_command(pipeline, None, kind, record);
    }

    pub(crate) fn clock_selected_command(
        &self,
        pipeline: usize,
        comparison: Option<(&'static str, u64)>,
        kind: &'static str,
        record: impl FnOnce(),
    ) {
        crate::pipeline::note_serialized_command(pipeline as crate::object::This, kind);
        if !enabled() {
            record();
            return;
        }
        let mode = mode();
        if matches!(mode, Mode::Compatibility | Mode::TextureStream) {
            record();
            return;
        }
        let (label, interval) = if mode == Mode::Variants {
            let Some(comparison) = comparison else { record(); return };
            comparison
        } else {
            (kind, 12)
        };
        let probing = super::upload_use::gpu_index_probe();
        if probing {
            self.deferred().index_gpu_commands += 1;
        }
        self.clock_record(Some(pipeline), label, interval, probing, None, record);
    }

    pub(crate) fn clock_compatibility<T>(&self, kind: &'static str, record: impl FnOnce() -> T) -> T {
        if mode() != Mode::Compatibility {
            return record();
        }
        self.clock_record(None, kind, 12, false, None, record)
    }

    pub(crate) fn clock_stream_texture(&self, serial: u64, record: impl FnOnce()) {
        if mode() != Mode::TextureStream {
            return record();
        }
        self.clock_record(None, STREAM_COPY, 1, false, Some(serial as usize), record);
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn clock_rpf_draw(&self, draw: u64, command: &'static str, record: impl FnOnce()) {
        if mode() != Mode::TextureStream {
            return record();
        }
        tracing::info!(target: "victory_gpu::host", draw, command, "rpf draw recorded");
        let label = if command.contains("mesh") { STREAM_MESH } else { STREAM_DRAW };
        self.clock_record(None, label, 1, false, Some(draw as usize), record);
    }

    fn clock_record<T>(
        &self,
        pipeline: Option<usize>,
        kind: &'static str,
        interval: u64,
        probing: bool,
        texture: Option<usize>,
        record: impl FnOnce() -> T,
    ) -> T {
        let frame = crate::frame::current();
        let sample = if probing {
            super::upload_use::recording()
        } else {
            frame_window().contains(&frame) && frame % interval == 0
        };
        if !sample {
            return record();
        }
        let mut state = self.effect_clock.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_none() {
            *state = Clock::make();
        }
        let Some(clock) = state.as_mut() else {
            return record();
        };
        let i = 2 * clock.labels.len() as u32;
        if i + 1 >= QUERIES {
            return record();
        }
        if probing && let Some(pipeline) = pipeline {
            clock.stages.entry(pipeline).or_insert_with(|| {
                crate::pipeline::host_pipeline(pipeline as crate::object::This)
                    .map_or_else(Vec::new, |p| p.stages.iter().map(|s| s.shader.clone()).collect())
            });
        }
        let key = texture.or(pipeline).unwrap_or(0);
        if texture.is_none() {
            clock.names.entry(key).or_insert_with(|| {
                pipeline.map_or_else(
                    || "compatibility".into(),
                    |pipeline| crate::pipeline::host_pipeline(pipeline as crate::object::This)
                        .map_or_else(|| "unknown".into(), |p| p.name.clone()),
                )
            });
        }
        let command = clock.labels.len();
        clock.labels.push((frame, kind, key));
        let mesh_stats = matches!(kind, "mesh" | "indirect-mesh");
        #[cfg(feature = "diagnostics")]
        let mesh_stats = mesh_stats || matches!(kind, STREAM_DRAW | STREAM_MESH);
        let query = clock.mesh.as_mut().filter(|_| mesh_stats).map(|mesh| {
            let query = mesh.commands.len() as u32;
            mesh.commands.push(command);
            unsafe { self.list.BeginQuery(&mesh.heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, query) };
            (&mesh.heap, query)
        });
        unsafe {
            self.list
                .EndQuery(&clock.heap, D3D12_QUERY_TYPE_TIMESTAMP, i);
        }
        let result = record();
        unsafe {
            self.list
                .EndQuery(&clock.heap, D3D12_QUERY_TYPE_TIMESTAMP, i + 1);
            if let Some((heap, query)) = query {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS1, query);
            }
        }
        result
    }

    pub(super) fn close_effect_clock(&self) {
        if !enabled() {
            return;
        }
        let state = self.effect_clock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(clock) = state.as_ref().filter(|c| !c.labels.is_empty()) {
            unsafe {
                self.list.ResolveQueryData(
                    &clock.heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    2 * clock.labels.len() as u32,
                    &clock.back,
                    0,
                );
                if let Some(mesh) = &clock.mesh
                    && !mesh.commands.is_empty()
                {
                    self.list.ResolveQueryData(
                        &mesh.heap,
                        D3D12_QUERY_TYPE_PIPELINE_STATISTICS1,
                        0,
                        mesh.commands.len() as u32,
                        &mesh.back,
                        0,
                    );
                }
            }
        }
    }

    pub(super) fn report_effect_clock(&self) {
        if !enabled() {
            return;
        }
        let state = self.effect_clock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(clock) = state.as_ref().filter(|c| !c.labels.is_empty()) else {
            return;
        };
        let mut data = std::ptr::null_mut();
        let n = clock.labels.len();
        static HZ: OnceLock<u64> = OnceLock::new();
        let hz = *HZ.get_or_init(|| {
            host()
                .and_then(|h| unsafe { h.queue.GetTimestampFrequency().ok() })
                .unwrap_or(0)
        });
        if hz == 0 {
            return;
        }
        let probing = super::upload_use::gpu_index_probe();
        let prefix = if probing { self.deferred().index_prefix } else { None };
        if probing && prefix.is_none() { return; }
        let mut sums = BTreeMap::<_, (u64, u64)>::new();
        #[cfg(feature = "diagnostics")]
        let correlate = crate::rpf_trace::enabled().then(|| host().and_then(|h| {
            crate::rpf_trace::Calibration::sample(&h.queue, hz)
        })).flatten();
        unsafe {
            if clock
                .back
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: n * 16,
                    }),
                    Some(&mut data),
                )
                .is_err()
            {
                return;
            }
            let ticks = std::slice::from_raw_parts(data.cast::<u64>(), n * 2);
            for (n, (&label, pair)) in clock.labels.iter().zip(ticks.chunks_exact(2)).enumerate() {
                if let Some((sample,list)) = prefix {
                    let p = label.2;
                    let pipeline = &clock.names[&p];
                    tracing::info!(target:"victory_gpu::host",sample,list,n=n+1,kind=label.1,pipeline,begin=pair[0],end=pair[1],"bin prefix GPU command");
                    // Save the exact translated bytecode for checking the instructions of each
                    // preceding shader, including direct heap access without a stride-table read.
                    if let Some(dir) = victory_core::env::var_os("VICTORY_BIN_STAGE_DIR")
                        && let Some(stages) = clock.stages.get(&p) {
                        static SAVED: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
                        for shader in stages {
                            let mut saved = SAVED.get_or_init(Default::default).lock().unwrap_or_else(|e|e.into_inner());
                            let hash = &shader.hash;
                            if !saved.contains(hash) && let Some(t) = shader.translated() && std::fs::write(std::path::Path::new(&dir).join(format!("{hash}.dxil")), &t.host.dxil).is_ok() {
                                saved.insert(hash.clone());
                            }
                            tracing::info!(target:"victory_gpu::host",sample,list,n=n+1,hash,"bin prefix GPU stage");
                        }
                    }
                    continue;
                }
                if pair[0] > 0 && pair[1] >= pair[0] {
                    #[cfg(feature = "diagnostics")]
                    if matches!(label.1, STREAM_COPY | STREAM_DRAW | STREAM_MESH)
                        && let Some(calibration) = &correlate
                    {
                        tracing::info!(target:"victory_gpu::host", frame = label.0, kind = label.1,
                            id = label.2, begin_tick = pair[0], end_tick = pair[1],
                            begin_ms = calibration.at(pair[0]), end_ms = calibration.at(pair[1]),
                            "rpf graphics timestamps");
                    }
                    #[cfg(feature = "diagnostics")]
                    if matches!(label.1, STREAM_DRAW | STREAM_MESH) { continue; }
                    let e = sums.entry(label).or_default();
                    e.0 += pair[1] - pair[0];
                    e.1 += 1;
                }
            }
            if let Some(mesh) = &clock.mesh {
                mesh.report(clock, ticks, hz);
            }
            clock.back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        for ((frame, kind, p), (ticks, count)) in sums {
            let us = ticks as f64 * 1e6 / hz as f64;
            if kind == STREAM_COPY {
                tracing::info!(target: "victory_gpu::host", frame, serial = p, us, count, "texture stream GPU copy");
                continue;
            }
            tracing::info!(target:"victory_gpu::host",frame,kind,pipeline=%clock.names[&p],us,count,"GPU effects");
        }
    }
}
