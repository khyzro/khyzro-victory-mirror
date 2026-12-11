//! Per-process CPU, busiest GPU engine and resident memory, sampled by the caption thread.
use std::{mem::size_of, ptr, time::Instant};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
};
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        Performance::*,
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::{GetActiveProcessorCount, GetCurrentProcess, GetProcessTimes},
    },
};

pub(super) struct Usage {
    gpu: Option<Gpu>,
    last_cpu: Option<(Instant, u64)>,
    processors: u32,
}

impl Usage {
    pub(super) fn new() -> Self {
        Self {
            gpu: Gpu::open(std::process::id()),
            last_cpu: cpu_time(),
            processors: unsafe { GetActiveProcessorCount(u16::MAX) },
        }
    }

    pub(super) fn suffix(&mut self, adapter: Option<&IDXGIAdapter3>) -> String {
        let cpu = cpu_time().and_then(|now| {
            let last = self.last_cpu.replace(now)?;
            let capacity =
                (now.0 - last.0).as_secs_f64() * 10_000_000.0 * f64::from(self.processors);
            (capacity > 0.0).then(|| 100.0 * now.1.saturating_sub(last.1) as f64 / capacity)
        });
        let gpu = self.gpu.as_mut().and_then(Gpu::sample);
        let ram = working_set();
        let vram = adapter.and_then(|adapter| {
            let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            unsafe { adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local) }
                .ok()?;
            Some(local.CurrentUsage)
        });
        let pct = |n: Option<f64>| {
            n.map_or_else(|| "--".to_owned(), |n| format!("{:.0}%", n.clamp(0., 100.)))
        };
        let gib = |n: Option<u64>| {
            n.map_or_else(
                || "--".to_owned(),
                |n| format!("{:.1} GiB", n as f64 / 1_073_741_824.),
            )
        };
        format!(
            " | CPU {} GPU {} | RAM {} VRAM {}",
            pct(cpu),
            pct(gpu),
            gib(ram),
            gib(vram)
        )
    }
}

fn working_set() -> Option<u64> {
    let mut info = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut info, info.cb) };
    (ok != 0).then_some(info.WorkingSetSize as u64)
}

fn cpu_time() -> Option<(Instant, u64)> {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    };
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ok != 0).then(|| (Instant::now(), ticks(kernel) + ticks(user)))
}

struct Gpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    items: Vec<PDH_FMT_COUNTERVALUE_ITEM_W>,
    prefix: Vec<u16>,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

impl Gpu {
    fn open(pid: u32) -> Option<Self> {
        let mut query = ptr::null_mut();
        if unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        // Wildcard counters with just '*' are localized by PDH in the English API.
        // Engine instance names carry the decimal PID followed by an underscore.
        let path: Vec<u16> = r"\GPU Engine(*)\Utilization Percentage"
            .encode_utf16()
            .chain([0])
            .collect();
        let mut gpu = Self {
            query,
            counter: ptr::null_mut(),
            items: Vec::new(),
            prefix: format!("pid_{pid}_").encode_utf16().collect(),
        };
        if unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut gpu.counter) } != 0 {
            return None;
        }
        unsafe {
            PdhCollectQueryData(query);
        }
        Some(gpu)
    }

    fn sample(&mut self) -> Option<f64> {
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let mut bytes = 0;
        let mut count = 0;
        if unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                ptr::null_mut(),
            )
        } != PDH_MORE_DATA
        {
            return None;
        }
        self.items.resize(
            (bytes as usize).div_ceil(size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>()),
            Default::default(),
        );
        if unsafe {
            PdhGetFormattedCounterArrayW(
                self.counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                self.items.as_mut_ptr(),
            )
        } != 0
        {
            return None;
        }
        self.items
            .get(..count as usize)?
            .iter()
            .filter_map(|item| {
                if item.szName.is_null() || item.FmtValue.CStatus > PDH_CSTATUS_NEW_DATA {
                    return None;
                }
                // PDH returns a terminated name. Stop at a mismatch (including NUL).
                if !self
                    .prefix
                    .iter()
                    .enumerate()
                    .all(|(i, &c)| unsafe { *item.szName.add(i) == c })
                {
                    return None;
                }
                let value = unsafe { item.FmtValue.Anonymous.doubleValue };
                value.is_finite().then_some(value)
            })
            .reduce(f64::max)
    }
}
