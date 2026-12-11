//! Shader records for the vehicle writer selected by the player's F9.
use crate::host::{HostList, made_host, transition};
use std::collections::BTreeSet;
use std::io::{self, BufWriter, Write};
use victory_shader::emit::facade_lod::{HEADER_BYTES, VEHICLE_RECORDS, WORDS};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

const BYTES: u64 = HEADER_BYTES as u64 + (VEHICLE_RECORDS * WORDS * 4) as u64;

fn header(
    list: &HostList,
    list2: &ID3D12GraphicsCommandList2,
    buffer: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    words: &[(u64, u32)],
) {
    // SAFETY: the list owns the buffer and every written dword is in its header.
    let address = unsafe { buffer.GetGPUVirtualAddress() };
    let mut writes = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: 0, Value: 0 }; 4];
    for (write, &(offset, value)) in writes.iter_mut().zip(words) {
        *write = D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: address + offset,
            Value: value,
        };
    }
    // SAFETY: the private buffer is in the caller's stated prior state.
    // Transition out of UAV orders prior shader accesses before rewriting the
    // header, and the default immediate-write mode orders it before the next draw.
    unsafe {
        list.list
            .ResourceBarrier(&[transition(buffer, before, D3D12_RESOURCE_STATE_COPY_DEST)]);
        list2.WriteBufferImmediate(words.len() as u32, writes.as_ptr(), None);
        list.list.ResourceBarrier(&[transition(
            buffer,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
    }
}

pub(crate) struct Disabled(ID3D12Resource);

impl Disabled {
    pub(crate) fn new(list: &HostList) -> Option<Self> {
        let list2 = list.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let buffer = list.small_uav_buffer(u64::from(HEADER_BYTES))?;
        // Both the pool's placed resource and allocator fallback start in
        // COMMON. small_uav_buffer already emits any needed aliasing barrier.
        header(
            list,
            &list2,
            &buffer,
            D3D12_RESOURCE_STATE_COMMON,
            &[(0, 0), (4, 0), (8, 0), (12, 0)],
        );
        Some(Self(buffer))
    }

    pub(crate) fn address(&self) -> u64 {
        // SAFETY: the disabled binding is a live list-owned buffer.
        unsafe { self.0.GetGPUVirtualAddress() }
    }

    pub(crate) fn close(&self, list: &HostList) {
        // SAFETY: initialization left this resource in UAV state; return it
        // to COMMON so repeating this command list can initialize it again.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &self.0,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }
}

pub(crate) struct Trace {
    buffer: ID3D12Resource,
    readback: Option<ID3D12Resource>,
    requests: BTreeSet<u32>,
    order: Option<(u64, usize)>,
}

impl Trace {
    pub(crate) fn new() -> Option<Self> {
        Some(Self {
            buffer: made_host()?.uav_buffer(BYTES)?,
            readback: None,
            requests: BTreeSet::new(),
            order: None,
        })
    }

    pub(crate) fn arm(
        &mut self,
        list: &HostList,
        root_param: u32,
        request: u32,
        token: u32,
        origin: [u32; 2],
    ) -> bool {
        let [left, top] = origin;
        if request == 0 || token == 0 || left > u32::from(u16::MAX) || top > u32::from(u16::MAX) {
            return false;
        }
        let Ok(list2) = list.list.cast::<ID3D12GraphicsCommandList2>() else {
            return false;
        };
        let origin = left | (top << 16);
        let words = [(0, 0), (4, token), (8, origin), (12, request)];
        let (before, words) = if self.requests.is_empty() {
            (D3D12_RESOURCE_STATE_COMMON, &words[..])
        } else {
            (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, &words[1..])
        };
        header(list, &list2, &self.buffer, before, words);
        self.requests.insert(request);
        // SAFETY: the selected PS signature owns this parameter and the list
        // keeps the buffer alive until reset or deferred-flight retirement.
        unsafe {
            list.list
                .SetGraphicsRootUnorderedAccessView(root_param, self.buffer.GetGPUVirtualAddress())
        };
        true
    }

    pub(crate) fn close(&mut self, list: &HostList) {
        if self.requests.is_empty() {
            return;
        }
        self.readback = made_host().and_then(|host| host.read_back_buffer(BYTES));
        // SAFETY: the private buffer remains in UAV state from the last arm.
        // The transition orders all pixel writes before copying the receipt.
        unsafe {
            if let Some(readback) = &self.readback {
                list.list.ResourceBarrier(&[transition(
                    &self.buffer,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.list
                    .CopyBufferRegion(readback, 0, &self.buffer, 0, BYTES);
                list.list.ResourceBarrier(&[transition(
                    &self.buffer,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            } else {
                list.list.ResourceBarrier(&[transition(
                    &self.buffer,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COMMON,
                )]);
            }
        }
    }

    pub(crate) fn submitted(&mut self, submit: u64, list_index: usize) {
        self.order = Some((submit, list_index));
    }

    pub(crate) fn receipt(&self) -> Option<Receipt> {
        Some(Receipt {
            order: self.order?,
            requests: self.requests.clone(),
            readback: self.readback.clone(),
        })
    }
}

/// A snapshot of the trace's output and GPU ordering. The list keeps the
/// original resources, including when the title submits its recording again.
pub(crate) struct Receipt {
    order: (u64, usize),
    requests: BTreeSet<u32>,
    readback: Option<ID3D12Resource>,
}

impl Receipt {
    pub(crate) fn finish(self) {
        let Some(folder) = crate::screenshot::material_directory() else {
            return;
        };
        let (submit, list_index) = self.order;
        let (status, count, words) = match self.words() {
            Ok(Some((count, words))) => ("complete", count, words),
            Ok(None) => ("readback_unavailable", 0, Vec::new()),
            Err(error) => {
                tracing::warn!(submit, list_index, %error, "could not map F9 vehicle shader result");
                ("map_failed", 0, Vec::new())
            }
        };
        if let Err(error) = self.write(folder, status, count, &words) {
            tracing::warn!(submit, list_index, %error, "could not save F9 vehicle shader result");
        }
    }

    fn words(&self) -> io::Result<Option<(u32, Vec<[u32; WORDS as usize]>)>> {
        let Some(buffer) = &self.readback else {
            return Ok(None);
        };
        let mut ptr = std::ptr::null_mut();
        // SAFETY: only called after the owning host list's GPU fence. The
        // trace allocates and copies exactly BYTES into this readback buffer.
        unsafe {
            buffer
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: BYTES as usize,
                    }),
                    Some(&mut ptr),
                )
                .map_err(io::Error::other)?;
            if ptr.is_null() {
                buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
                return Err(io::Error::other("null F9 vehicle shader readback"));
            }
            let count = ptr.cast::<u32>().read();
            let records = ptr
                .cast::<u8>()
                .add(HEADER_BYTES as usize)
                .cast::<[u32; WORDS as usize]>();
            let data =
                std::slice::from_raw_parts(records, count.min(VEHICLE_RECORDS) as usize).to_vec();
            buffer.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            Ok(Some((count, data)))
        }
    }

    fn write(
        &self,
        folder: &std::path::Path,
        status: &str,
        count: u32,
        words: &[[u32; WORDS as usize]],
    ) -> io::Result<()> {
        let pid = std::process::id();
        let (submit, list_index) = self.order;
        let truncated = count > VEHICLE_RECORDS;
        let invalid_rows = words
            .iter()
            .filter(|row| {
                !matches!(row[27], 3..=5) || row[23] == 0 || !self.requests.contains(&row[22])
            })
            .count();
        std::fs::create_dir_all(folder)?;
        for request_id in &self.requests {
            let stem = format!("p{pid}-r{request_id}-s{submit}-l{list_index}-vehicle-color");
            let temporary = folder.join(format!("{stem}.tmp"));
            let mut file = BufWriter::new(std::fs::File::create(&temporary)?);
            writeln!(
                file,
                r#"{{"schema":2,"type":"status","pid":{pid},"request_id":{request_id},"submit":{submit},"list_index":{list_index},"status":"{status}","list_record_count":{count},"limit":{VEHICLE_RECORDS},"truncated":{truncated},"invalid_rows":{invalid_rows}}}"#
            )?;
            for fields in words
                .iter()
                .filter(|row| row[22] == *request_id && row[23] != 0 && matches!(row[27], 3..=5))
            {
                let kind = fields[27];
                let token = fields[23];
                writeln!(
                    file,
                    r#"{{"schema":2,"type":"record","pid":{pid},"request_id":{request_id},"submit":{submit},"list_index":{list_index},"token":{token},"kind":{kind},"words":{fields:?}}}"#
                )?;
            }
            file.flush()?;
            drop(file);
            std::fs::rename(temporary, folder.join(format!("{stem}.jsonl")))?;
        }
        Ok(())
    }
}
