//! Hand the next native upload submission to whichever participant finishes its
//! last dependency. The submitting thread still owns the queue-order lock, the
//! allocator, upload memory, and the following title lists until all jobs join.
use super::{ID3D12CommandList, ID3D12CommandQueue};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::ThreadId;
use std::time::Instant;

fn mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    *MODE.get_or_init(
        || match victory_core::env::var("VICTORY_READY_UPLOAD_WORKER").as_deref() {
            Ok("1") => 1,
            Ok("ab") => 2,
            Ok("ba") => 3,
            _ => 0,
        },
    )
}

struct Dependencies<T> {
    remaining: AtomicUsize,
    item: OnceLock<T>,
}

impl<T> Dependencies<T> {
    fn new() -> Self {
        Self {
            remaining: AtomicUsize::new(2),
            item: OnceLock::new(),
        }
    }
    fn expect_bulk_jobs(&self, count: usize) {
        self.remaining.store(count + 1, Ordering::Relaxed);
    }
    fn complete(&self, ready: impl FnOnce(&T)) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1
            && let Some(item) = self.item.get()
        {
            ready(item);
        }
    }
}

pub(crate) struct Ticket {
    stage: Dependencies<(ID3D12CommandQueue, ID3D12CommandList)>,
    earlier: bool,
    began: Instant,
    parent: ThreadId,
    ready_ns: AtomicU64,
    sent: AtomicBool,
    submitted_ns: AtomicU64,
}

static TOTALS: [[AtomicU64; 7]; 2] = [const { [const { AtomicU64::new(0) }; 7] }; 2];
impl Ticket {
    pub(crate) fn new(bytes: u64) -> Option<Arc<Self>> {
        let mode = mode();
        if mode == 0 || bytes < 4 << 20 {
            return None;
        }
        let block = matches!((crate::frame::current() / 48) % 4, 1 | 2);
        let earlier = match mode {
            1 => true,
            2 => block,
            3 => !block,
            _ => false,
        };
        Some(Self::for_arm(earlier))
    }
    fn for_arm(earlier: bool) -> Arc<Self> {
        Arc::new(Self {
            stage: Dependencies::new(),
            earlier,
            began: Instant::now(),
            parent: std::thread::current().id(),
            ready_ns: AtomicU64::new(0),
            sent: AtomicBool::new(false),
            submitted_ns: AtomicU64::new(0),
        })
    }
    pub(crate) fn earlier(&self) -> bool {
        self.earlier
    }
    pub(crate) fn bulk_jobs(&self, count: usize) {
        self.stage.expect_bulk_jobs(count);
    }
    pub(super) fn closed(&self, queue: &ID3D12CommandQueue, list: Option<&ID3D12CommandList>) {
        if let Some(list) = list {
            self.stage
                .item
                .set((queue.clone(), list.clone()))
                .ok()
                .expect("upload list closed once");
        }
        self.complete();
    }
    pub(crate) fn complete(&self) {
        self.stage.complete(|(queue, list)| {
            self.ready_ns
                .store(self.began.elapsed().as_nanos() as u64, Ordering::Release);
            if self.earlier {
                self.sending();
                // The Acquire/Release join publishes all mapped staging writes and
                // the closed list. No later list/fence is sent until the pool joins.
                unsafe {
                    crate::host::before_send(&queue);
                    queue.ExecuteCommandLists(&[Some(list.clone())]);
                }
                self.submitted_ns
                    .store(self.began.elapsed().as_nanos() as u64, Ordering::Release);
                self.sent.store(true, Ordering::Release);
            }
        });
    }
    fn sending(&self) {
        let now = self.began.elapsed().as_nanos() as u64;
        let row = &TOTALS[usize::from(self.earlier)];
        row[0].fetch_add(1, Ordering::Relaxed);
        row[1].fetch_add(
            u64::from(self.parent != std::thread::current().id()),
            Ordering::Relaxed,
        );
        row[2].fetch_add(now, Ordering::Relaxed);
        row[3].fetch_add(
            now.saturating_sub(self.ready_ns.load(Ordering::Acquire)),
            Ordering::Relaxed,
        );
        if super::graphics_queue_idle() {
            row[4].fetch_add(1, Ordering::Relaxed);
        }
    }
    pub(super) fn caller_must_send(&self) -> bool {
        if self.sent.load(Ordering::Acquire) {
            TOTALS[1][5].fetch_add(
                (self.began.elapsed().as_nanos() as u64)
                    .saturating_sub(self.submitted_ns.load(Ordering::Acquire)),
                Ordering::Relaxed,
            );
            return false;
        }
        if self.earlier {
            TOTALS[1][6].fetch_add(1, Ordering::Relaxed);
        }
        self.sending();
        true
    }
}

pub(crate) fn header(w: &mut impl Write) -> io::Result<()> {
    if mode() != 0 {
        write!(w, ",upload_title_frame")?;
        for name in ["normal", "worker"] {
            write!(
                w,
                ",upload_{name}_sends,upload_{name}_helper,upload_{name}_prep_ns,upload_{name}_ready_ns,upload_{name}_idle,upload_{name}_lead_ns,upload_{name}_fallback"
            )?;
        }
    }
    Ok(())
}
pub(crate) fn frame(w: &mut impl Write) -> io::Result<()> {
    if mode() != 0 {
        write!(w, ",{}", crate::frame::current())?;
        for row in &TOTALS {
            for v in row {
                write!(w, ",{}", v.swap(0, Ordering::Relaxed))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ready_upload_changes_are_visible_in_following_native_list() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
        use windows::core::Interface;
        let host = crate::host::host().expect("native D3D12 fixture");
        for earlier in [false, true] {
            let (upload, ptr) = host.upload_buffer(256).unwrap();
            let destination = host.uav_buffer(256).unwrap();
            let output = host.read_back_buffer(256).unwrap();
            let list = host.new_list().unwrap();
            unsafe {
                list.list.CopyBufferRegion(&destination, 0, &upload, 0, 256);
                list.list.Close().unwrap();
            }
            let commands = list.list.cast().unwrap();
            let following = host.new_list().unwrap();
            unsafe {
                following
                    .list
                    .CopyBufferRegion(&output, 0, &destination, 0, 256);
                following.list.Close().unwrap();
            }
            let ticket = Ticket::for_arm(earlier);
            ticket.bulk_jobs(1);
            ticket.closed(&host.queue, Some(&commands));
            assert!(!ticket.sent.load(Ordering::Acquire));
            let writer = ticket.clone();
            let bytes = ptr as usize;
            std::thread::spawn(move || {
                for i in 0..256 {
                    unsafe {
                        (bytes as *mut u8).add(i).write((i ^ 0x5a) as u8);
                    }
                }
                writer.complete();
            })
            .join()
            .unwrap();
            assert_eq!(ticket.sent.load(Ordering::Acquire), earlier);
            if ticket.caller_must_send() {
                unsafe {
                    host.queue.ExecuteCommandLists(&[Some(commands)]);
                }
            }
            // The normal host path submits and waits for the following list's fence.
            host.execute_sync_internal(&following);
            let mut ptr = std::ptr::null_mut();
            unsafe {
                output
                    .Map(0, Some(&D3D12_RANGE { Begin: 0, End: 256 }), Some(&mut ptr))
                    .unwrap();
                assert!((0..256).all(|i| ptr.cast::<u8>().add(i).read() == (i ^ 0x5a) as u8));
                output.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            }
        }
    }

    #[test]
    fn only_last_ready_participant_can_send_and_fence_follows() {
        for last_is_worker in [false, true] {
            let gate = Arc::new(Dependencies::new());
            gate.expect_bulk_jobs(3);
            let writes = Arc::new([AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)]);
            let sends = Arc::new(AtomicUsize::new(0));
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (go_tx, go_rx) = std::sync::mpsc::channel();
            let main = std::thread::current().id();
            let sender = Arc::new(OnceLock::new());
            let check = || {
                let (w, n, s) = (writes.clone(), sends.clone(), sender.clone());
                move |&closed: &bool| {
                    assert!(closed);
                    assert!(w.iter().all(|v| v.load(Ordering::Relaxed) == 1));
                    assert_eq!(n.fetch_add(1, Ordering::Relaxed), 0);
                    s.set(std::thread::current().id()).unwrap();
                }
            };
            let worker = std::thread::spawn({
                let (g, w, fire) = (gate.clone(), writes.clone(), check());
                move || {
                    for i in 0..2 {
                        w[i].store(1, Ordering::Relaxed);
                        g.complete(&fire);
                    }
                    ready_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    w[2].store(1, Ordering::Relaxed);
                    g.complete(fire);
                }
            });
            ready_rx.recv().unwrap();
            assert_eq!(sends.load(Ordering::Acquire), 0);
            if last_is_worker {
                gate.item.set(true).unwrap();
                gate.complete(check());
                assert_eq!(sends.load(Ordering::Acquire), 0);
                go_tx.send(()).unwrap();
                worker.join().unwrap();
            } else {
                go_tx.send(()).unwrap();
                worker.join().unwrap();
                assert_eq!(sends.load(Ordering::Acquire), 0);
                gate.item.set(true).unwrap();
                gate.complete(check());
            }
            assert_eq!(sends.load(Ordering::Acquire), 1);
            assert_eq!(sender.get() != Some(&main), last_is_worker);
        }
    }
}
