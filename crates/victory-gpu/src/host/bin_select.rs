//! Read a live root constant without changing the native root signature or its table base.
use super::*;
use crate::descriptor::host::HostHeap;
use std::collections::HashMap;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_BIN_LIVE_ROOTS"))
}

// (Dword in b0, mask of used table entries, mask of entries referencing raw twins).
// All native DXIL handle expressions in these five stages are checked in analyze_boat_bin_prefix.py.
pub(crate) fn layout(hash: &str) -> Option<(usize, u8, u8)> {
    Some(match hash {
        "ce684a9201818f3f" => (4, 0b00011, 0b00001),
        "8bb272e763f76148" => (5, 0b00111, 0b00011),
        "02384a60fda6f2d0" => (5, 0b01111, 0b00111),
        "1f32b2302bce7ce4" => (4, 0b00001, 0),
        "339d476c267c03c7" => (5, 0b11111, 0b01111),
        _ => return None,
    })
}

type Cache = HashMap<(usize, usize), (ID3D12RootSignature, ID3D12PipelineState)>;
fn pipeline(root: &ID3D12RootSignature, word: usize) -> Option<ID3D12PipelineState> {
    use windows::core::Interface;
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    let key = (root.as_raw() as usize, word);
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((_, pso)) = cache.get(&key) {
        return Some(pso.clone());
    }
    let dir = victory_core::env::var_os("VICTORY_BIN_STAGE_DIR")?;
    let bytes = std::fs::read(std::path::Path::new(&dir).join(format!("word{word}.cso"))).ok()?;
    unsafe {
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        };
        let pso = host()?
            .device
            .CreateComputePipelineState::<ID3D12PipelineState>(&desc);
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        let pso = pso
            .map_err(|e| tracing::warn!(word, ?e, "live table probe pipeline"))
            .ok()?;
        cache.insert(key, (root.clone(), pso.clone()));
        Some(pso)
    }
}

pub(super) struct Sample {
    heap: usize,
    frame: u64,
    command: usize,
    hash: String,
    base: u32,
    used: u8,
    raw: u8,
    before: [Option<[u64; 3]>; 5],
    readback: ID3D12Resource,
}

pub(crate) fn record(
    list: &HostList,
    p: &crate::pipeline::host::HostPipeline,
    heap_key: usize,
    heap: &HostHeap,
    words: (u32, u32),
    slots: &mut Vec<(usize, u32, u32)>,
) -> Option<()> {
    let stage = p.stages.first()?;
    let hash = &stage.shader.hash;
    let (word, used, raw) = layout(hash)?;
    let (param, count) = stage.user_data?;
    let command = list.deferred().index_gpu_commands;
    if word >= count as usize || command > 8 {
        return None;
    }
    let pso = pipeline(&p.root, word)?;
    let host = host()?;
    let output = host.uav_buffer(28)?;
    let readback = host.read_back_buffer(28)?;
    let trace = heap.dynamic(1)?;
    slots.push((heap_key, trace, 1));
    heap.raw_uav_at(trace, &output, 0, 28);
    let (old, base) = words;
    let before = std::array::from_fn(|i| {
        let slot = (base.wrapping_add(i as u32 * 32) >> 5).min(2097151);
        heap.probe_physical(slot, raw & (1 << i) != 0)
    });
    unsafe {
        list.list.SetPipelineState(&pso);
        list.list.SetComputeRoot32BitConstant(param, trace, 0);
        list.list.Dispatch(1, 1, 1);
        list.list.SetComputeRoot32BitConstant(param, old, 0);
        list.list.SetPipelineState(p.active_pso());
        list.list.ResourceBarrier(&[transition(
            &output,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyBufferRegion(&readback, 0, &output, 0, 28);
    }
    list.keep(&output);
    list.deferred().bin_selectors.push(Sample {
        heap: heap_key,
        frame: crate::frame::current(),
        command,
        hash: hash.clone(),
        base,
        used,
        raw,
        before,
        readback,
    });
    Some(())
}

impl Sample {
    pub(super) fn report(&self, sample: u64, list: usize) {
        let mut ptr = std::ptr::null_mut();
        let words = unsafe {
            if self
                .readback
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 28 }), Some(&mut ptr))
                .is_err()
                || ptr.is_null()
            {
                return;
            }
            let words = ptr.cast::<[u32; 7]>().read_unaligned();
            self.readback
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            words
        };
        for i in 0..5 {
            if self.used & (1 << i) == 0 {
                continue;
            }
            let raw = self.raw & (1 << i) != 0;
            let slot = words[2 + i];
            let end =
                crate::descriptor::with_heap(self.heap, |h| h.host()?.probe_physical(slot, raw))
                    .flatten();
            let valid = words[0] == 0xb175e1ec
                && words[1] == self.base
                && self.before[i].is_some()
                && end == self.before[i];
            tracing::info!(target:"victory_gpu::host",sample,list,record_frame=self.frame,n=self.command,hash=%self.hash,offset=i*32,raw,slot,root=words[1],expected=self.base,tag=words[0],valid,before_native=self.before[i].map_or(u64::MAX,|s|s[2]),before_rev=self.before[i].map_or(u64::MAX,|s|s[1]),after_rev=end.map_or(u64::MAX,|s|s[1]),native=end.map_or(u64::MAX,|s|s[2]),"bin live GPU table");
        }
    }
}
