//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`victory-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `VICTORY_VIEW_GUARD=0`: each address for itself, as
//! before.

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`VICTORY_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
const fn parts_on() -> bool {
    true
}

impl Shard {
    const fn new() -> Shard {
        Shard { written: BTreeMap::new(), parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()) }
    }

    /// Page `page` was found written by asking `now`: the parts in `parts`
    /// (a bit each). The asking that found it written before (0: none).
    ///
    /// A page's notes only go up: with the journal held alone `now` is the
    /// newest number there is, as it always was; noted under the shared lock
    /// (renderer port #7) another asking with a higher number may have
    /// noted it first.
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        // The bound first: whoever reads the note finds it raised already.
        newest_raise(page, now);
        let before = self.written.get(&page).copied().unwrap_or(0);
        self.written.insert(page, before.max(now));
        if parts == WHOLE || !parts_on() {
            if now >= before {
                self.parts.remove(&page);
            } else if let Some(all) = self.parts.get_mut(&page) {
                all.iter_mut().for_each(|at| *at = (*at).max(now));
            }
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = (*at).max(now);
            }
        }
        before
    }

    /// The parts of `page` written by an asking after `taken`.
    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

/// The pages of a bucket of [`NEWEST`]: 256 KiB.
const NEWEST_SHIFT: u32 = 2;
/// Buckets of [`NEWEST`]: 2 MiB of table, 64 GiB of addresses before two
/// places share one (which only makes the bound looser).
const NEWEST_BUCKETS: usize = 1 << 18;
/// Ranges of more buckets than this are not looked at quickly.
const NEWEST_MOST: usize = 1024;

/// Per bucket of 256 KiB of addresses (direct-mapped, so several places of
/// memory share one): a number at or above the newest note of any page in
/// it. Raised before a note goes in, never lowered (a forgotten page leaves
/// it high, which is only looser). Lets [`nothing_new`] say "nothing new"
/// for a range taken whole without walking its pages and their notes:
/// some 6,000-9,000 refreshes a frame copy nothing, and the walk was most
/// of their cost (`Shadow::nothing_new`, ~3 ms of CPU a frame).
static NEWEST: [std::sync::atomic::AtomicU64; NEWEST_BUCKETS] = [const { std::sync::atomic::AtomicU64::new(0) }; NEWEST_BUCKETS];

fn newest_bucket(page: usize) -> usize {
    (page >> NEWEST_SHIFT) & (NEWEST_BUCKETS - 1)
}

fn newest_raise(page: usize, now: u64) {
    NEWEST[newest_bucket(page)].fetch_max(now, std::sync::atomic::Ordering::AcqRel);
}

/// A number at or above the newest note of pages `[first, last)`; `None`
/// if the range has too many buckets to look at.
fn newest_in(first: usize, last: usize) -> Option<u64> {
    if first >= last {
        return Some(0);
    }
    let (a, b) = (first >> NEWEST_SHIFT, (last - 1) >> NEWEST_SHIFT);
    if b - a >= NEWEST_MOST {
        return None;
    }
    Some((a..=b).map(|k| NEWEST[k & (NEWEST_BUCKETS - 1)].load(std::sync::atomic::Ordering::Acquire)).max().unwrap_or(0))
}

/// Whether [`nothing_new`] looks at [`NEWEST`] first (`VICTORY_QUICK_CLEAN=0`:
/// it walks every range's pages, as before). The same answers: only a
/// "nothing new" the walk would give too is given without it. With
/// `VICTORY_AB` naming it, on and off while the title runs.
fn quick_clean() -> bool {
    crate::toggled!("VICTORY_QUICK_CLEAN")
}

/// Counters of the frame lines alone, a set for each of some threads: the
/// refreshing threads count some 10,000 times a frame, and one set for all of
/// them had every count wait for the line of memory the others wrote.
struct Counts<const N: usize>([CountsOf<N>; 16]);

/// A thread's set, in lines of the processor's memory of its own.
#[repr(align(64))]
struct CountsOf<const N: usize>([std::sync::atomic::AtomicU64; N]);

impl<const N: usize> Counts<N> {
    const fn new() -> Counts<N> {
        Counts([const { CountsOf([const { std::sync::atomic::AtomicU64::new(0) }; N]) }; 16])
    }

    fn add(&self, what: usize, n: u64) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        thread_local!(static MINE: usize = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 16);
        let mine = MINE.try_with(|mine| *mine).unwrap_or(0);
        self.0[mine].0[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }

    /// Each, all sets together, from now on 0.
    fn take(&self) -> [u64; N] {
        std::array::from_fn(|i| self.0.iter().map(|set| set.0[i].swap(0, std::sync::atomic::Ordering::Relaxed)).sum())
    }
}

/// Since the last frame line: refreshes [`nothing_new`] answered from
/// [`NEWEST`], and those it walked.
static QUICK: Counts<2> = Counts::new();

/// [`QUICK`], taken: (answered quickly, walked).
pub(crate) fn quick_counts() -> (u64, u64) {
    let [quick, walked] = QUICK.take();
    (quick, walked)
}

/// The quick half of [`nothing_new`], before the copy's notes are looked
/// at: `Some(true)` if nothing of `[start, end)` was written after asking
/// `ranged` (a range holding it was taken whole then; 0: none), as far as
/// the submission's asking or the blocks' bits know; `Some(false)` if
/// something would have to be asked; `None` if the pages must be walked.
pub(crate) fn nothing_new_quick(start: usize, end: usize, ranged: u64) -> Option<bool> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // Shown by the runtime's table: its changes are known to [`writes`]
    // alone (`crate::soft`), not to the bits and the journal; unless all of
    // the range is known to have none ([`soft_known`]).
    if crate::soft::involved(start, end) {
        if !soft_known() {
            return Some(false);
        }
        if ranged == 0 {
            return if soft_blocks_settled(first, last) { None } else { Some(false) };
        }
        return nothing_new_soft(first, last, ranged);
    }
    let known = published(start, end);
    let j = journal();
    if !known && !j.ahead.holds(first, last) && !local_ahead_holds(first, last) {
        return Some(false);
    }
    if ranged == 0 || !quick_clean() {
        return None;
    }
    match newest_in(first, last) {
        Some(newest) if newest <= ranged => {
            QUICK.add(0, 1);
            Some(true)
        }
        _ => None,
    }
}

/// Proof for private preparation, which may span more than one submission's
/// asking. A journal coverage hit by itself does not show that the CPU
/// could not write after that asking.
pub(crate) fn preupload_unchanged(start: usize, end: usize, asking: u64) -> bool {
    if crate::soft::involved(start, end) {
        return nothing_new_quick(start, end, asking) == Some(true);
    }
    published(start, end)
        && nothing_new_quick(start, end, asking) == Some(true)
        && published(start, end)
}

/// Whether a range that the runtime's table shows in part or whole is said
/// to have nothing new from its bits (`VICTORY_SOFT_KNOWN=0`: asked, as
/// before; A/B-able by that name).
///
/// A range with a table page was asked about in full at every refresh
/// ([`writes`]: the guards, the kernel's marks, the journal and the
/// stamps), ~3,300 times a frame, though 99.4% of what they looked at had
/// nothing new (the "checked / unchanged" of the copies' line): 33 ms a frame
/// of the refreshing threads' time (run play-20261128-124847). Now first:
/// every table page of it is noted quiet and none waits
/// (`crate::soft::settled_word`), so that asking would do nothing to them; the
/// other blocks are known by their bits, as for a range without them; and
/// neither the newest note of a page nor the newest stamp is after the
/// asking that took the range whole. An asking then would find nothing.
fn soft_known() -> bool {
    #[cfg(test)]
    if SOFT_QUIET_OFF_IN_TEST.get() {
        return false;
    }
    crate::toggled!("VICTORY_SOFT_KNOWN")
}

/// Since the last frame line: ranges the table shows in part answered by
/// their bits ([`soft_known`]), and those that were not, by what was the
/// matter first: too long a range, a table page not settled (a view of it not
/// known guarded, or it waits), another block not known by its bit, a note
/// after the asking that took the range, a stamp after it.
static SOFT_KNOWN: Counts<6> = Counts::new();

/// Whether every soft-table page in `[first, last)` is settled (quiet and not
/// waiting) and every non-table block in `[first, last)` is published clean.
fn soft_blocks_settled(first: usize, last: usize) -> bool {
    if last - first > STAMP_MOST || !light() {
        return false;
    }
    for word in first / 64..last.div_ceil(64) {
        let of = in_word(word * 64, first, last);
        let settled = crate::soft::settled_word(word);
        if of & crate::soft::table_word(word) & !settled != 0 {
            return false;
        }
        let known = PUBLISHED.word(word);
        if of & !(settled | known & !BESIDE.word(word)) != 0 {
            return false;
        }
    }
    true
}

/// [`nothing_new_quick`] for a range the table shows in part or whole, pages
/// `[first, last)`: `Some(true)` if bits + coarse high-water marks prove
/// nothing changed after `ranged`; `None` if all blocks are settled/published
/// but a coarse high-water bucket exceeded `ranged` (so per-page check in
/// [`nothing_new`] can still prove clean without asking); `Some(false)` if an
/// asking is needed.
fn nothing_new_soft(first: usize, last: usize, ranged: u64) -> Option<bool> {
    // The blocks first, then what was noted or stamped of them (what opens a
    // view clears its bit before it can be written, and stamps after; a
    // block known clean by its bit changes only through a fault that clears
    // it before).
    let mut matter = if last - first > STAMP_MOST || !light() { 1 } else { 0 };
    if matter == 0 {
        for word in first / 64..last.div_ceil(64) {
            let of = in_word(word * 64, first, last);
            let settled = crate::soft::settled_word(word);
            if of & crate::soft::table_word(word) & !settled != 0 {
                matter = 2;
                break;
            }
            // (As `published` asks: the one bit, then what was put in beside
            // the guard.)
            let known = PUBLISHED.word(word);
            if of & !(settled | known & !BESIDE.word(word)) != 0 {
                matter = 3;
                break;
            }
        }
    }
    if matter == 0 && newest_in(first, last).is_none_or(|newest| newest > ranged) {
        matter = 4;
    }
    if matter == 0 && crate::soft::newest_in(first, last).is_none_or(|newest| newest > ranged) {
        matter = 5;
    }
    SOFT_KNOWN.add(matter, 1);
    match matter {
        0 => {
            QUICK.add(0, 1);
            Some(true)
        }
        4 | 5 => None,
        _ => Some(false),
    }
}

/// The pages of a range [`nothing_new_soft`] looks at, at most.
const STAMP_MOST: usize = 1 << 12;

/// The pages of a part of the journal ([`Notes`]): pieces of
/// `1 << SHARD_SHIFT` pages (64 MiB), every [`SHARDS`]th piece in one part.
const SHARD_SHIFT: u32 = 10;
/// The parts: a bit each in a `u64` ([`shards_of`]).
const SHARDS: usize = 64;

fn shard_of(page: usize) -> usize {
    (page >> SHARD_SHIFT) % SHARDS
}

/// The parts that hold pages `[first, last)`, a bit each.
fn shards_of(first: usize, last: usize) -> u64 {
    if first >= last {
        return 0;
    }
    let (a, b) = (first >> SHARD_SHIFT, (last - 1) >> SHARD_SHIFT);
    if b - a + 1 >= SHARDS {
        return u64::MAX;
    }
    (a..=b).fold(0, |m, piece| m | 1 << (piece % SHARDS))
}

/// The parts that hold `pages`, a bit each.
fn shards_of_pages(pages: impl IntoIterator<Item = usize>) -> u64 {
    pages.into_iter().fold(0, |m, page| m | 1 << shard_of(page))
}

/// The pages' notes, in parts of their own, each under a lock of its own
/// (renderer port #7). Only reached through [`JOURNAL`]: held alone, its
/// holder changes them with no part's lock; held shared, a reader reads a
/// part at a time, and who notes or needs a number that counts holds the
/// parts it touches ([`Notes::hold`]).
struct Notes([RwLock<Shard>; SHARDS]);

/// A part of [`Notes`].
struct Shard {
    /// Page number → the asking that last found it written.
    written: BTreeMap<usize, u64>,
    /// The same for each of a page's sixteen parts ([`KERNEL_PAGE`]), where
    /// the parts are known ([`parts_on`]); a page that is not here was
    /// written whole, as far as anyone knows.
    parts: std::collections::HashMap<usize, [u64; PARTS], std::hash::BuildHasherDefault<PageHash>>,
}

impl Notes {
    const fn new() -> Notes {
        Notes([const { RwLock::new(Shard::new()) }; SHARDS])
    }

    /// A part to read, the journal held shared or alone.
    fn read(&self, shard: usize) -> std::sync::RwLockReadGuard<'_, Shard> {
        if let Ok(s) = self.0[shard].try_read() {
            return s;
        }
        let began = std::time::Instant::now();
        let s = self.0[shard].read().unwrap_or_else(|e| e.into_inner());
        port7_waited(P7_PART_WAITS, began);
        s
    }

    /// See [`Shard::parts_since`].
    #[allow(dead_code)]
    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        self.read(shard_of(page)).parts_since(page, taken)
    }

    /// The notes of pages `[first, last)` in page order, `each` of them
    /// until it says no: whether it never did. A part at a time.
    fn each(&self, first: usize, last: usize, mut each: impl FnMut(usize, u64) -> bool) -> bool {
        // (The pieces walked where they are: this is asked 10,000 times a
        // frame, nearly always of one piece, and the list of them was made
        // each time.)
        match piece_range(first, last) {
            Some(range) => range.into_iter().all(|piece| {
                let (from, to) = piece_of(first, last, piece);
                let s = self.read(shard_of(from));
                s.written.range(from..to).all(|(&p, &w)| each(p, w))
            }),
            None => {
                let mut all: Vec<(usize, u64)> = Vec::new();
                for shard in 0..SHARDS {
                    all.extend(self.read(shard).written.range(first..last).map(|(&p, &w)| (p, w)));
                }
                all.sort_unstable();
                all.into_iter().all(|(p, w)| each(p, w))
            }
        }
    }

    /// The notes of pages `[first, last)` in page order. A part at a time.
    fn range(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        let mut out = Vec::new();
        self.each(first, last, |p, w| {
            put_note(&mut out, (p, w), first, last);
            true
        });
        out
    }

    /// The parts `shards` (a bit each), held until dropped: for writing
    /// (`write`) or reading. Taken in order: whoever waits for a part holds
    /// only lower ones, so no two holders wait for each other.
    fn hold(&self, shards: u64, write: bool) -> Held<'_> {
        let mut held = Held { shards, read: Vec::new(), write: Vec::new() };
        let mut m = shards;
        while m != 0 {
            let shard = m.trailing_zeros() as usize;
            m &= m - 1;
            let lock = &self.0[shard];
            if write {
                let guard = match lock.try_write() {
                    Ok(g) => g,
                    Err(_) => {
                        let began = std::time::Instant::now();
                        let g = lock.write().unwrap_or_else(|e| e.into_inner());
                        port7_waited(P7_PART_WAITS, began);
                        g
                    }
                };
                held.write.push(guard);
            } else {
                held.read.push(self.read(shard));
            }
        }
        held
    }

    /// Take every required shard without waiting. A failed attempt releases
    /// the acquired shards and returns the busy index.
    fn try_hold_writes(&self, shards: u64) -> Result<Held<'_>, usize> {
        let mut held = Held { shards, read: Vec::new(), write: Vec::new() };
        let mut remaining = shards;
        while remaining != 0 {
            let shard = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            let guard = match self.0[shard].try_write() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => return Err(shard),
            };
            held.write.push(guard);
        }
        Ok(held)
    }
}

/// The pieces of pages `[first, last)` in page order, each in one part;
/// `None` for a range of more pieces than is worth walking (then each part
/// is looked at once).
#[cfg(test)]
fn pieces(first: usize, last: usize) -> Option<Vec<(usize, usize)>> {
    piece_range(first, last).map(|range| range.map(|piece| piece_of(first, last, piece)).collect())
}

/// The numbers of the pieces [`pieces`] gives, without the list.
fn piece_range(first: usize, last: usize) -> Option<std::ops::Range<usize>> {
    if first >= last {
        return Some(0..0);
    }
    let (a, b) = (first >> SHARD_SHIFT, (last - 1) >> SHARD_SHIFT);
    if b - a >= 4 * SHARDS {
        return None;
    }
    Some(a..b + 1)
}

/// Of pages `[first, last)`, those in piece `piece`.
fn piece_of(first: usize, last: usize, piece: usize) -> (usize, usize) {
    (first.max(piece << SHARD_SHIFT), last.min((piece + 1) << SHARD_SHIFT))
}

/// Parts of [`Notes`] held ([`Notes::hold`]).
struct Held<'a> {
    shards: u64,
    read: Vec<std::sync::RwLockReadGuard<'a, Shard>>,
    write: Vec<std::sync::RwLockWriteGuard<'a, Shard>>,
}

/// Adds a note of pages `[first, last)` to `out`: with the first, room for as
/// many as there can be, or a first piece of a long range's. (Grown from
/// nothing they were a tenth of what the submitting thread spent in the
/// heap. Most ranges have none, and take no memory.)
pub(crate) fn put_note(out: &mut Vec<(usize, u64)>, note: (usize, u64), first: usize, last: usize) {
    if out.capacity() == 0 {
        out.reserve(last.saturating_sub(first).clamp(1, 128));
    }
    out.push(note);
}

impl Held<'_> {
    /// The place among those held of the part of `page`.
    fn place(&self, page: usize) -> usize {
        let shard = shard_of(page);
        assert!(self.shards >> shard & 1 != 0, "page {page:#x}: its part is not held");
        (self.shards & ((1u64 << shard) - 1)).count_ones() as usize
    }

    fn shard(&self, page: usize) -> &Shard {
        let at = self.place(page);
        if self.write.is_empty() { &self.read[at] } else { &self.write[at] }
    }

    /// See [`Shard::note`]; held for writing.
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        let at = self.place(page);
        self.write[at].note(page, parts, now)
    }

    /// The notes of pages `[first, last)` in page order; their parts held.
    fn range(&self, first: usize, last: usize) -> Vec<(usize, u64)> {
        match piece_range(first, last) {
            Some(range) => {
                let mut all = Vec::new();
                for (from, to) in range.map(|piece| piece_of(first, last, piece)) {
                    for (&p, &w) in self.shard(from).written.range(from..to) {
                        put_note(&mut all, (p, w), first, last);
                    }
                }
                all
            }
            None => {
                let all = if self.write.is_empty() {
                    self.read.iter().flat_map(|s| s.written.range(first..last)).map(|(&p, &w)| (p, w)).collect::<Vec<_>>()
                } else {
                    self.write.iter().flat_map(|s| s.written.range(first..last)).map(|(&p, &w)| (p, w)).collect::<Vec<_>>()
                };
                let mut all = all;
                all.sort_unstable();
                all
            }
        }
    }
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    parts_written_in_views(pages, false)
}

pub(crate) fn parts_written_in_views(pages: &[(usize, u64)], guarded: bool) -> Vec<u16> {
    if pages.is_empty() {
        return Vec::new();
    }
    let j = journal();
    let mut out = Vec::with_capacity(pages.len());
    let mut i = 0;
    while i < pages.len() {
        let shard = shard_of(pages[i].0);
        let mut end = i + 1;
        while end < pages.len() && shard_of(pages[end].0) == shard {
            end += 1;
        }
        // Check soft-table stamps first; only acquire the shard read lock if
        // at least one page in this shard run needs `parts_since`.
        let mut guard: Option<std::sync::RwLockReadGuard<'_, Shard>> = None;
        for &(page, taken) in &pages[i..end] {
            if let Some(soft) = crate::soft::dirty_parts_since(page, taken) {
                let s = guard.get_or_insert_with(|| j.notes.read(shard));
                let native = if s.written.get(&page).is_some_and(|&w| w > taken) {
                    s.parts_since(page, taken)
                } else {
                    0
                };
                out.push(soft | native);
            } else if crate::soft::stamp_of(page).is_some_and(|w| w > taken) {
                out.push(WHOLE);
            } else {
                let s = guard.get_or_insert_with(|| j.notes.read(shard));
                // A short-guard sample is recorded in the ordinary journal.
                // Any other full or unknown write still gives the whole mask.
                let precise = fault_soft_short() && s.parts.contains_key(&page);
                out.push(if !guarded || precise { s.parts_since(page, taken) } else { WHOLE });
            }
        }
        i = end;
    }
    out
}

/// Numbers the askings; 0 is "never". Counted up with the journal held
/// (shared will do: what notes an answer holds it alone).
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn next_asking() -> u64 {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<BTreeMap<usize, u64>>,
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::default(),
    })
}

struct Journal {
    /// Per page, the asking that last found it written, and its parts'
    /// ([`Shard`]).
    notes: std::sync::Arc<Notes>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call.
    ahead: Ahead,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
}

/// Read by many threads at once (a submission's refreshes run on several),
/// written only to note an answer: the kernel is asked, and view memory
/// guarded, with the range held in [`ASKING`] and not under this lock. Under
/// one lock for all of it those threads ran one at a time: 22 of 96 looks at
/// the submitting thread, and one in six of those at the six threads beside
/// it, found it waiting for that lock (run pooloff1).
static JOURNAL: std::sync::LazyLock<RwLock<Journal>> = std::sync::LazyLock::new(|| {
    RwLock::new(Journal {
        notes: std::sync::Arc::new(Notes::new()),
        ahead: Ahead::new(),
        ahead_asked: 0,
        kept: false,
    })
});

impl Journal {
    /// A waiter holds a reference to the notes only while waiting for a
    /// shard. It releases that shard before reacquiring the journal.
    fn update_shard<T>(&mut self, shard: usize, update: impl FnOnce(&mut Shard) -> T) -> T {
        if let Some(notes) = std::sync::Arc::get_mut(&mut self.notes) {
            return update(notes.0[shard].get_mut().unwrap_or_else(|e| e.into_inner()));
        }
        let mut guard = self.notes.0[shard].write().unwrap_or_else(|e| e.into_inner());
        update(&mut guard)
    }

    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        self.update_shard(shard_of(page), |shard| shard.note(page, parts, now))
    }
}

fn landed_wait_outside_journal() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = victory_core::env::var_os("KHYZRO_LANDED_WAIT_OUTSIDE_JOURNAL")
            .is_none_or(|value| value == "1");
        if enabled {
            tracing::info!("streaming note shard waits release the journal");
        }
        enabled
    })
}

fn with_landed_notes<T>(shards: u64, publish: impl FnOnce(&mut Held<'_>) -> T) -> T {
    if !landed_wait_outside_journal() {
        let journal = journal();
        return publish(&mut journal.notes.hold(shards, true));
    }
    loop {
        let journal = journal();
        let shard = match journal.notes.try_hold_writes(shards) {
            Ok(mut held) => return publish(&mut held),
            Err(shard) => shard,
        };
        let notes = journal.notes.clone();
        drop(journal);

        let mut waiting = crate::timeline::span("watch: landed shard wait outside journal");
        waiting.args(shard as u64, std::ptr::from_ref(&notes.0[shard]) as u64);
        let began = std::time::Instant::now();
        // Release the shard before retrying the journal, preserving the
        // journal-before-shard lock order for publication.
        drop(notes.0[shard].write().unwrap_or_else(|e| e.into_inner()));
        port7_waited(P7_PART_WAITS, began);
    }
}

/// The page ranges of [`Journal::ahead`], by their starts, and for each the
/// furthest end of it and those before it: whether one holds a range is
/// found in a few steps. Each refresh asked it two or three times, through
/// all of the ranges (10,000 refreshes a frame, a few hundred ranges).
struct Ahead {
    ranges: Vec<(usize, usize)>,
    most: Vec<usize>,
}

impl Ahead {
    const fn new() -> Ahead {
        Ahead { ranges: Vec::new(), most: Vec::new() }
    }

    fn set(&mut self, mut ranges: Vec<(usize, usize)>) {
        ranges.sort_unstable();
        self.most.clear();
        let mut most = 0;
        self.most.extend(ranges.iter().map(|r| {
            most = most.max(r.1);
            most
        }));
        self.ranges = ranges;
    }

    fn clear(&mut self) {
        self.ranges.clear();
        self.most.clear();
    }

    fn take(&mut self) -> Vec<(usize, usize)> {
        self.most.clear();
        std::mem::take(&mut self.ranges)
    }

    /// Whether one of the ranges holds pages `[first, last)`.
    fn holds(&self, first: usize, last: usize) -> bool {
        // Those that start at `first` or before; of them the furthest end.
        let n = self.ranges.partition_point(|r| r.0 <= first);
        n > 0 && self.most[n - 1] >= last
    }
}

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    let began = std::time::Instant::now();
    let j = waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()));
    port7_waited(P7_READ_WAITS, began);
    j
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    port7_count(P7_ALONE, 1);
    if let Ok(j) = JOURNAL.try_write() {
        return j;
    }
    let began = std::time::Instant::now();
    let j = waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner()));
    port7_waited(P7_ALONE_WAITS, began);
    j
}

/// Renderer port #7 (`VICTORY_PORT_JOURNAL=1`, off by default; read here,
/// and A/B-able in one run with `VICTORY_AB=<s>,VICTORY_PORT_JOURNAL`): the
/// journal's lock no longer makes the threads that read it wait for those
/// that note in it, nor those for each other, unless the standing asking
/// changes. (The switch also covers `crate::port_journal`'s heaps' records.)
///
/// What it was (runs guard-4, merge-4; ports 1, 2, 5, 6 on): every note in
/// the journal ([`JOURNAL`]) took it alone: the answers of askings found
/// written (`writes`, a submission's one asking, what shaders put in beside a
/// guard), and also what has nothing to change: each title buffer copy told
/// ([`wrote`]) with no asking standing, every flush's [`ask_ahead_done`] and
/// [`ask_once_end`]. 200 such takings a frame waited, 3-3.6 ms; the readers
/// (a refresh's every look, ~10,000 a frame on seven threads) waited 480
/// times, 5.4-5.9 ms; ~2.8 ms of it was the submitting thread's.
///
/// What it is with the switch: the pages' notes are in [`SHARDS`] parts of
/// their own ([`Notes`]), each with a lock of its own. What changes the
/// standing asking (its ranges, its number, whether it stands) still takes
/// the journal alone, and so does what our steps write while it stands
/// ([`wrote`], which moves its number). Noting an answer takes the journal
/// shared and the parts of its pages for writing ([`Notes::hold`]): an
/// asking about a range (`writes`), what shaders put in beside a guard
/// ([`landed_beside`]), and the pages a submission's asking found (noted
/// before its ranges and number are set, alone and briefly). What has
/// nothing to change looks first under the shared lock.
///
/// Why nothing is lost: an answer `(number, pages)` must hold every note of
/// a lower number of those pages. A number is taken only holding the parts
/// of the pages it notes or answers for (who takes a fresh number to answer
/// with holds the parts of its range for reading, switch or not), so a note
/// of a lower number is in, or its number is higher. The standing asking's
/// number is set with the journal held alone, after every shared holder that
/// took a lower one let go. A page's note only goes up ([`Shard::note`]).
/// Parts are taken in order, the journal's lock before them and never while
/// holding them, and no holder of a part waits for anything else: no two
/// wait for each other. Tests: `port7_tests`.
///
/// Measured (Series S, ports 1, 2, 5, 6 on; reports/PORT-PATCH-7.md): the
/// journal's waits 8-9 ms a frame of all threads -> ~0.8 ms (for parts), the
/// lane's 1.0 -> 0.0 ms; with the heaps' records (`crate::port_journal`)
/// the lane works 42.9 -> 40.4 ms and the frame is 1.3-2.9 ms faster in the
/// same run (A/B p7-1, p7-2), 46.1 -> 45.1-45.2 ms across runs.
pub(crate) fn port_journal() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PORT_JOURNAL") {
        return on;
    }
    #[cfg(test)]
    if PORT_JOURNAL_IN_TEST.get() {
        return true;
    }
    // Read here: the switch of renderer port #7.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var("VICTORY_PORT_JOURNAL").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(test)]
thread_local! {
    /// [`port_journal`], for what this thread does.
    pub(crate) static PORT_JOURNAL_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

thread_local! {
    /// Whether this thread is the submitting lane ("victory-submit").
    static ON_LANE: bool = std::thread::current().name() == Some("victory-submit");
}

/// Renderer port #7's counts since the last line: takings of the journal
/// alone; of them, those that waited and nanoseconds; waits for it shared
/// and nanoseconds; the lane's waits for it (both kinds) and nanoseconds;
/// takings alone found needless and left out; notings done shared; waits for
/// a part and nanoseconds.
static PORT7: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];
const P7_ALONE: usize = 0;
/// (A count and its nanoseconds next to it, as the others below.)
const P7_ALONE_WAITS: usize = 1;
const P7_READ_WAITS: usize = 3;
const P7_LANE_WAITS: usize = 5;
const P7_SKIPPED: usize = 7;
const P7_SHARED_NOTES: usize = 8;
const P7_PART_WAITS: usize = 9;

fn port7_count(what: usize, n: u64) {
    PORT7[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// A wait of kind `what` (a count, its nanoseconds next) that began then.
fn port7_waited(what: usize, began: std::time::Instant) {
    let ns = began.elapsed().as_nanos() as u64;
    port7_count(what, 1);
    port7_count(what + 1, ns);
    if what != P7_PART_WAITS && ON_LANE.with(|l| *l) {
        port7_count(P7_LANE_WAITS, 1);
        port7_count(P7_LANE_WAITS + 1, ns);
    }
}

/// Renderer port #7's journal counts, taken ([`crate::port_journal::line`]).
pub(crate) struct Port7Counts([u64; 12]);

pub(crate) fn port_journal_counts() -> Port7Counts {
    Port7Counts(std::array::from_fn(|i| PORT7[i].swap(0, std::sync::atomic::Ordering::Relaxed)))
}

impl Port7Counts {
    /// For the line, per frame.
    pub(crate) fn per_frame(&self, frames: f64) -> String {
        let n = |i: usize| self.0[i] as f64 / frames;
        let ms = |i: usize| self.0[i] as f64 / 1e6 / frames;
        format!(
            "the lane waited for its lock {:.1} times, {:.2} ms; all threads waited to take it alone {:.1} times ({:.2} ms) of {:.1} \
             takings alone, shared {:.1} times ({:.2} ms); {:.1} takings alone found needless, {:.1} notings done shared, {:.1} waits \
             for a part ({:.2} ms)",
            n(P7_LANE_WAITS),
            ms(P7_LANE_WAITS + 1),
            n(P7_ALONE_WAITS),
            ms(P7_ALONE_WAITS + 1),
            n(P7_ALONE),
            n(P7_READ_WAITS),
            ms(P7_READ_WAITS + 1),
            n(P7_SKIPPED),
            n(P7_SHARED_NOTES),
            n(P7_PART_WAITS),
            ms(P7_PART_WAITS + 1),
        )
    }
}

/// Since the last line: waits and nanoseconds of waiting, of all threads, for
/// the ranges held ([`ASKING`]), the journal to read it, the journal to note
/// in it, and the guards (faults of the title's among them).
#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(_: usize, f: impl FnOnce() -> T) -> T {
    f()
}

/// [`WAITS`], taken, for the log: per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    format!("ranges held {}, journal read {}, journal noted in {}, guards {}", of(0), of(1), of(2), of(3))
}

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

fn asking_lock(overlaps: impl Fn(&(usize, usize)) -> bool) -> std::sync::MutexGuard<'static, Vec<(usize, usize)>> {
    let held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
    if !held.iter().any(&overlaps) {
        return held;
    }
    waited(0, || {
        let mut held = held;
        while held.iter().any(&overlaps) {
            held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
        }
        held
    })
}

/// Pages `[first, last)` held in [`ASKING`] until dropped.
struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
        let mut held = asking_lock(|&(a, b)| a < last && first < b);
        held.push((first, last));
        Asking(first, last)
    }

    #[cfg(test)]
    fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

/// Claims a submission's query ranges together. Other askers keep using
/// disjoint pages while these ranges are held through journal publication.
/// Based on MiniVI #324.
struct AskingRanges(Vec<(usize, usize)>);

impl AskingRanges {
    fn hold(ranges: Vec<(usize, usize)>) -> Self {
        let ranges = merge_page_ranges(ranges);
        if !ranges.is_empty() {
            let mut held = asking_lock(|&(first, last)| {
                let next = ranges.partition_point(|&(_, end)| end <= first);
                ranges.get(next).is_some_and(|&(start, _)| start < last)
            });
            held.extend_from_slice(&ranges);
        }
        Self(ranges)
    }
}

impl Drop for AskingRanges {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|range| self.0.binary_search(range).is_err());
        drop(held);
        ASKING.1.notify_all();
    }
}

thread_local! {
    /// Room for the kernel's answer.
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether an asking walks the pages without the kernel's reset, and resets
/// only the pages it found written after (`VICTORY_ASK_NORESET=1`; off by
/// default). What is answered is the same: a page found written is reset
/// before the caller copies it, so a write after the walk is in the copy or
/// seen by the next asking; a page not found is not reset.
fn no_reset() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_NORESET") {
        return on;
    }
    // Read here: askings that reset only what they found.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_ASK_NORESET").is_some_and(|v| v == "1"))
}

/// Resets the write watch of the 4 KiB pages at `found` (in order), a run of
/// neighbours at a time.
fn reset_found(found: &[usize]) {
    use windows_sys::Win32::System::Memory::ResetWriteWatch;
    let mut i = 0;
    while i < found.len() {
        let mut k = i + 1;
        while k < found.len() && found[k] == found[k - 1] + KERNEL_PAGE {
            k += 1;
        }
        // SAFETY: pages the kernel just reported write-watched.
        unsafe { ResetWriteWatch(found[i] as *const _, (k - i) * KERNEL_PAGE) };
        i = k;
    }
}

/// Whether a submission's askings are made on several threads at once
/// (`VICTORY_ASK_SPREAD=1`; off by default): the same askings of the same
/// ranges, all held by the asking thread meanwhile.
fn spread() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_ASK_SPREAD") {
        return on;
    }
    // Read here: askings on several threads.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_ASK_SPREAD").is_some_and(|v| v == "1"))
}

/// `each(i)` for every `i` below `n`, on the threads kept for landing if
/// [`spread`] and there are enough; what each returns, in order.
fn spread_each<T: Send>(n: usize, each: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if !spread() || n < 4 {
        return (0..n).map(each).collect();
    }
    let out: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
    crate::land::each_under(n, &|i| {
        let v = each(i);
        *out[i].lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
    });
    out.into_iter().filter_map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner())).collect()
}

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation. The caller holds the range ([`Asking`]).
fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let mut count = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < count {
            found.resize(count, 0);
        }
        let mut granularity = 0;
        let track_reservations = cfg!(feature = "diagnostics") || watch_reservations_on();
        if track_reservations {
            WATCH_RESERVATION_STATS[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let keep = no_reset();
        // SAFETY: the answer buffer holds `count` entries.
        let failed = unsafe {
            GetWriteWatch(
                if keep { 0 } else { WRITE_WATCH_FLAG_RESET },
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        } != 0;
        #[cfg(feature = "diagnostics")]
        {
            let elapsed = started.elapsed().as_nanos() as u64;
            tally(10, u64::from(failed));
            tally(11, elapsed);
        }
        if failed {
            if track_reservations {
                let reservations = WATCH_RESERVATIONS.read().unwrap_or_else(|e| e.into_inner());
                if last > watch_reservation_limit(&reservations, first) {
                    WATCH_RESERVATION_STATS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    #[cfg(feature = "diagnostics")]
                    WATCH_RESERVATION_STATS[2].fetch_add(
                        started.elapsed().as_nanos() as u64,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
            }
            // (On the timeline: how many askings the kernel refuses.)
            crate::timeline::span("asking refused").end();
            return None;
        }
        if keep {
            reset_found(&found[..count]);
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
        }
        #[cfg(feature = "diagnostics")]
        KERNEL_PARTS[1].fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        #[cfg(feature = "diagnostics")]
        KERNEL_PARTS[0].fetch_add(pages.len() as u64, std::sync::atomic::Ordering::Relaxed);
        Some(pages)
    })
}

/// Since the last frame line (diagnostics): 64 KiB pages the kernel reported written, and the
/// 4 KiB parts of them it reported.
#[cfg(feature = "diagnostics")]
pub(crate) static KERNEL_PARTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Ranges of one submission closer than this are asked about together
/// (`VICTORY_ASK_NEAR`, on: 512 KiB; `0`: 8 MiB, as before).
///
/// 8 MiB rested on a call that resets written pages costing 30 to 70
/// microseconds whatever its range. Measured apart from the game (a program of
/// its own, 9950X3D, twelve processors busy besides): a call costs 0.3 us, and
/// 0.5 us for every MiB it walks (1.1 with every processor busy), and 1.9 to
/// 3.6 us for a written page that stands alone (the processors are told to
/// forget it; a tenth of that for pages that lie together), however the
/// ranges are cut. So walking 8 MiB that nobody refreshes costs 4 to 9 us, to
/// save a call of 0.3. (On several threads at once the calls wait for each
/// other: 32 of them take one thread 86 us and seven threads 200.)
///
/// What it is worth: not measured in the game. A submission asks about 120 MB
/// on average, 2.1 GB a frame in 300 calls, 3.4 to 3.9 ms of the submitting
/// thread (play-20261128-170540). Cut by this bound, a tenth to a fifth of the
/// walking is between ranges of copies like a captured frame's, picked at
/// random: some 0.1 to 0.4 ms. The frame line says how much there is
/// ([`alone_line`], diagnostics).
///
/// What is asked is every range a submission refreshes, either way. What lies
/// between is asked by whoever refreshes it: its pages stay written in the
/// kernel's account until then.
fn ahead_gap() -> usize {
    #[cfg(test)]
    if let Some(near) = NEAR_IN_TEST.get() {
        return if near { NEAR_GAP } else { WIDE_GAP };
    }
    NEAR_GAP
}

const NEAR_GAP: usize = (512 << 10) / PAGE;
#[cfg(test)]
const WIDE_GAP: usize = (8 << 20) / PAGE;

#[cfg(test)]
thread_local! {
    /// [`ahead_gap`], for what this thread asks.
    pub(crate) static NEAR_IN_TEST: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Since the last frame line: KiB submissions' askings covered that nobody
/// asked for (between ranges asked about together).
#[cfg(feature = "diagnostics")]
static BETWEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `ranges` (page ranges) without those that lie in another: what is left to
/// ask about one by one.
fn not_in_another(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    // By start, the longer first: what lies in another lies in one before it.
    ranges.sort_unstable_by_key(|r| (r.0, std::cmp::Reverse(r.1)));
    let mut furthest = 0;
    ranges.retain(|r| {
        let new = r.1 > furthest;
        furthest = furthest.max(r.1);
        new
    });
    ranges
}

/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// Exact byte bounds registered when XMem reserves write-watched memory.
/// The bounds guide batching. The kernel query still handles unknown ranges
/// and mappings that changed after planning. Based on ReVIctory's registry.
static WATCH_RESERVATIONS: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());

fn watch_reservations_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_WATCH_RESERVATIONS").is_some_and(|v| v == "1"))
}

pub fn title_memory_watched(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let Some(end) = at.checked_add(len) else { return };
    let mut reservations = WATCH_RESERVATIONS.write().unwrap_or_else(|e| e.into_inner());
    reservations.retain(|&(start, stop)| stop <= at || end <= start);
    let slot = reservations.partition_point(|&(start, _)| start < at);
    reservations.insert(slot, (at, end));
}

fn watch_reservation_freed(at: usize) {
    let mut reservations = WATCH_RESERVATIONS.write().unwrap_or_else(|e| e.into_inner());
    if let Ok(slot) = reservations.binary_search_by_key(&at, |&(start, _)| start) {
        reservations.remove(slot);
    }
}

/// Whether these pages are inside one private write-watched reservation.
/// The kernel query is still authoritative if the mapping changed.
fn private_watch_contains(first: usize, last: usize) -> bool {
    let reservations = WATCH_RESERVATIONS.read().unwrap_or_else(|e| e.into_inner());
    let start = first * PAGE;
    let end = last * PAGE;
    let next = reservations.partition_point(|&(at, _)| at <= start);
    next > 0 && end <= reservations[next - 1].1
}

/// The end of the current reservation, or the start of the next known one.
/// A query ending at the boundary stays within the same allocation.
fn watch_reservation_limit(reservations: &[(usize, usize)], first: usize) -> usize {
    let at = first * PAGE;
    let next = reservations.partition_point(|&(start, _)| start <= at);
    if next > 0 && at < reservations[next - 1].1 {
        return reservations[next - 1].1 / PAGE;
    }
    reservations.get(next).map_or(usize::MAX, |&(start, _)| start / PAGE)
}

static WATCH_RESERVATION_STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

pub(crate) fn reservation_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    const TARGET: &str = if cfg!(feature = "diagnostics") {
        victory_core::logging::STATS_TARGET
    } else {
        "victory_gpu::host"
    };
    let enabled = watch_reservations_on();
    if !(cfg!(feature = "diagnostics") || enabled) || !tracing::enabled!(target: TARGET, tracing::Level::INFO) {
        return;
    }
    let [splits, refused, ns, queries] = WATCH_RESERVATION_STATS.each_ref().map(|i| i.swap(0, Relaxed) as f64 / frames);
    let known = WATCH_RESERVATIONS.read().unwrap_or_else(|e| e.into_inner()).len();
    tracing::info!(target: TARGET, enabled, known,
        queries_per_frame = queries, splits_per_frame = splits, refused_crossing_per_frame = refused,
        refused_crossing_ms_per_frame = cfg!(feature = "diagnostics").then_some(ns / 1e6),
        "write-watch reservation bounds");
}

struct SubmissionRun {
    pieces: std::ops::Range<usize>,
    pages: (usize, usize),
}

fn write_watch_pieces(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    ranges
        .iter()
        // Known views and soft pages would make the kernel refuse the query.
        .filter(|r| {
            r.0 < r.1
                && !published(r.0, r.1)
                && !refused_as_view(r.0, r.1)
                && !gpu_only(r.0, r.1)
                && !crate::soft::involved(r.0, r.1)
        })
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect()
}

/// The kernel also queries and resets any pages in the gaps between pieces.
fn submission_runs(pieces: &[(usize, usize)], include_singletons: bool, count_gaps: bool) -> Vec<SubmissionRun> {
    let reservations = (pieces.len() > 1 && watch_reservations_on())
        .then(|| WATCH_RESERVATIONS.read().unwrap_or_else(|e| e.into_inner()));
    plan_submission_runs(pieces, include_singletons, count_gaps, reservations.as_deref().map_or(&[], Vec::as_slice))
}

fn plan_submission_runs(
    pieces: &[(usize, usize)],
    include_singletons: bool,
    _count_gaps: bool,
    reservations: &[(usize, usize)],
) -> Vec<SubmissionRun> {
    let mut runs = Vec::new();
    let gap = ahead_gap();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let limit = watch_reservation_limit(reservations, first);
        let mut last = pieces[i].1;
        let mut k = i + 1;
        #[cfg(feature = "diagnostics")]
        let mut between = 0;
        while k < pieces.len()
            && pieces[k].0 <= last + gap
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            if last.max(pieces[k].1) > limit {
                WATCH_RESERVATION_STATS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            #[cfg(feature = "diagnostics")]
            {
                between += pieces[k].0.saturating_sub(last);
            }
            last = last.max(pieces[k].1);
            k += 1;
        }
        if include_singletons || k - i > 1 {
            #[cfg(feature = "diagnostics")]
            if _count_gaps && k - i > 1 {
                BETWEEN.fetch_add((between * (PAGE >> 10)) as u64, std::sync::atomic::Ordering::Relaxed);
            }
            runs.push(SubmissionRun { pieces: i..k, pages: (first, last) });
        }
        i = k;
    }
    runs
}

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in run 14). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`. Check BEFORE allocating/filtering/sorting!
    if journal().kept {
        return;
    }
    let mut pieces = write_watch_pieces(ranges);
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    let runs = submission_runs(&pieces, false, true);
    let _asking = AskingRanges::hold(runs.iter().map(|run| run.pages).collect());
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    for (a, w) in spread_each(runs.len(), |r| {
        let (mut a, mut w) = (Vec::new(), Vec::new());
        ask_run(&pieces[runs[r].pieces.clone()], &mut a, &mut w);
        (a, w)
    }) {
        asked.extend(a);
        written.extend(w);
    }
    note_hot(&written);
    if port_journal() {
        // Renderer port #7: the pages noted shared, under their parts; then
        // the number and the ranges, alone (no shared holder with a lower
        // number is left by then).
        let now = note_shared(&written);
        let mut j = journal_mut();
        j.ahead_asked = now;
        j.ahead.set(asked);
        return;
    }
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead.set(asked);
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
}

/// Whether a submission-wide [`ask_once`] asking is currently active (in which
/// case per-flush [`ask_ahead`] is a no-op).
pub(crate) fn once_kept() -> bool {
    journal().kept
}

/// Renderer port #7: notes `written` (pages and their parts) as found by an
/// asking with a number taken now, holding the journal shared and their
/// parts for writing; the number.
fn note_shared(written: &[(usize, u16)]) -> u64 {
    let j = journal();
    let mut held = j.notes.hold(shards_of_pages(written.iter().map(|w| w.0)), true);
    let now = next_asking();
    for &(page, parts) in written {
        held.note(page, parts, now);
    }
    port7_count(P7_SHARED_NOTES, 1);
    now
}

/// Whether the kernel would refuse to ask about `[start, end)` for its view
/// memory (renderer port #6): read-only by our hand, or known a view
/// ([`VIEWS`]). Such a range is left to [`writes`], which goes to the guards
/// at once; asked with others it failed their asking too, which was then
/// asked again by halves.
fn refused_as_view(start: usize, end: usize) -> bool {
    if !port_guard() || !light() {
        return false;
    }
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let refused = PROTECTED.any(first, last) || VIEWS.any(first, last);
    if refused {
        port6_count(P6_NOT_ASKED, 1);
    }
    refused
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in run 75 the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether a thread asks, between a submission's askings, about the memory
/// they found written (`VICTORY_ASK_EARLY=<ms>` between its rounds; off
/// unless given: in run cpu-2 the submissions' own askings were none the
/// cheaper for its 650 a frame, 12 to 18 ms where 9 were).
///
/// An asking's cost is the pages it finds written and resets, some 1.4
/// microseconds each, and the title writes 7,000 a frame: the first
/// submission that refreshes its 174 MB heap stood 8 to 10 ms in one call
/// (session play-1125-0203). Asked a little at a time while the title
/// records, the same pages are in the journal when the submission comes, and
/// its own asking finds those written since.
///
/// Nothing is seen later than before: a page goes into the journal as found
/// written by an asking of its own number, as from any thread that asks, and
/// the submission still asks for itself. A page the title writes again after
/// such a round faults once more.
fn early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match victory_core::env::var("VICTORY_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

/// The pieces of memory (by [`EARLY_PIECE`] pages) that submissions' askings
/// found written lately: how many pages each, halved every round of 64.
static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it.
static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-early".into()).spawn(move || ask_early(every));
    });
}

fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    // So many rounds without a submission's asking: wait for one.
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            // The most written: a piece with a few pages is as dear to ask as
            // one with many.
            let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= 16).map(|(&p, &n)| (n, p)).collect();
            most.sort_unstable_by(|a, b| b.cmp(a));
            most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            // (A submission's asking stands: what it holds is answered from
            // the journal, and costs nothing here.)
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(Relaxed);
    }
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    // Renderer port #7: nothing to change is seen shared.
    if port_journal() {
        let j = journal();
        if j.kept || j.ahead.ranges.is_empty() {
            port7_count(P7_SKIPPED, 1);
            return;
        }
    }
    let mut j = journal_mut();
    if !j.kept {
        j.ahead.clear();
    }
}

/// Whether a submission asks the kernel once, before its first refresh,
/// about every range its lists refresh (`VICTORY_ASK_ONCE=1`; off by
/// default).
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. With the switch the journal answers all of them from one
/// asking made when the submission starts.
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default since run 81 (with card buffers: 375-450 ms a frame
    // against 573-647, the picture unchanged over four minutes);
    // `VICTORY_ASK_ONCE=0` asks per range, as before.
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_ASK_ONCE").is_none_or(|v| v != "0"))
}

/// With [`once`]: asks about `ranges` (everything a submission's lists
/// refresh) in a single pass (coalesced runs + singleton ranges together),
/// and lets that asking stand until [`ask_once_end`].
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    let spent = crate::timeline::span("asking: ahead");
    ask_once_end();
    let pieces = not_in_another(write_watch_pieces(ranges));
    let runs = submission_runs(&pieces, true, true);
    let _asking = AskingRanges::hold(runs.iter().map(|run| run.pages).collect());
    ask_once_held(&pieces, &runs);
    spent.end();
}

/// Runs the prepared queries and publishes their results with the ranges held.
fn ask_once_held(pieces: &[(usize, usize)], runs: &[SubmissionRun]) {
    if runs.is_empty() {
        return;
    }
    let (mut ahead, mut written) = (Vec::new(), Vec::new());
    for (a, w) in spread_each(runs.len(), |r| {
        let (mut a, mut w) = (Vec::new(), Vec::new());
        ask_run_all(&pieces[runs[r].pieces.clone()], &mut a, &mut w);
        (a, w)
    }) {
        ahead.extend(a);
        written.extend(w);
    }
    note_hot(&written);
    if port_journal() {
        let now = note_shared(&written);
        let mut j = journal_mut();
        j.ahead_asked = now;
        j.kept = !ahead.is_empty();
        j.ahead.set(ahead);
        return;
    }
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    j.ahead.set(ahead);
}

#[cfg(test)]
fn ask_rest(ranges: &[(usize, usize)], held: bool) {
    let _all = (!held).then(Asking::hold_all);
    let mut ahead = {
        let mut j = journal_mut();
        j.ahead.take()
    };
    let mut written = Vec::new();
    let mut alone_ranges: Vec<(usize, usize)> = Vec::new();
    let mut held_ahead = Ahead::new();
    held_ahead.set(std::mem::take(&mut ahead));
    for &(start, end) in ranges {
        if start >= end || published(start, end) || refused_as_view(start, end) || gpu_only(start, end) {
            continue;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if !held_ahead.holds(first, last) {
            alone_ranges.push((first, last));
        }
    }
    let alone_ranges = not_in_another(alone_ranges);
    let mut ahead = held_ahead.take();
    let answers = spread_each(alone_ranges.len(), |r| {
        let (first, last) = alone_ranges[r];
        kernel_written(first, last)
    });
    for (&(first, last), found) in alone_ranges.iter().zip(answers) {
        if let Some(pages) = found {
            written.extend(pages);
            ahead.push((first, last));
        }
    }
    note_hot(&written);
    if port_journal() {
        let now = note_shared(&written);
        let mut j = journal_mut();
        j.ahead_asked = now;
        j.kept = !ahead.is_empty();
        j.ahead.set(ahead);
        return;
    }
    let mut j = journal_mut();
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    j.kept = !ahead.is_empty();
    j.ahead.set(ahead);
}

/// Like [`ask_run`], also asking singleton pieces so [`ask_once`] completes
/// in a single parallel pass and a single journal commit.
fn ask_run_all(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.is_empty() {
        return;
    }
    if pieces.len() == 1 {
        let (first, last) = pieces[0];
        #[cfg(feature = "diagnostics")]
        let asking = std::time::Instant::now();
        let found = kernel_written(first, last);
        #[cfg(feature = "diagnostics")]
        alone(first * PAGE, last * PAGE, found.as_ref().map_or(0, Vec::len), asking.elapsed());
        if let Some(pages) = found {
            written.extend(pages);
            asked.push((first, last));
        }
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run_all(a, asked, written);
    ask_run_all(b, asked, written);
}

/// Diagnostics: the ranges a submission's asking asks about alone
/// ([`ask_rest`]), by (start, end): askings, 64 KiB pages found written,
/// microseconds.
#[cfg(feature = "diagnostics")]
static ALONE: Mutex<Option<std::collections::HashMap<(usize, usize), (u64, u64, u64)>>> = Mutex::new(None);

#[cfg(feature = "diagnostics")]
fn alone(start: usize, end: usize, pages: usize, took: std::time::Duration) {
    let mut all = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let e = all.get_or_insert_with(Default::default).entry((start, end)).or_default();
    *e = (e.0 + 1, e.1 + pages as u64, e.2 + took.as_micros() as u64);
}

/// Diagnostics, for the frame lines: [`ALONE`] per frame, the busiest.
#[cfg(feature = "diagnostics")]
pub(crate) fn alone_line(frames: f64) {
    let all = ALONE.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    if all.is_empty() {
        return;
    }
    let (n, pages, us) = all.values().fold((0, 0, 0), |s, v| (s.0 + v.0, s.1 + v.1, s.2 + v.2));
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable_by_key(|(_, v)| std::cmp::Reverse(v.2));
    let top: Vec<String> = all
        .iter()
        .take(12)
        .map(|((s, e), (k, p, u))| {
            format!("{s:#x}+{:#x} {:.1}x {:.1} pages {:.2} ms", e - s, *k as f64 / frames, *p as f64 / frames, *u as f64 / 1e3 / frames)
        })
        .collect();
    let between = BETWEEN.swap(0, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        "ranges a submission's asking asks about alone, per frame: {:.1} askings of {} ranges, {:.1} pages of 64 KiB found written, \
         {:.2} ms; {:.1} MB that nobody asked for between those asked about together (VICTORY_ASK_NEAR); the costliest: {}",
        n as f64 / frames,
        all.len(),
        pages as f64 / frames,
        us as f64 / 1e3 / frames,
        between as f64 / 1024.0 / frames,
        top.join("; ")
    );
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    // Renderer port #7: none standing is seen shared.
    if port_journal() && !journal().kept {
        port7_count(P7_SKIPPED, 1);
        return;
    }
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        j.ahead.clear();
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    if len != 0 {
        note_our_write(at, len);
        crate::recomp_mem::invalidate_synced(at as u64, len as u64);
    }
    // Renderer port #7: with no asking standing there is nothing to note,
    // which is seen shared. (Standing, its number moves: alone, as before.)
    if port_journal() && (len == 0 || !journal().kept) {
        port7_count(P7_SKIPPED, 1);
        return;
    }
    let mut j = journal_mut();
    if !j.kept || len == 0 {
        return;
    }
    let now = next_asking();
    // What is copied from now on counts as copied after these writes (fork
    // PR 410): answers older than the writes in them made every refresh
    // until the next asking copy the pages again.
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.note(other / PAGE, WHOLE, now);
        }
    }
}

// ---------------------------------------------------------------------------
// R2: submission-time asking and our-write invalidation tracking.

/// Buckets for [`DIRECT_WRITE_BUCKET`] and [`ANY_WRITE_BUCKET`]: 256 KiB per
/// bucket (`NEWEST_SHIFT`), 16 GiB of address space before two places share
/// one (sharing only makes the check more conservative).
const OUR_WRITE_BUCKETS: usize = 1 << 16;

/// Monotonic generation for our own writes to title memory (landings, title
/// copies, read-backs, kernel reads, remaps).
static OUR_WRITE_NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
/// Generation bumped when a step may write anywhere in title memory (`Step::Run`).
static OUR_WRITE_GLOBAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Number of direct writes of ours currently in flight (`OurWriteGuard` / `KernelWrite`).
static OUR_WRITES_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// Per 256 KiB bucket: latest generation of a direct write of ours (one that
/// sets kernel write-watch bits or changes mappings without noting the journal).
static DIRECT_WRITE_BUCKET: [std::sync::atomic::AtomicU64; OUR_WRITE_BUCKETS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; OUR_WRITE_BUCKETS];
/// Per 256 KiB bucket: latest generation of any write of ours, including
/// `landed_beside` (which notes the journal, so early asks need not re-ask the
/// kernel, while early fills must re-read title memory).
static ANY_WRITE_BUCKET: [std::sync::atomic::AtomicU64; OUR_WRITE_BUCKETS] =
    [const { std::sync::atomic::AtomicU64::new(0) }; OUR_WRITE_BUCKETS];

/// Whether our own writes are noted at all: only where something is prepared
/// ahead that they may make stale. (Landings, our buffer copies and the
/// title's reads come by some ten thousand times a frame. The same answer for
/// the whole run: what a guard begins it ends.)
fn our_writes_noted() -> bool {
    cfg!(test) || crate::host::prep::wanted()
}

fn bump_write_buckets(table: &[std::sync::atomic::AtomicU64; OUR_WRITE_BUCKETS], first: usize, last: usize, epoch: u64) {
    if first >= last {
        return;
    }
    let (a, b) = (first >> NEWEST_SHIFT, (last - 1) >> NEWEST_SHIFT);
    if b - a >= OUR_WRITE_BUCKETS {
        OUR_WRITE_GLOBAL.fetch_max(epoch, std::sync::atomic::Ordering::AcqRel);
        return;
    }
    for bucket in a..=b {
        table[bucket & (OUR_WRITE_BUCKETS - 1)].fetch_max(epoch, std::sync::atomic::Ordering::AcqRel);
    }
}

fn buckets_clean(
    table: &[std::sync::atomic::AtomicU64; OUR_WRITE_BUCKETS],
    first: usize,
    last: usize,
    gen_before: u64,
) -> bool {
    if first >= last {
        return true;
    }
    if OUR_WRITE_GLOBAL.load(std::sync::atomic::Ordering::Acquire) > gen_before {
        return false;
    }
    if OUR_WRITES_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        return false;
    }
    let (a, b) = (first >> NEWEST_SHIFT, (last - 1) >> NEWEST_SHIFT);
    if b - a >= NEWEST_MOST {
        return false;
    }
    (a..=b).all(|bucket| table[bucket & (OUR_WRITE_BUCKETS - 1)].load(std::sync::atomic::Ordering::Acquire) <= gen_before)
}

/// Snapshot of our-write generation before an early asking or early copy begins.
pub(crate) fn our_write_gen() -> u64 {
    OUR_WRITE_NEXT.load(std::sync::atomic::Ordering::Acquire)
}

/// RAII guard held around a direct write of ours into title memory `[at, at + len)`.
/// While held, `OUR_WRITES_ACTIVE > 0`; on drop (after the bytes are in title
/// memory), bumps both `DIRECT_WRITE_BUCKET` and `ANY_WRITE_BUCKET` for the
/// range and any aliases so any earlier early-ask/fill/texture covering it is
/// re-checked at the submission's turn.
pub(crate) struct OurWriteGuard {
    at: usize,
    len: usize,
}

impl Drop for OurWriteGuard {
    fn drop(&mut self) {
        if self.len == 0 || !our_writes_noted() {
            return;
        }
        note_our_write(self.at, self.len);
        OUR_WRITES_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Begins a direct write of ours into title memory `[at, at + len)`.
pub(crate) fn our_write_guard(at: usize, len: usize) -> OurWriteGuard {
    if len != 0 && our_writes_noted() {
        OUR_WRITES_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    OurWriteGuard { at, len }
}

/// Notes that our own code directly wrote or remapped `[at, at + len)`.
pub(crate) fn note_our_write(at: usize, len: usize) {
    if len == 0 || !our_writes_noted() {
        return;
    }
    let epoch = OUR_WRITE_NEXT.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
    bump_write_buckets(&DIRECT_WRITE_BUCKET, first, last, epoch);
    bump_write_buckets(&ANY_WRITE_BUCKET, first, last, epoch);
    for (_, others) in elsewhere(at, len) {
        for other in others {
            let p = other / PAGE;
            bump_write_buckets(&DIRECT_WRITE_BUCKET, p, p + 1, epoch);
            bump_write_buckets(&ANY_WRITE_BUCKET, p, p + 1, epoch);
        }
    }
}

/// Notes that `landed_beside` wrote `spans` (and their aliases) via another
/// view: `JOURNAL.notes` already has those pages, so only `ANY_WRITE_BUCKET`
/// is bumped (invalidating early fills without forcing a kernel
/// `GetWriteWatch` re-ask).
fn note_beside_write(spans: &[(usize, usize)], aliases: &[(usize, Vec<usize>)]) {
    if spans.is_empty() || !our_writes_noted() {
        return;
    }
    let epoch = OUR_WRITE_NEXT.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    for &(at, len) in spans {
        if len == 0 {
            continue;
        }
        let (first, last) = (at / PAGE, at.saturating_add(len).div_ceil(PAGE));
        bump_write_buckets(&ANY_WRITE_BUCKET, first, last, epoch);
    }
    for (_, others) in aliases {
        for &other in others {
            let p = other / PAGE;
            bump_write_buckets(&ANY_WRITE_BUCKET, p, p + 1, epoch);
        }
    }
}

/// The card wrote title memory `[at, at + len)`, which it has in place, with
/// nothing for the write watch to know: fills made ahead from it are made
/// again.
pub(crate) fn note_other_bytes(at: usize, len: usize) {
    if len != 0 && our_writes_noted() {
        note_beside_write(&[(at, len)], &elsewhere(at, len));
    }
}

/// The runtime's table shows other pages at `[at, at + len)`, or none: fills
/// made ahead from there are made again. (No lock is taken: the runtime holds
/// its table's.)
pub(crate) fn note_other_pages(at: usize, len: usize) {
    if len != 0 {
        note_beside_write(&[(at, len)], &[]);
    }
}

/// Notes a write of ours whose destination range is unknown (e.g. `Step::Run`):
/// invalidates every earlier early ask and fill.
pub(crate) fn note_global_our_write() {
    if !our_writes_noted() {
        return;
    }
    let epoch = OUR_WRITE_NEXT.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    OUR_WRITE_GLOBAL.fetch_max(epoch, std::sync::atomic::Ordering::AcqRel);
}

/// Whether no direct write of ours (landing, title copy, remap, kernel read)
/// touched 64 KiB pages `[first, last)` after `gen_before`, nor is any direct
/// write currently in flight.
pub(crate) fn our_direct_writes_clean(first: usize, last: usize, gen_before: u64) -> bool {
    buckets_clean(&DIRECT_WRITE_BUCKET, first, last, gen_before)
}

/// Whether no write of ours (including `landed_beside`) touched byte range
/// `[start, end)` after `gen_before`, nor is any direct write in flight.
pub(crate) fn our_any_writes_clean(start: usize, end: usize, gen_before: u64) -> bool {
    if start >= end {
        return true;
    }
    buckets_clean(&ANY_WRITE_BUCKET, start / PAGE, end.div_ceil(PAGE), gen_before)
}

thread_local! {
    /// Per-thread ahead-asked page ranges for R2 early-copy workers: checked
    /// alongside `JOURNAL.ahead` so early copies answer from `JOURNAL.notes`
    /// without touching the lane's `JOURNAL.ahead` / `JOURNAL.kept`.
    static LOCAL_AHEAD: std::cell::RefCell<Option<Ahead>> = const { std::cell::RefCell::new(None) };
}

fn local_ahead_holds(first: usize, last: usize) -> bool {
    LOCAL_AHEAD.with(|cell| cell.borrow().as_ref().is_some_and(|ahead| ahead.holds(first, last)))
}

/// Runs `f` with `covered` (sorted, merged 64 KiB page ranges from an
/// [`EarlyAsk`]) installed in this thread's `LOCAL_AHEAD`.
pub(crate) fn with_local_ahead<R>(covered: &[(usize, usize)], f: impl FnOnce() -> R) -> R {
    struct Reset(Option<Ahead>);
    impl Drop for Reset {
        fn drop(&mut self) {
            LOCAL_AHEAD.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let mut ahead = Ahead::new();
    ahead.set(covered.to_vec());
    let prev = LOCAL_AHEAD.with(|cell| cell.borrow_mut().replace(ahead));
    let _reset = Reset(prev);
    f()
}

/// Result of asking the kernel write watch at submission time (R2).
pub(crate) struct EarlyAsk {
    /// Journal asking number under which dirty pages were noted.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) asked_at: u64,
    /// Snapshot of [`our_write_gen`] captured before any `GetWriteWatch` call.
    pub(crate) our_write_gen: u64,
    /// Sorted, merged 64 KiB page ranges `(first, last)` asked from the kernel.
    pub(crate) covered: Vec<(usize, usize)>,
    /// Number of kernel-asked ranges covered.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) asked_ranges: u64,
    /// Number of 64 KiB pages found written during the early ask.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) written_pages: u64,
}

impl EarlyAsk {
    /// Whether `covered` holds 64 KiB page range `[first, last)`.
    pub(crate) fn holds(&self, first: usize, last: usize) -> bool {
        let i = self.covered.partition_point(|r| r.0 <= first);
        i > 0 && self.covered[i - 1].1 >= last
    }
}

/// Merges overlapping or adjacent `(first, last)` page ranges in sorted order.
pub(crate) fn merge_page_ranges(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut used = 0;
    for index in 0..ranges.len() {
        let (first, last) = ranges[index];
        match ranges[..used].last_mut() {
            Some(prev) if first <= prev.1 => prev.1 = prev.1.max(last),
            _ => {
                ranges[used] = (first, last);
                used += 1;
            }
        }
    }
    ranges.truncate(used);
    ranges
}

/// Whether `[start, end)` is skipped by kernel write-watch askings (empty,
/// already published by guards, known view memory, or GPU-only).
pub(crate) fn skipped_by_kernel(start: usize, end: usize) -> bool {
    start >= end || published(start, end) || refused_as_view(start, end) || gpu_only(start, end)
}

/// Asks the kernel write watch about `ranges` (byte spans `(start, end)`)
/// ahead of a submission's turn on the lane (R2). Holds one run at a time
/// and leaves `JOURNAL.ahead` / `JOURNAL.kept` to the submission lane.
/// Notes every dirty page into `JOURNAL.notes` under a fresh monotonic asking
/// number so no write is ever lost for any earlier or later submission.
/// Checks `stop` between kernel runs so it yields promptly if the lane reaches
/// this submission.
///
/// Each run's answer is noted while its pages are still held ([`ASKING`]): the
/// asking forgets what it answers, and who asks about one of them before the
/// answer is in (the lane for a submission ahead of this one, a worker for
/// another) would be told that nothing was written, and copy nothing.
pub(crate) fn ask_early_ranges(ranges: &[(usize, usize)], stop: &std::sync::atomic::AtomicBool) -> EarlyAsk {
    let gen_before = our_write_gen();
    let mut pieces = write_watch_pieces(ranges);
    if pieces.is_empty() {
        return EarlyAsk {
            asked_at: 0,
            our_write_gen: gen_before,
            covered: Vec::new(),
            asked_ranges: 0,
            written_pages: 0,
        };
    }
    pieces.sort_unstable();
    let runs = submission_runs(&pieces, true, false);
    let mut asked: Vec<(usize, usize)> = Vec::new();
    let (mut asked_at, mut written_pages) = (0, 0);
    for run in runs {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let mut written: Vec<(usize, u16)> = Vec::new();
        let slice = &pieces[run.pieces];
        let (run_first, run_last) = run.pages;
        let _hold = Asking::hold(run_first, run_last);
        if slice.len() >= 2 {
            let before = asked.len();
            ask_run(slice, &mut asked, &mut written);
            // Any individual piece not covered by `ask_run` (e.g., a split left
            // a single piece alone) is asked here too so it joins `covered`.
            let mut covered_now = Ahead::new();
            covered_now.set(asked[before..].to_vec());
            let mut singles: Vec<(usize, usize)> = slice
                .iter()
                .copied()
                .filter(|&(f, l)| !covered_now.holds(f, l))
                .collect();
            singles = not_in_another(singles);
            for (f, l) in singles {
                if let Some(pages) = kernel_written(f, l) {
                    written.extend(pages);
                    asked.push((f, l));
                }
            }
        } else {
            let (f, l) = slice[0];
            if let Some(pages) = kernel_written(f, l) {
                written.extend(pages);
                asked.push((f, l));
            }
        }
        note_hot(&written);
        written_pages += written.len() as u64;
        // (With nothing to note the journal's lock is not taken alone.)
        if port_journal() || written.is_empty() {
            asked_at = note_shared(&written);
        } else {
            let mut j = journal_mut();
            asked_at = next_asking();
            for (page, parts) in written {
                j.note(page, parts, asked_at);
            }
        }
    }
    let covered = merge_page_ranges(asked);
    let asked_ranges = covered.len() as u64;
    EarlyAsk { asked_at, our_write_gen: gen_before, covered, asked_ranges, written_pages }
}

/// Counts from [`install_early_and_ask`].
#[derive(Default, Clone, Copy)]
pub(crate) struct EarlyInstallStats {
    pub(crate) reused_ranges: u64,
    pub(crate) missing_ranges: u64,
    pub(crate) check_diffs: u64,
    pub(crate) check_pages: u64,
}

/// On the lane, installs `valid_covered` (64 KiB page ranges already asked at
/// submit and verified free of intervening our-writes and wait-floor advances)
/// and asks the kernel only for `missing_ranges` (byte spans).
///
/// With `check == true`, re-asks every range in `valid_covered` from the
/// kernel at the turn, counts and logs any pages found written between submit
/// and the turn, and notes them into the journal so check mode is lossless.
pub(crate) fn install_early_and_ask(
    valid_covered: &[(usize, usize)],
    missing_ranges: &[(usize, usize)],
    check: bool,
) -> EarlyInstallStats {
    if !once() {
        return EarlyInstallStats::default();
    }
    let mut stats = EarlyInstallStats {
        reused_ranges: valid_covered.len() as u64,
        missing_ranges: missing_ranges.len() as u64,
        ..Default::default()
    };
    ask_once_end();
    let mut all_covered: Vec<(usize, usize)> = valid_covered.to_vec();
    let mut extra_written: Vec<(usize, u16)> = Vec::new();
    let checks = check && !valid_covered.is_empty();
    let pieces = not_in_another(write_watch_pieces(missing_ranges));
    let runs = submission_runs(&pieces, true, true);
    // Keep reused ranges stable while installing them alongside freshly reset
    // ranges. Hold both through the final journal publication.
    let _asking = (checks || !missing_ranges.is_empty()).then(|| {
        AskingRanges::hold(valid_covered.iter().copied().chain(runs.iter().map(|run| run.pages)).collect())
    });
    if checks {
        for &(first, last) in valid_covered {
            if let Some(pages) = kernel_written(first, last)
                && !pages.is_empty()
            {
                stats.check_diffs += 1;
                stats.check_pages += pages.len() as u64;
                static LOGGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 32 {
                    tracing::warn!(
                        range = format_args!("{:#x}..{:#x}", first * PAGE, last * PAGE),
                        pages = pages.len(),
                        first_page = format_args!("{:#x}", pages[0].0 * PAGE),
                        "R2 check mode: pages written between submit-time ask and turn"
                    );
                }
                extra_written.extend(pages);
            }
        }
    }
    if !missing_ranges.is_empty() {
        ask_once_held(&pieces, &runs);
        let mut j = journal_mut();
        let newly = j.ahead.take();
        all_covered.extend(newly);
        let all_covered = merge_page_ranges(all_covered);
        let now = next_asking();
        for (page, parts) in extra_written {
            j.note(page, parts, now);
        }
        j.ahead_asked = now;
        j.kept = !all_covered.is_empty();
        j.ahead.set(all_covered);
        return stats;
    }
    let all_covered = merge_page_ranges(all_covered);
    if !extra_written.is_empty() && port_journal() {
        let _ = note_shared(&extra_written);
        extra_written.clear();
    }
    let mut j = journal_mut();
    let now = next_asking();
    for (page, parts) in extra_written {
        j.note(page, parts, now);
    }
    j.ahead_asked = now;
    j.kept = !all_covered.is_empty();
    j.ahead.set(all_covered);
    stats
}

/// The blocks of `[at, at + len)` whose pages the title shows at other
/// addresses too, and there.
fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() || len == 0 {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere(at / BLOCK * BLOCK, at.saturating_add(len))
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`]. Adds what was
/// asked to `asked` and the pages found written to `written`.
fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written);
    ask_run(b, asked, written);
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
pub(crate) fn asked(start: usize, end: usize) -> Option<(u64, Vec<(usize, u64)>)> {
    // (The runtime's table's changes are not in the journal: `writes`.)
    if crate::soft::involved(start, end) {
        return None;
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    j.ahead.holds(first, last).then(|| (j.ahead_asked, j.notes.range(first, last)))
}

/// Attribute occasional slow refreshes without logging the normal path.
#[inline]
fn watch_tail<T>(_phase: &'static str, _start: usize, _end: usize, work: impl FnOnce() -> T) -> T {
    #[cfg(feature = "diagnostics")]
    if tracing::enabled!(target: "victory::watch_tail", tracing::Level::INFO) {
        let began = std::time::Instant::now();
        let result = work();
        let us = began.elapsed().as_micros() as u64;
        if us >= 750 {
            let thread = std::thread::current();
            tracing::info!(target: "victory::watch_tail", phase = _phase, start = _start, end = _end,
                us, worker = thread.name().unwrap_or("unnamed"));
        }
        return result;
    }
    work()
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    // Only the GPU uses it: never written by the title, whatever shows it
    // (also through the runtime's table: as without it).
    if gpu_only(start, end) {
        return Some((next_asking(), Vec::new()));
    }
    // Shown by the runtime's table (`crate::soft`) in part or whole: no view
    // to ask about there; its changes are the runtime's notices, put into
    // what the guards say of the rest.
    if crate::soft::involved(start, end) {
        // Alone: nothing else to ask.
        if let Some(known) = watch_tail("soft notes", start, end, || crate::soft::writes(start, end)) {
            return Some(known);
        }
        watch_tail("guard mixed views", start, end, || crate::soft::before_merge(start, end));
        return writes_of_views(start, end, guarded)
            .map(|answer| watch_tail("merge soft notes", start, end, || crate::soft::merge(start, end, answer)));
    }
    writes_of_views(start, end, guarded)
}

/// [`writes`] as the guards and the kernel answer it.
fn writes_of_views(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    // Only the GPU uses it: watched, and never written by the title. (No
    // guard is set, nor the kernel asked.)
    if gpu_only(start, end) {
        return Some((next_asking(), Vec::new()));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // Asked ahead with the submission's other ranges: the journal has it.
    // (The standing number changes only with the journal held alone, so its
    // notes are all in: a part at a time will do.)
    let ahead = |j: &Journal| j.ahead.holds(first, last).then(|| (j.ahead_asked, j.notes.range(first, last)));
    // A fresh number and the notes of the range, its parts held meanwhile
    // (renderer port #7, switch or not: who notes shared takes its number
    // holding the parts it notes in).
    let fresh = || {
        let j = journal();
        let held = j.notes.hold(shards_of(first, last), false);
        (next_asking(), held.range(first, last))
    };
    if let Some(known) = watch_tail("submission journal", start, end, || ahead(&journal())) {
        return Some(known);
    }
    if local_ahead_holds(first, last) {
        return Some(watch_tail("journal page notes", start, end, fresh));
    }
    // Read-only since an asking noted it: the bits first, then the journal.
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        return Some(watch_tail("journal page notes", start, end, fresh));
    }
    // Renderer port #6: view memory, which the kernel would refuse, and the
    // caller does not ask the guards (textures, which then guard by a way of
    // their own): no kernel call, ~300 a frame (run guard-2).
    if !guarded && refused_as_view(start, end) {
        return None;
    }
    // Asked, and the answer noted, with the range held: nothing else asks
    // about any of it in between.
    let _range = watch_tail("overlapping page query", start, end, || Asking::hold(first, last));
    if let Some(known) = watch_tail("submission journal", start, end, || ahead(&journal())) {
        return Some(known);
    }
    if local_ahead_holds(first, last) {
        return Some(watch_tail("journal page notes", start, end, fresh));
    }
    let mut guards_asked = false;
    // (View memory read-only by our hand: the kernel would refuse. With
    // renderer port #6 also view memory known as such, [`VIEWS`].)
    let protected = guarded && light() && PROTECTED.any(first, last);
    let viewed = guarded && !protected && known_views(first, last);
    if viewed {
        port6_count(P6_NOT_ASKED, 1);
    }
    // A newly allocated private page can reuse an address once marked as
    // a view. Prefer the kernel for the verified private reservation.
    let refuses_view = protected || viewed;
    let private = refuses_view && private_watch_contains(first, last);
    let ask_kernel = || watch_tail("kernel write watch", start, end, || kernel_written(first, last));
    let pages = match if refuses_view && !private { None } else { ask_kernel() } {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            // A verified private allocation may be temporarily unavailable
            // to GetWriteWatch. The caller's full-compare path is safe here.
            if !guarded || private {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            let mut written = watch_tail("guard pages", start, end, || guard(first * PAGE, last * PAGE))
                .map(|pages| pages.into_iter().filter_map(|p| {
                    let mask = short_guard_parts(p);
                    (mask != 0).then_some((p, mask))
                }).collect::<Vec<_>>());
            if written.is_none() && viewed {
                // Not a view after all (other memory there now): forgotten as
                // one, and the kernel asked as before.
                (first..last).for_each(|block| VIEWS.clear(block));
                if let Some(pages) = ask_kernel() {
                    guards_asked = false;
                    written = Some(pages);
                }
            }
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        // Nothing written: if the guards answered and any blocks of `[first, last)`
        // are clean or known placeholder holes without `PUBLISHED` bits yet, publish
        // them now so subsequent refreshes hit `published()` in O(1).
        if guards_asked && light() && !published(first * PAGE, last * PAGE) {
            publish_range(first, last);
        }
        // Nothing to note: the others may go on reading.
        return Some(watch_tail("journal page notes", start, end, fresh));
    }
    let answer = watch_tail("publish page notes", start, end, || if port_journal() {
        // Renderer port #7: shared, the range's parts held for writing (the
        // range is held too: no other asking notes any of it meanwhile).
        let j = journal();
        let mut held = j.notes.hold(shards_of(first, last) | shards_of_pages(pages.iter().map(|p| p.0)), true);
        let now = next_asking();
        for &(page, parts) in &pages {
            held.note(page, parts, now);
        }
        port7_count(P7_SHARED_NOTES, 1);
        (now, held.range(first, last))
    } else {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        (now, j.notes.range(first, last))
    });
    // Noted: what the guards made clean of it is known by its bits from
    // now on. (The range is still held: no other asking of any of it came
    // between.)
    if guards_asked && light() {
        publish(&pages.iter().map(|p| p.0).collect::<Vec<_>>());
    }
    Some(answer)
}

/// Whether nothing of `[start, end)` was written that a copy with the notes
/// `copied` (the asking after which each page from page `base` on was taken)
/// and `ranged` (the asking after which a range that holds this one was
/// taken whole, or 0) does not hold, as [`writes`] would answer with nothing
/// asked: the submission's asking covers the range, or its blocks are known
/// by their bits. `false` if something would have to be asked.
pub(crate) fn nothing_new(start: usize, end: usize, base: usize, copied: &[u64], ranged: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if crate::soft::involved(start, end) {
        if !soft_known() || !soft_blocks_settled(first, last) {
            return false;
        }
        let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
            return false;
        };
        if ranged == 0 && taken.contains(&0) {
            return false;
        }
        QUICK.add(1, 1);
        let j = journal();
        return j.notes.each(first, last, |page, write| write <= taken[page - first].max(ranged))
            && crate::soft::stamps_each(first, last, |page, write| write <= taken[page - first].max(ranged));
    }
    QUICK.add(1, 1);
    // The bits first, then the journal, as in `writes`.
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let j = journal();
    if !known && !j.ahead.holds(first, last) && !local_ahead_holds(first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
        return false;
    };
    (ranged != 0 || taken.iter().all(|&at| at != 0))
        && j.notes.each(first, last, |page, write| write <= taken[page - first].max(ranged))
}

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        // A descriptor heap can overlap many small buffer views. Hold each
        // query's pages through journal publication, but release that range
        // before asking the next group so small refreshes can make progress.
        const TAKE_BYTES: usize = 4 << 20;
        let mut pages = Vec::new();
        let mut start = from;
        while start < to {
            let end = (start & !(PAGE - 1)).saturating_add(TAKE_BYTES).min(to);
            let Some((_, changed)) = writes(start, end, true) else {
                // A split can start in a different kind of mapping. Retry
                // the original query; earlier answers remain in the journal.
                if end < to || start > from {
                    let Some((_, whole)) = writes(from, to, true) else {
                        return Vec::new();
                    };
                    pages = whole;
                    break;
                }
                return Vec::new();
            };
            pages.extend(changed);
            start = end;
        }
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(&page).copied();
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            // Keep partial pages dirty: the caller has not taken the rest.
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.insert(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        // Of a page taken before, the parts written since, where they are
        // known (`VICTORY_TAKE_PARTS=0`: the page).
        let parts = if crate::toggled!("VICTORY_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            let mut parts = if last == 0 { WHOLE } else { parts };
            while parts != 0 {
                let first = parts.trailing_zeros() as usize;
                let past = first + (!(parts >> first)).trailing_zeros() as usize;
                parts &= if past >= PARTS { 0 } else { u16::MAX << past };
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past.min(PARTS) * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Whether the refreshes of host copies go the light way
/// (`VICTORY_LIGHT_REFRESH=0`: as before): view memory nothing wrote since
/// it was last asked about is known by its bits ([`PUBLISHED`]), a copy
/// nothing of whose range changed is told so before any thread is woken
/// for it (`crate::host`, `Shadow::nothing_new`), and the ends of a range,
/// pages the range holds in part, are not copied again at every refresh
/// (`Shadow::copy_stale`).
///
/// A frame asked about view memory some 1,500 times, for nearly all of it
/// to hear that nothing was written, on up to seven threads at once, each
/// asking under the guards' one lock and behind [`ASKING`]'s: 94 ms a frame
/// of all threads' time (run record-1), most of it waiting.
pub(crate) fn light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_LIGHT_REFRESH").is_none_or(|v| v != "0"))
}

/// Renderer port #6 (`VICTORY_PORT_GUARD=1`, off by default; read here, and
/// A/B-able in one run with `VICTORY_AB=<s>,VICTORY_PORT_GUARD`): the guards'
/// one lock no longer makes the title's write faults, and the refreshes'
/// looks at view memory, wait for one another.
///
/// What it was (run best-1, Series S, ports 1, 2 and 5 on): some 350 write
/// faults a frame, each taking [`GUARDS`] alone to give one block its write
/// access back, and some 220 refreshes a frame guarding view memory block by
/// block under the same lock (every `VirtualProtect` of theirs under it):
/// 450 waits for the lock, 58-62 ms a frame of all threads' time, 20 of it the
/// refreshes' (2.5-4.5 ms of the submitting thread's), the rest the title's
/// threads, mostly queued behind one another.
///
/// What it is with the switch: [`GUARDS`] is a lock for readers and one
/// writer. The sets of blocks in it are of atomic words, so what changes a
/// block's state needs no lock of all of them: a block's own claim does
/// ([`BUSY`]). A fault, a refresh guarding its range and a block made known
/// by its bits ([`publish`]) take the lock shared and the claims of the
/// blocks they change, so they wait only for those who change the same
/// block (a `VirtualProtect` of it) and for the few things that still take
/// the lock alone (a mapping changed, a kernel read, memory freed, the holes
/// looked at, ...), which take no claims: holding the lock alone, nobody
/// holds one. Who waits for a claim holds no other claim, or only claims of
/// lower blocks (faults take theirs in order); who holds claims and wants
/// more only tries for them (a refresh: what it cannot claim it leaves as it
/// is, written, told so at the next asking), so no two wait for each other.
///
/// Also with the switch:
/// - view memory is not asked of the kernel, which refuses it
///   ([`VIEWS`]; ~300 refused askings a frame);
/// - the planning of a submission's refreshes is made beside the submitting
///   thread ([`port_guard_plan`]);
/// - only if asked for (`VICTORY_GUARD_HOT=<ms>`, [`hot_rest`]): a block the
///   title writes again soon after each time it was taken rests longer.
///   Measured worse (run guard-6: 45.6 -> 47.8 ms a frame): off.
pub(crate) fn port_guard() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PORT_GUARD") {
        return on;
    }
    #[cfg(test)]
    if PORT_GUARD_IN_TEST.get() {
        return true;
    }
    // Read here: the switch of renderer port #6.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var("VICTORY_PORT_GUARD").is_ok_and(|v| v.trim() == "1"))
}

/// With renderer port #6: whether a submission's look at which refreshes
/// copy nothing (`Shadow::nothing_new`, before the threads are woken for the
/// others) is made on the threads beside the submitting one, as it already
/// was for more than 256 refreshes (`VICTORY_PORT_GUARD_PLAN=0`: on the
/// submitting thread, as before; A/B-able by that name).
///
/// A look walks the journal's every page ever written in the range; one
/// submission a frame spent up to 6 ms in it alone, the six threads beside it
/// idle (runs lane-1, guard-3).
pub(crate) fn port_guard_plan() -> bool {
    if !port_guard() {
        return false;
    }
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_PORT_GUARD_PLAN") {
        return on;
    }
    // Read here: renderer port #6's planning beside the submitting thread.
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_PORT_GUARD_PLAN").is_none_or(|v| v != "0"))
}

#[cfg(test)]
thread_local! {
    /// [`hot_rest`] in milliseconds, for what this thread does (0: as set).
    pub(crate) static HOT_IN_TEST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// [`port_guard`], for what this thread does.
    pub(crate) static PORT_GUARD_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`soft_guard_quick`] off, for what this thread does.
    pub(crate) static SOFT_QUICK_OFF_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`soft_guard_free`] off, for what this thread does.
    pub(crate) static SOFT_FREE_OFF_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`soft_quiet`] off for what this thread asks.
    pub(crate) static SOFT_QUIET_OFF_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The blocks a thread holding [`GUARDS`] shared is changing the state of
/// (renderer port #6, [`port_guard`]): a bit each, set by who changes it
/// ([`Claims`]).
static BUSY: Bits = Bits::new();

/// Claims of blocks ([`BUSY`]), let go when dropped.
struct Claims(Vec<usize>);

impl Claims {
    /// The claims of `blocks` (in order, each once), waited for one after
    /// the other: who waits holds only claims of lower blocks.
    fn wait_for(blocks: &[usize]) -> Claims {
        debug_assert!(blocks.windows(2).all(|w| w[0] < w[1]));
        let mut spun = 0u64;
        for &block in blocks {
            let mut tries = 0u32;
            loop {
                if !BUSY.has(block) && BUSY.try_set(block) {
                    break;
                }
                tries += 1;
                spun += 1;
                if tries < 64 {
                    std::hint::spin_loop();
                } else {
                    // Another thread's `VirtualProtect` of the block.
                    std::thread::yield_now();
                }
            }
        }
        if spun != 0 {
            port6_count(P6_CLAIM_SPINS, spun);
        }
        Claims(blocks.to_vec())
    }

    /// The claim of `block` if it is free; nothing waited for.
    fn try_one(&mut self, block: usize) -> bool {
        let got = BUSY.try_set(block);
        if got {
            self.0.push(block);
        } else {
            port6_count(P6_CLAIMS_MISSED, 1);
        }
        got
    }

    fn none() -> Claims {
        Claims(Vec::new())
    }

    fn holds(&self, block: usize) -> bool {
        self.0.contains(&block)
    }

    /// Releases `block` immediately if it was just pushed as the last claim.
    fn release_last(&mut self, block: usize) {
        if self.0.last() == Some(&block) {
            self.0.pop();
            BUSY.clear(block);
        }
    }
}

impl Drop for Claims {
    fn drop(&mut self) {
        for &block in &self.0 {
            BUSY.clear(block);
        }
    }
}

/// Renderer port #6's counts since the last line: faults opened under the
/// shared lock; nanoseconds they waited for the lock; refreshes' guards
/// done shared; blocks a refresh could not claim (left written); spins for
/// claims; blocks rested longer for being hot; kernel askings left out for
/// view memory; blocks found hot.
static PORT6: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];
const P6_FAULTS: usize = 0;
const P6_FAULT_WAIT_NS: usize = 1;
const P6_GUARDS: usize = 2;
const P6_CLAIMS_MISSED: usize = 3;
const P6_CLAIM_SPINS: usize = 4;
const P6_RESTED_HOT: usize = 5;
const P6_NOT_ASKED: usize = 6;
const P6_HOT: usize = 7;

fn port6_count(what: usize, n: u64) {
    PORT6[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`SOFT_KNOWN`], taken (for the frame line "copies by kind").
pub(crate) fn soft_known_counts() -> [u64; 6] {
    SOFT_KNOWN.take()
}

/// Renderer port #6's line of the frame lines, per frame.
pub(crate) fn port_guard_line(frames: f64) {
    tracing::info!("guards per frame: {}", guard_classes_line(frames));
    let looks = SOFT_ALIAS_LOOKS.take().map(|n| n as f64 / frames);
    let quiet = SOFT_QUIET_COUNTS.take().map(|n| n as f64 / frames);
    if looks[0] != 0.0 {
        tracing::info!(
            "the table's pages' other views guarded at askings, per frame (VICTORY_SOFT_GUARD_QUICK=1): {:.0} askings, {:.0} table pages \
             shown elsewhere looked at, {:.0} of them with every other view guarded already (no claim taken, nothing changed), \
             {:.0} of those seen so with no lock (VICTORY_SOFT_GUARD_FREE={}); {:.0} skipped by their bits, a word at a time, {:.0} noted so              (VICTORY_SOFT_QUIET={}){}",
            looks[0],
            looks[1],
            looks[2],
            looks[3],
            u8::from(soft_guard_free()),
            quiet[0],
            quiet[1],
            u8::from(soft_quiet()),
            if quiet_check() { format!("; skipped wrongly: {:.0} (VICTORY_SOFT_QUIET_CHECK=1)", quiet[2] * frames) } else { String::new() },
        );
    }
    let n: Vec<f64> = PORT6.iter().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames).collect();
    if !port_guard() && n.iter().all(|&v| v == 0.0) {
        return;
    }
    tracing::info!(
        "renderer port 6 (VICTORY_PORT_GUARD=1) per frame: faults opened under the shared lock {:.1} ({:.2} ms waiting for it), \
         refreshes' guards done shared {:.1}, blocks left written for want of their claim {:.1}, spins for claims {:.0}; \
         blocks found hot {:.1}, rests longer for it {:.1} (VICTORY_GUARD_HOT); kernel askings left out for view memory {:.1}",
        n[P6_FAULTS],
        n[P6_FAULT_WAIT_NS] / 1e6,
        n[P6_GUARDS],
        n[P6_CLAIMS_MISSED],
        n[P6_CLAIM_SPINS],
        n[P6_HOT],
        n[P6_RESTED_HOT],
        n[P6_NOT_ASKED],
    );
}

/// The blocks known to be view memory (renderer port #6): guarded by us
/// once, or found a view by [`guard`]. The kernel refuses to ask about them
/// (its write watch is not kept for views), and with the switch such a
/// range goes to the guards at once. Forgotten when the memory is unmapped
/// or freed; a block wrongly here is only looked at by the guards, which
/// find it no view ([`is_view`]) and say the range is not watched.
static VIEWS: Bits = Bits::new();

/// Whether a block of `[first, last)` is known view memory and the kernel
/// need not be asked ([`VIEWS`]).
fn known_views(first: usize, last: usize) -> bool {
    port_guard() && light() && VIEWS.any(first, last)
}

/// Title memory only the GPU reads and writes ([`title_memory_gpu_only`]): no
/// guard, no asking of the kernel, no refresh, snapshot, compare, fetch or
/// landing for it. The host copy is all there is of it.
static GPU_ONLY: Bits = Bits::new();
/// Whether [`GPU_ONLY`] holds anything: the hot paths' way out.
static ANY_GPU_ONLY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The ranges made GPU-only, for freeing them by their start.
static GPU_ONLY_RANGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// `VICTORY_GPU_ONLY=1`: title memory the title reserves for its
/// render-target aliasing pool is left to the GPU alone (off by default:
/// measured on one title; with it off every such range is watched and copied
/// as before).
pub(crate) fn gpu_only_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_GPU_ONLY").is_some_and(|v| v == "1"))
}

/// The title reserved `[at, at + len)` for memory only its GPU reads and
/// writes (`victory_hle`'s `XMemVirtualAlloc`: Grand Theft Auto VI's
/// render-target aliasing pool, by its protection, kind and flags). With
/// [`gpu_only_on`], the layer stops watching and copying it from here on.
pub fn title_memory_gpu_only(at: usize, len: usize) {
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let total = SEEN.fetch_add(len as u64, std::sync::atomic::Ordering::Relaxed) + len as u64;
    tracing::info!(
        at = format_args!("{at:#x}"),
        mb = len >> 20,
        total_mb = total >> 20,
        on = gpu_only_on(),
        "title memory only the GPU uses (render-target pool; VICTORY_GPU_ONLY=1 leaves it to the GPU)"
    );
    if !gpu_only_on() || len == 0 {
        return;
    }
    // Whole blocks only: a block shared with other memory stays watched.
    let (first, last) = (at.div_ceil(BLOCK), (at + len) / BLOCK);
    for block in first..last {
        GPU_ONLY.set(block);
    }
    GPU_ONLY_RANGES.lock().unwrap_or_else(|e| e.into_inner()).push((at, len));
    ANY_GPU_ONLY.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether all of `[start, end)` is title memory only the GPU uses
/// ([`title_memory_gpu_only`]).
pub(crate) fn gpu_only(start: usize, end: usize) -> bool {
    ANY_GPU_ONLY.load(std::sync::atomic::Ordering::Acquire) && GPU_ONLY.all(start / BLOCK, end.div_ceil(BLOCK))
}

/// For host page commitment, whether the allocation is still GPU-only.
pub fn title_memory_is_gpu_only(at: usize, len: usize) -> bool {
    len != 0 && at.checked_add(len).is_some_and(|end| gpu_only(at, end))
}

/// `[at, at + len)` was freed (`len` 0: the whole reservation at `at`): no
/// longer GPU-only.
fn gpu_only_freed(at: usize, len: usize) {
    if !ANY_GPU_ONLY.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let mut ranges = GPU_ONLY_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let len = if len == 0 {
        ranges.iter().find(|r| r.0 == at).map_or(0, |r| r.1)
    } else {
        len
    };
    ranges.retain(|r| !(r.0 >= at && r.0 + r.1 <= at + len));
    for block in at / BLOCK..(at + len).div_ceil(BLOCK) {
        GPU_ONLY.clear(block);
    }
}

/// Title memory the title asked to be write-combined (its protection's
/// 0x400): memory its CPU writes and seldom reads. Only counted for now
/// (`crate::land`'s line): the title's CPU does read some of it (readback
/// rings, the water maps), so nothing is left out for it.
static WRITE_COMBINED: Bits = Bits::new();
static ANY_WRITE_COMBINED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The title reserved or committed `[at, at + len)` write-combined.
pub fn title_memory_write_combined(at: usize, len: usize) {
    for block in at / BLOCK..(at + len).div_ceil(BLOCK) {
        WRITE_COMBINED.set(block);
    }
    ANY_WRITE_COMBINED.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether `[start, end)` lies in write-combined title memory (by blocks).
pub(crate) fn write_combined(start: usize, end: usize) -> bool {
    ANY_WRITE_COMBINED.load(std::sync::atomic::Ordering::Acquire) && WRITE_COMBINED.all(start / BLOCK, end.div_ceil(BLOCK))
}

/// Title memory the title's streaming maps pages into
/// (`XMemMapPhysicalPagesScatter`, the queue's page-mapping copies): its
/// tiled texture pool, filled by DirectStorage. Counted for now
/// ([`guard_classes_line`]).
static STREAMED: Bits = Bits::new();

/// The title's streaming mapped pages at `[at, at + len)`.
pub fn title_memory_streamed(at: usize, len: usize) {
    for block in at / BLOCK..(at + len).div_ceil(BLOCK) {
        if !STREAMED.any(block, block + 1) {
            STREAMED.set(block);
        }
    }
}

/// Blocks made read-only by our guards since the last line, by the memory
/// they lie in: streamed, only the GPU's, write-combined, the rest.
static GUARD_CLASSES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Counts `n` blocks from `block` made read-only, by their memory.
fn guard_class(block: usize, n: usize) {
    let class = if STREAMED.any(block, block + n) {
        0
    } else if GPU_ONLY.any(block, block + n) {
        1
    } else if WRITE_COMBINED.any(block, block + n) {
        2
    } else {
        3
    };
    GUARD_CLASSES[class].fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
}

/// For the guards' line: the blocks made read-only since the last call, by
/// memory.
pub(crate) fn guard_classes_line(frames: f64) -> String {
    let n = GUARD_CLASSES.each_ref().map(|c| c.swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames.max(1e-9));
    format!(
        "blocks made read-only by memory: {:.0} streamed pages, {:.0} only the GPU's, {:.0} write-combined, {:.0} other",
        n[0], n[1], n[2], n[3]
    )
}

/// A bit per block of the address space, in pieces made when first needed
/// and never let go.
struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);

/// The bits of 4 GiB.
type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];

impl Bits {
    const WORDS: usize = 1 << 10;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a piece made by `set`, which is never freed.
        unsafe { piece.as_ref() }
    }

    fn set(&self, block: usize) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let Some(place) = self.0.get(word / Bits::WORDS) else {
            return;
        };
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        if let Some(piece) = self.piece(word) {
            piece[word % Bits::WORDS].fetch_or(1 << (block % 64), SeqCst);
        }
    }

    /// Lock-free read-only check (no atomic RMW / cache-line invalidation).
    #[inline]
    fn has(&self, block: usize) -> bool {
        let word = block / 64;
        let bit = 1 << (block % 64);
        self.piece(word)
            .is_some_and(|piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Relaxed) & bit != 0)
    }

    /// Sets it if it was not set: whether it was not.
    fn try_set(&self, block: usize) -> bool {
        self.set_was(block) == Some(false)
    }

    /// Sets it; whether it was set before (`None`: out of the address space).
    fn set_was(&self, block: usize) -> Option<bool> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let place = self.0.get(word / Bits::WORDS)?;
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        self.piece(word).map(|piece| piece[word % Bits::WORDS].fetch_or(bit, SeqCst) & bit != 0)
    }

    /// Whether it was set; it is not now.
    fn clear_was(&self, block: usize) -> bool {
        let word = block / 64;
        let bit = 1 << (block % 64);
        self.piece(word)
            .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
    }

    /// Those set of `[first, last)`, in order (`last` at most the address
    /// space's end).
    fn set_in(&self, first: usize, last: usize) -> impl Iterator<Item = usize> + '_ {
        let last = last.min(Bits::PIECES * Bits::WORDS * 64).max(first);
        let mut word = first / 64;
        let end = last.div_ceil(64);
        let mut bits = 0u64;
        std::iter::from_fn(move || {
            loop {
                if bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    return Some((word - 1) * 64 + bit);
                }
                if word >= end {
                    return None;
                }
                match self.piece(word) {
                    Some(piece) => {
                        bits = piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & in_word(word * 64, first, last);
                        word += 1;
                    }
                    None => word = (word / Bits::WORDS + 1) * Bits::WORDS,
                }
            }
        })
    }

    /// How many are set.
    fn count(&self) -> usize {
        self.0
            .iter()
            .filter_map(|p| {
                // SAFETY: null, or a piece made by `set`, which is never freed.
                unsafe { p.load(std::sync::atomic::Ordering::Acquire).as_ref() }
            })
            .map(|piece| piece.iter().map(|w| w.load(std::sync::atomic::Ordering::SeqCst).count_ones() as usize).sum::<usize>())
            .sum()
    }

    /// Sixty-four of them.
    fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Whether it was set, and is no more.
    fn take(&self, block: usize) -> bool {
        self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word)
                .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
        }
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            // Ahead of the protection's change, and seen by whoever the
            // writer tells of its write.
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Whether a bit of `[first, last)` is set.
    fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    /// Whether the bits of all of `[first, last)` are set (not so of none).
    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

/// The blocks that are read-only by our hand, not written since, and of
/// which the journal holds every write from before that: for those, what
/// [`writes`] answers is in the journal, and neither the kernel, nor the
/// guards' lock, nor [`ASKING`] need be asked.
///
/// Why that is so: a block's bit is set under the guards' lock while the
/// block is clean, by the asking that made it clean, after that asking noted
/// in the journal what it found ([`publish`]). It is cleared under the same
/// lock, before the block becomes writable again ([`open`]) or is forgotten
/// ([`title_memory_remapped`]). So while the bit is set nothing can have
/// written the block through this address, and who sees the bit and looks
/// at the journal after that finds every earlier write in it. A write that
/// comes while the bit is looked at is no different from one that comes just
/// after an asking: the next asking finds the block open.
///
/// So too for the blocks of placeholders that were copied as zeros
/// (`Guards::held`): nothing can be there before the runtime maps it, and
/// it tells of that ([`title_memory_remapped`]) before the title is.
static PUBLISHED: Bits = Bits::new();

/// The blocks read-only by our hand, or about to be: set under the guards'
/// lock ahead of the protection, cleared under it when the block is open
/// again. Who finds none set has no guard to open and need not wait for the
/// lock ([`writing`]): some 700 pieces a frame are landed in memory that is
/// no view.
static PROTECTED: Bits = Bits::new();

/// The blocks the title's bytes were put in beside their guards
/// ([`put_beside`]) and that no asking has told as written since. Such a
/// block is as it was else: read-only, clean, and an asking that finds its
/// bit here takes the bit and tells it as written.
///
/// The bit is set when the bytes are in, at every view of the page, and
/// [`PUBLISHED`]'s is cleared after that. So an asking either finds the bit
/// or came before the title's thread went on from its write; and who takes
/// the bit reads the bytes after.
static BESIDE: Bits = Bits::new();

/// How much was put into a block beside its guard since it was last told as
/// written (`crate::titlewrite::MOST`), by a few bits of its number.
static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

/// Whether [`put_beside`] put it there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    /// The block has had its share.
    Full,
    /// Not guarded, or there is no other way to its page, or the runtime is
    /// changing a mapping.
    Cannot,
}

/// Whether a block of `[at, at + len)` is (or is about to be) read-only by
/// our hand. `len` is not 0.
#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

/// The title's bytes for a guarded block, put in by `put` at our own view of
/// the same page: it is given what to add to an address of the block (as by
/// `wrapping_add`). `weight`: how much of the block's share it is.
#[cfg(test)]
pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    put_beside_range(block * BLOCK, BLOCK, weight, put)
}

pub(crate) fn put_beside_range(at: usize, len: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    let block = at / BLOCK;
    debug_assert!(len != 0 && at % BLOCK + len <= BLOCK);
    use std::sync::atomic::Ordering::Relaxed;
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    // Keep the block mapped while writing through the alias and notifying
    // the views of that page.
    let Some(_reading) = title_memory_reading_now_of(block * BLOCK, BLOCK) else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        PUBLISHED.clear(view / BLOCK);
    }
    // The bytes are in: the runtime's table's pages of this physical page
    // (`crate::soft`).
    crate::soft::precise_bytes_changed(at, len);
    Beside::Done
}

/// A faulting store of the title's leaves `block` as it is: whether it may be
/// left out (until that has been so often, since the block was taken, that
/// the faults cost more than opening it).
pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    open_faulted(at);
}

fn fault_soft_short() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_FAULT_SOFT_SHORT"))
}

fn fault_soft_batch() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| crate::switch::on("VICTORY_FAULT_SOFT_BATCH"))
}

/// Find the protected run in the same committed Windows view. A section can
/// have adjacent 64 KiB reservations, which need independent protection calls.
fn fault_soft_range(g: &Guards, block: usize) -> Option<(usize, usize)> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, VirtualQuery,
    };
    const BLOCKS: usize = 16;
    let eligible = |b| g.aliased.contains(b) && g.protected.contains(b);
    if !eligible(block) || !(eligible(block.saturating_sub(1)) || eligible(block + 1)) {
        return None;
    }
    // SAFETY: plain data filled in by VirtualQuery below.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let at = block * BLOCK;
    // SAFETY: the system fills a stack structure. Claims recheck guard state
    // before opening, and unguard validates a uniform reservation again.
    if unsafe { VirtualQuery(at as _, &mut info, size_of_val(&info)) } == 0
        || info.State != MEM_COMMIT || info.Type != MEM_MAPPED || info.Protect != PAGE_READONLY
    {
        return None;
    }
    let base = info.BaseAddress as usize;
    let bucket = block / BLOCKS * BLOCKS;
    let first = base.div_ceil(BLOCK).max(bucket);
    let last = (base.saturating_add(info.RegionSize) / BLOCK).min(bucket + BLOCKS);
    if !(first..last).contains(&block) {
        return None;
    }
    let start = (first..block).rev().take_while(|&b| eligible(b)).last().unwrap_or(block);
    let end = (block + 1..last).take_while(|&b| eligible(b)).last().unwrap_or(block) + 1;
    (end - start >= 4).then_some((start * BLOCK, end * BLOCK))
}

/// Opens the guarded block at `at` for a write of the title's that faulted
/// there (or is about to be made), and notes it opened: how many blocks were
/// opened (0: it was not guarded, or another thread opened it first), and how
/// long the guards' lock was waited for.
///
/// With renderer port #6 the lock is taken shared and the claims of the block
/// and of its page's other views are waited for, in order: the block's state
/// is changed by nobody else meanwhile, and other faults go on beside this.
fn open_faulted(at: usize) -> (usize, std::time::Duration) {
    let block = at / BLOCK;
    let began = std::time::Instant::now();
    if !port_guard() {
        let g = guards();
        let waited = began.elapsed();
        let opened = open(&g, at, at + 1);
        if opened != 0 {
            g.opened(&[block], false);
        }
        return (opened, waited);
    }
    let g = guards_shared();
    let waited = began.elapsed();
    port6_count(P6_FAULT_WAIT_NS, waited.as_nanos() as u64);
    let viewed = g.aliased.contains(block) || VIEWS.has(block);
    let short = viewed && fault_soft_short();
    let cooldown = viewed && !short && fault_soft_batch();
    let opened = if cooldown && let Some((start, end)) = fault_soft_range(&g, block) {
        open_shared(&g, start, end, true)
    } else {
        open_one_shared(&g, block, cooldown || short)
    };
    if opened != 0 {
        if !cooldown && !short {
            g.opened(&[block], false);
        }
        port6_count(P6_FAULTS, 1);
    }
    (opened, waited)
}

/// Opens guarded block `block` (and marks its physical page's other views not
/// clean) while holding [`GUARDS`] shared and the claims of the block and its
/// aliases in sorted order. Returns 1 if `block` was guarded and opened, 0
/// otherwise.
fn open_one_shared(g: &Guards, block: usize, cooldown: bool) -> usize {
    let mut views: Vec<usize> = vec![block];
    loop {
        let _claims = Claims::wait_for(&views);
        if !g.protected.contains(block) {
            return 0;
        }
        let given = if g.aliased.contains(block) {
            // (The views as the table has them now, as `open` looks them up;
            // a view mapped after this opens what is guarded of the page
            // again, holding the lock alone: `views_mapped`.)
            let mut now: Vec<usize> = crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect();
            now.push(block);
            now.sort_unstable();
            now.dedup();
            if now.iter().any(|b| views.binary_search(b).is_err()) {
                // Their claims too, in order: again.
                views = now;
                continue;
            }
            Some(now)
        } else {
            None
        };
        if cooldown {
            g.opened(&[block], true);
        }
        return open_given(g, block * BLOCK, (block + 1) * BLOCK, given.as_deref());
    }
}

/// Opens all guarded blocks of `[start, end)` while holding [`GUARDS`] shared
/// (renderer port #6): each protected block is opened under its own (and its
/// aliases') claims, avoiding an exclusive lock on [`GUARDS`].
///
/// The blocks by their bits of [`PROTECTED`], not by [`Guards::protected`]: a
/// block has its bit from before it is made read-only until after it is
/// writable again, and is in the set for less than that at both ends. One
/// that another thread is guarding is not in it yet, and one that another is
/// opening is in it no more, read-only still. The claim of such a block is
/// waited for: then it is open, or opened here. (By the set, the kernel's
/// write into it met a read-only page: "os error 998" of the title's reads.)
fn open_range_shared(g: &Guards, start: usize, end: usize) -> usize {
    open_shared(g, start, end, false)
}

fn open_shared(g: &Guards, start: usize, end: usize, cooldown: bool) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let targets: Vec<usize> = PROTECTED.set_in(first, last).collect();
    match targets.len() {
        0 => return 0,
        1 => return open_one_shared(g, targets[0], cooldown),
        _ => {}
    }
    // Coalesce multi-block opens into one sorted Claims::wait_for + one
    // contiguous-run unguard() so contiguous 64 KiB blocks share a single
    // VirtualProtect syscall instead of one per block.
    let mut claims = targets.clone();
    loop {
        let _held = Claims::wait_for(&claims);
        let live: Vec<usize> = targets.iter().copied().filter(|&b| g.protected.contains(b)).collect();
        if live.is_empty() {
            return 0;
        }
        let mut aliased_map: Vec<(usize, Vec<usize>)> = Vec::new();
        let mut need_more = false;
        let mut expanded = claims.clone();
        for &b in &live {
            if g.aliased.contains(b) {
                let mut others: Vec<usize> =
                    crate::inplace::pages_of(b * BLOCK).into_iter().map(|p| p / BLOCK).collect();
                others.push(b);
                others.sort_unstable();
                others.dedup();
                for &o in &others {
                    if claims.binary_search(&o).is_err() {
                        need_more = true;
                        expanded.push(o);
                    }
                }
                aliased_map.push((b, others));
            }
        }
        if need_more {
            expanded.sort_unstable();
            expanded.dedup();
            claims = expanded;
            continue;
        }
        let here = live.len();
        if cooldown {
            g.opened(&live, true);
            #[cfg(feature = "diagnostics")]
            if crate::timeline::on() {
                crate::timeline::told("fault: opened a soft view run", start, here as u64);
            }
        }
        let mut blocks = live;
        if !aliased_map.is_empty() {
            let one = open_one_view();
            for (block, others) in aliased_map {
                g.aliased.remove(block);
                crate::soft::view_opened(block * BLOCK, BLOCK);
                for other in others {
                    if one {
                        g.clean.remove(other);
                        PUBLISHED.clear(other);
                        continue;
                    }
                    g.aliased.remove(other);
                    if !(first..last).contains(&other) && g.protected.contains(other) {
                        blocks.push(other);
                    }
                }
            }
            #[cfg(feature = "diagnostics")]
            ALIASES[1].fetch_add(
                blocks.len().saturating_sub(here) as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
        }
        unguard(g, &blocks);
        return here;
    }
}

/// Waits, holding [`GUARDS`] shared, for who is guarding blocks of
/// `[first, last)` now (renderer port #6) and has not noted yet what came of
/// it, be it that a block is not there: what is noted of them after this was
/// found after this was called, or is there to be seen.
fn guards_settled(g: &Guards, first: usize, last: usize) {
    for block in PROTECTED.set_in(first, last) {
        if !g.protected.contains(block) {
            drop(Claims::wait_for(&[block]));
        }
    }
}

/// An asking made blocks of `pages` clean and noted them in the journal.
fn publish(pages: &[usize]) {
    if port_guard() {
        // A block's claim while its bit is set: a fault opening it meanwhile
        // clears the bit after this sets it, never before.
        let g = guards_shared();
        for &page in pages {
            let _claim = Claims::wait_for(&[page]);
            if g.clean.contains(page) || g.held.contains(page) {
                PUBLISHED.set(page);
                if BESIDE.any(page, page + 1) {
                    PUBLISHED.clear(page);
                }
            }
        }
        return;
    }
    let g = guards();
    for &page in pages {
        if g.clean.contains(page) || g.held.contains(page) {
            PUBLISHED.set(page);
            // (Put there since: whoever did clears the bit after this is
            // set, or its own bit is found here.)
            if BESIDE.any(page, page + 1) {
                PUBLISHED.clear(page);
            }
        }
    }
}

/// Publishes all clean or known-placeholder (`held`) blocks in `[first, last)`
/// that do not yet have `PUBLISHED` set.
fn publish_range(first: usize, last: usize) {
    if first >= last {
        return;
    }
    if port_guard() {
        let g = guards_shared();
        for page in first..last {
            if PUBLISHED.any(page, page + 1)
                || BESIDE.any(page, page + 1)
                || (!g.clean.contains(page) && !g.held.contains(page))
            {
                continue;
            }
            let _claim = Claims::wait_for(&[page]);
            if g.clean.contains(page) || g.held.contains(page) {
                PUBLISHED.set(page);
                if BESIDE.any(page, page + 1) {
                    PUBLISHED.clear(page);
                }
            }
        }
        return;
    }
    let g = guards();
    for page in first..last {
        if (g.clean.contains(page) || g.held.contains(page)) && !BESIDE.any(page, page + 1) {
            PUBLISHED.set(page);
            if BESIDE.any(page, page + 1) {
                PUBLISHED.clear(page);
            }
        }
    }
}

/// Whether placeholders are known for what they are (`VICTORY_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
fn known_holes() -> bool {
    light()
}

/// `MEMORY_REGION_INFORMATION` (ntddk).
#[repr(C)]
#[derive(Default)]
struct RegionInfo {
    allocation_base: usize,
    allocation_protect: u32,
    region_type: u32,
    region_size: usize,
    commit_size: usize,
    partition_id: usize,
    node_preference: usize,
}

const REGION_PRIVATE: u32 = 1 << 0;
const REGION_PLACEHOLDER: u32 = 1 << 8;

/// The allocation `block` lies in, from the kernel's record of it
/// (`NtQueryVirtualMemory`, `MemoryRegionInformationEx`): a lookup that does
/// not walk the page tables, as `VirtualQuery` does to the end of a run of
/// like pages. `None` for free memory, or if the kernel says no.
fn query_region(block: usize) -> Option<RegionInfo> {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    let mut region = RegionInfo::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<RegionInfo>(),
            std::ptr::null_mut(),
        )
    };
    (status >= 0).then_some(region)
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
fn placeholder(block: usize) -> bool {
    query_region(block).is_some_and(|r| r.region_type & REGION_PLACEHOLDER != 0)
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    forget_guard_writable(at, len);
    if len == 0 || !known_holes() {
        return;
    }
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    if port_guard() {
        let g = guards_shared();
        guards_settled(&g, range.start, range.end);
        let blocks: Vec<usize> = g.held.range(range).collect();
        for block in blocks {
            g.held.remove(block);
            PUBLISHED.clear(block);
        }
        return;
    }
    {
        let g = guards_shared();
        guards_settled(&g, range.start, range.end);
        if g.held.range(range.clone()).next().is_none() {
            return;
        }
    }
    let g = guards();
    let blocks: Vec<usize> = g.held.range(range).collect();
    for block in blocks {
        g.held.remove(block);
        PUBLISHED.clear(block);
    }
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocks: Vec<usize> = {
        let g = guards_shared();
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let g = guards();
            if g.held.remove(block) {
                PUBLISHED.clear(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        address = format_args!("{:#x}", block * BLOCK),
                        "a placeholder of the title's was filled with nobody telling (VICTORY_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
fn published(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written.
#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 13] = [const { std::sync::atomic::AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 13] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock, the wait for it counted.
fn guards_timed() -> GuardsAlone {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// [`guards_shared`], the wait for it counted.
fn guards_timed_shared() -> std::sync::RwLockReadGuard<'static, Guards> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards_shared();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is. Of atomic words (renderer port #6): a thread holding
/// [`GUARDS`] shared changes the bits of the blocks it holds the claims of
/// ([`BUSY`]), while others read and change other blocks' bits of the same
/// words. Who holds the lock alone sees and changes them as before.
struct Blocks(Bits);

impl Blocks {
    /// The blocks of 4 GiB (a piece of [`Bits`]).
    #[cfg(test)]
    const IN_PIECE: usize = Bits::WORDS * 64;

    const fn new() -> Blocks {
        Blocks(Bits::new())
    }

    fn word(&self, word: usize) -> u64 {
        self.0.word(word)
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Whether it was not there.
    fn insert(&self, block: usize) -> bool {
        self.0.set_was(block) == Some(false)
    }

    /// Whether it was there.
    fn remove(&self, block: usize) -> bool {
        self.0.clear_was(block)
    }

    fn insert_all(&self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// How many of blocks `[first, last)` are there, a word of 64 at a time.
    #[allow(dead_code)]
    fn count_in(&self, first: usize, last: usize) -> usize {
        if first >= last {
            return 0;
        }
        (first / 64..=(last - 1) / 64).map(|word| (self.word(word) & in_word(word * 64, first, last)).count_ones() as usize).sum()
    }

    /// How many of blocks `[first, last)` are in `self` OR `other`, a word of 64 at a time.
    fn count_union_in(&self, other: &Blocks, first: usize, last: usize) -> usize {
        if first >= last {
            return 0;
        }
        (first / 64..=(last - 1) / 64)
            .map(|word| ((self.word(word) | other.word(word)) & in_word(word * 64, first, last)).count_ones() as usize)
            .sum()
    }

    /// Those of `range`, in order.
    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block's number is near the top.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.0.set_in(first, last)
    }

    fn len(&self) -> usize {
        self.0.count()
    }
}

/// Of the 64 blocks from `at` on, those in `[from, to)`, a bit each.
fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

/// The bits of a word that are set, by number.
struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`VICTORY_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
const fn open_one_view() -> bool {
    true
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`VICTORY_GUARD_REST=<microseconds>`, 3,000 unless
/// given; `0`: not at all, as before).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("VICTORY_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            victory_core::env::var("VICTORY_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

struct Guards {
    /// Blocks we made read-only. ([`PROTECTED_BLOCKS`]: readable with no
    /// lock, [`guard_soft_aliases`].)
    protected: &'static Blocks,
    /// Of those, the ones not written since a copy took them.
    clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    foreign: Blocks,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.) ([`ALIASED_BLOCKS`], as `protected`.)
    aliased: &'static Blocks,
    /// Blocks opened by a write fault, and when ([`rest`]); and how hot each
    /// is ([`hot_rest`]). Behind a lock of its own: faults note in it holding
    /// [`GUARDS`] shared.
    opened: Mutex<std::collections::HashMap<usize, Opened, std::hash::BuildHasherDefault<PageHash>>>,
}

/// When a write fault opened a block, and how often it had been written again
/// soon after it was taken ([`hot_rest`]).
struct Opened {
    at: std::time::Instant,
    hot: u8,
    until_frame: u64,
    short: bool,
    hashes: Option<Box<[u64; PARTS]>>,
    soft_page: Option<usize>,
    soft_hashes: Option<Box<[u64; PARTS]>>,
    revision: u64,
}

/// How long a block the title writes again soon after each time it is taken
/// rests at most (renderer port #6, `VICTORY_GUARD_HOT=<ms>`; unset or 0:
/// off, [`rest`] for all). A block opened by a fault within its rest and
/// 50 ms more after it last was rests twice as long the next time, up to
/// this; one that stayed clean longer rests [`rest`] again. Such a block is
/// told as written at every asking while it rests (as a resting block always
/// was), so what is missed is nothing; what it costs is a look at its bytes
/// at every refresh of a copy over it instead of a protection change and a
/// fault each time.
fn hot_rest() -> std::time::Duration {
    #[cfg(test)]
    if HOT_IN_TEST.get() != 0 {
        return std::time::Duration::from_millis(HOT_IN_TEST.get());
    }
    #[cfg(feature = "diagnostics")]
    if crate::ab::pick("VICTORY_GUARD_HOT") == Some(false) {
        return std::time::Duration::ZERO;
    }
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let ms = *MS.get_or_init(|| {
        victory_core::env::var("VICTORY_GUARD_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(500).min(1000)
    });
    if ms == 0 || !port_guard() {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_millis(ms)
}

impl Opened {
    /// How long a block opened so rests.
    fn rest(&self, rest: std::time::Duration) -> std::time::Duration {
        if self.hot == 0 || rest.is_zero() {
            return rest;
        }
        let most = hot_rest();
        if most.is_zero() {
            return rest;
        }
        rest.saturating_mul(1 << self.hot.min(16)).min(most.max(rest))
    }
}

/// Blocks (first, past the last) the kernel writes now ([`kernel_writing`]).
/// Kept behind its own lock (with an atomic count for the fast path) so file
/// reads never take [`GUARDS`] exclusively or stall refresh threads.
static KERNEL_WRITES: RwLock<Vec<(usize, usize)>> = RwLock::new(Vec::new());
static KERNEL_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the kernel writes `block` now ([`kernel_writing`]).
///
/// Who is about to guard the block asks with its bit of [`PROTECTED`] set
/// (or with [`GUARDS`] held alone); who notes a write looks at those bits
/// after noting it. Both in the one order of `SeqCst`: either the guard finds
/// the write here and leaves the block open, or the write finds the bit and
/// waits for the guard's claim, then opens the block. Asked with the bit not
/// set yet, the answer may be of before the write was noted, and the write
/// not find the guard.
fn kernel_left_alone(block: usize) -> bool {
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        return false;
    }
    KERNEL_WRITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|&(first, last)| (first..last).contains(&block))
}

/// The parts of `[from, to)` the kernel writes now, in order
/// ([`kernel_left_alone`]).
fn kernel_left_alone_in(from: usize, to: usize) -> Vec<(usize, usize)> {
    if KERNEL_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        return Vec::new();
    }
    let mut parts: Vec<(usize, usize)> = KERNEL_WRITES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|&(first, last)| (first.max(from), last.min(to)))
        .filter(|&(first, last)| first < last)
        .collect();
    parts.sort_unstable();
    parts
}

/// Blocks (first, past the last) the runtime has unmapped in a change not yet
/// done ([`title_memory_unmapping`], [`title_memory_splitting`]). Kept behind
/// its own lock + atomic count (same `SeqCst` protocol as [`KERNEL_WRITES`])
/// so streaming remaps never take [`GUARDS`] exclusively or stall refresh
/// threads.
static CHANGING_RANGES: RwLock<Vec<ChangingRange>> = RwLock::new(Vec::new());
static CHANGING_ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct ChangingRange {
    owner: u64,
    first: usize,
    last: usize,
}

fn add_changing_range(first: usize, last: usize) {
    add_changing_ranges(std::iter::once((first, last)));
}

fn add_changing_ranges(ranges: impl Iterator<Item = (usize, usize)>) {
    let Some((owner, _)) = CHANGING.get() else { return };
    let mut ranges = ranges.filter(|&(first, last)| first < last).peekable();
    if ranges.peek().is_none() {
        return;
    }
    let mut published = CHANGING_RANGES.write().unwrap_or_else(|e| e.into_inner());
    for (first, last) in ranges {
        match published.last_mut() {
            Some(before) if before.owner == owner && before.last == first => before.last = last,
            _ => published.push(ChangingRange { owner, first, last }),
        }
    }
    CHANGING.set(Some((owner, true)));
    CHANGING_ACTIVE.store(published.len(), std::sync::atomic::Ordering::SeqCst);
}

fn clear_changing_ranges(owner: u64) {
    let mut ranges = CHANGING_RANGES.write().unwrap_or_else(|e| e.into_inner());
    ranges.retain(|range| range.owner != owner);
    CHANGING_ACTIVE.store(ranges.len(), std::sync::atomic::Ordering::SeqCst);
}

fn changing_left_alone(block: usize) -> bool {
    if CHANGING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) == 0 {
        return false;
    }
    CHANGING_RANGES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|range| (range.first..range.last).contains(&block))
}

/// Whether `block` is currently being written by the kernel OR remapped by the
/// runtime (checked after `PROTECTED.set(block)` with `SeqCst` ordering).
fn left_alone_now(block: usize) -> bool {
    kernel_left_alone(block) || changing_left_alone(block)
}

/// Parts of `[from, to)` currently left alone (kernel writes or runtime
/// remappings), sorted.
fn left_alone_in(from: usize, to: usize) -> Vec<(usize, usize)> {
    let mut parts = kernel_left_alone_in(from, to);
    if CHANGING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        let ranges = CHANGING_RANGES.read().unwrap_or_else(|e| e.into_inner());
        for range in ranges.iter() {
            let (a, b) = (range.first.max(from), range.last.min(to));
            if a < b {
                parts.push((a, b));
            }
        }
        parts.sort_unstable();
    }
    parts
}

/// Lock-free filter for blocks currently recorded in `Guards::opened`: avoids
/// acquiring `Guards::opened` mutex on the ~99% of guarded blocks not resting.
static RESTING: Bits = Bits::new();
static SHORT_GUARDS: Bits = Bits::new();

/// Samples an open block once per guarded asking and records only changed
/// 4 KiB parts. The first sample and unreadable blocks remain wholly dirty.
fn short_guard_parts(block: usize) -> u16 {
    if !SHORT_GUARDS.has(block) {
        return WHOLE;
    }
    sample_short_guard(&guards_shared(), block, None).unwrap_or(WHOLE)
}

/// A software-table page and the native view can be refreshed separately.
/// Each keeps its own observed bytes and the table stamp is published before
/// advancing its sample. A changed view or failed sample stays wholly dirty.
fn sample_short_guard(g: &Guards, block: usize, soft_page: Option<usize>) -> Option<u16> {
    if !SHORT_GUARDS.has(block) {
        return None;
    }
    let (id, revision) = {
        let opened = g.opened.lock().unwrap_or_else(|e| e.into_inner());
        let entry = opened.get(&block).filter(|o| o.short)?;
        (entry.at, entry.revision)
    };
    thread_local! {
        static SNAPSHOT: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let hashes = SNAPSHOT.with_borrow_mut(|bytes| {
        bytes.resize(BLOCK, 0);
        crate::host::copy_mapped(bytes.as_mut_ptr(), (block * BLOCK) as *const u8, BLOCK, false)
            .then(|| std::array::from_fn(|part| {
                crate::shadow::block_hash(&bytes[part * KERNEL_PAGE..(part + 1) * KERNEL_PAGE])
            }))
    });
    let mut opened = g.opened.lock().unwrap_or_else(|e| e.into_inner());
    let entry = opened.get_mut(&block).filter(|o| o.short && o.at == id && o.revision == revision)?;
    let slot = if let Some(page) = soft_page {
        if entry.soft_page != Some(page) {
            entry.soft_page = Some(page);
            entry.soft_hashes = None;
        }
        &mut entry.soft_hashes
    } else {
        &mut entry.hashes
    };
    let parts = match (slot.as_deref(), hashes.as_ref()) {
        (Some(previous), Some(next)) => changed_guard_parts(previous, next),
        _ => WHOLE,
    };
    if let Some(page) = soft_page {
        crate::soft::stamp_guard_sample(page, parts);
    }
    if let Some(next) = hashes {
        *slot.get_or_insert_with(|| Box::new([0; PARTS])).as_mut() = next;
    } else {
        *slot = None;
    }
    entry.revision = entry.revision.wrapping_add(1);
    if crate::frame::current() >= entry.until_frame && g.protected.contains(block) {
        entry.short = false;
        entry.hashes = None;
        entry.soft_hashes = None;
        SHORT_GUARDS.clear(block);
    }
    Some(parts)
}

fn changed_guard_parts(before: &[u64; PARTS], after: &[u64; PARTS]) -> u16 {
    before.iter().zip(after).enumerate().fold(0, |mask, (part, (a, b))| {
        mask | (u16::from(a != b) << part)
    })
}

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        left_alone_now(block)
    }

    /// Whether `block` is left open for now: the title has just written it.
    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        if !RESTING.has(block) || (rest.is_zero() && !fault_soft_short() && !fault_soft_batch()) {
            return false;
        }
        let opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        let resting = opened.get(&block).is_some_and(|o| {
            if o.short {
                return crate::frame::current() < o.until_frame;
            }
            let elapsed = o.at.elapsed();
            let longer = o.rest(rest);
            if elapsed >= rest && elapsed < longer {
                port6_count(P6_RESTED_HOT, 1);
            }
            elapsed < longer || {
                // Count title frames begun, including frames that are still in flight.
                o.until_frame != 0 && crate::frame::current() < o.until_frame
            }
        });
        if !resting {
            RESTING.clear_was(block);
        }
        resting
    }

    /// Record cooldown before releasing the guard claims. A block left
    /// writable is still reported dirty by the guard's ordinary read path.
    fn opened(&self, blocks: &[usize], cooldown: bool) {
        const MANY: usize = 1 << 13;
        let rest = rest();
        let mut opened = self.opened.lock().unwrap_or_else(|e| e.into_inner());
        let frame = crate::frame::current();
        if opened.len() >= MANY {
            let keep = std::time::Duration::from_millis(50).max(hot_rest() + std::time::Duration::from_millis(50));
            opened.retain(|&block, o| {
                let live = o.at.elapsed() < keep || frame < o.until_frame;
                if !live && o.short {
                    SHORT_GUARDS.clear_was(block);
                    RESTING.clear_was(block);
                }
                live
            });
            if opened.len() >= MANY && !cooldown {
                opened.retain(|&block, o| {
                    let live = frame < o.until_frame;
                    if !live && o.short {
                        SHORT_GUARDS.clear_was(block);
                        RESTING.clear_was(block);
                    }
                    live
                });
            }
        }
        let now = std::time::Instant::now();
        for &block in blocks {
            RESTING.set(block);
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
            let previous = opened.get(&block);
            let hot = match previous {
                Some(o) if !hot_rest().is_zero() && now.duration_since(o.at) < o.rest(rest) + std::time::Duration::from_millis(50) => {
                    port6_count(P6_HOT, 1);
                    o.hot.saturating_add(1).min(16)
                }
                _ => 0,
            };
            let short = cooldown && fault_soft_short();
            let frames = if short { 4 } else if cooldown { 16 } else { 0 };
            let until_frame = if frames != 0 { frame.saturating_add(frames) } else { 0 };
            let until_frame = until_frame.max(previous.map_or(0, |o| o.until_frame));
            if short {
                SHORT_GUARDS.set(block);
            } else {
                SHORT_GUARDS.clear_was(block);
            }
            opened.insert(block, Opened {
                at: now, hot, until_frame, short, hashes: None,
                soft_page: None, soft_hashes: None, revision: 0,
            });
        }
    }
}

/// Read by many threads at once with renderer port #6 ([`port_guard`]), held
/// alone otherwise and by what changes more than single blocks' states.
static GUARDS: RwLock<Guards> = RwLock::new(Guards {
    protected: &PROTECTED_BLOCKS,
    clean: Blocks::new(),
    absent: Blocks::new(),
    held: Blocks::new(),
    foreign: Blocks::new(),
    aliased: &ALIASED_BLOCKS,
    opened: Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())),
});

/// [`Guards::protected`] and [`Guards::aliased`], atomic words as all the
/// sets are, kept out of the lock so that a look at a few blocks can be made
/// with no lock ([`guard_soft_aliases`]): changed as before, by who holds
/// the lock alone or holds it shared and the block's claim.
static PROTECTED_BLOCKS: Blocks = Blocks::new();
static ALIASED_BLOCKS: Blocks = Blocks::new();

/// Odd while someone holds [`GUARDS`] alone, counted up as it is taken and
/// let go ([`GuardsAlone`]): a look with no lock that finds it even and the
/// same before and after saw no change made by such a holder midway (who
/// holds the lock alone takes no claims).
static GUARDS_ALONE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`GUARDS`] held alone, [`GUARDS_ALONE`] odd meanwhile.
struct GuardsAlone(std::sync::RwLockWriteGuard<'static, Guards>);

impl GuardsAlone {
    fn new(g: std::sync::RwLockWriteGuard<'static, Guards>) -> GuardsAlone {
        GUARDS_ALONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        GuardsAlone(g)
    }
}

impl Drop for GuardsAlone {
    fn drop(&mut self) {
        // (Before the lock is let go: the field is dropped after this.)
        GUARDS_ALONE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl std::ops::Deref for GuardsAlone {
    type Target = Guards;
    fn deref(&self) -> &Guards {
        &self.0
    }
}

impl std::ops::DerefMut for GuardsAlone {
    fn deref_mut(&mut self) -> &mut Guards {
        &mut self.0
    }
}

/// The guards, alone.
fn guards() -> GuardsAlone {
    if let Ok(g) = GUARDS.try_write() {
        return GuardsAlone::new(g);
    }
    GuardsAlone::new(waited(3, || GUARDS.write().unwrap_or_else(|e| e.into_inner())))
}

/// The guards, shared (renderer port #6): what changes a block's state holds
/// its claim ([`Claims`]).
fn guards_shared() -> std::sync::RwLockReadGuard<'static, Guards> {
    if let Ok(g) = GUARDS.try_read() {
        return g;
    }
    waited(3, || GUARDS.read().unwrap_or_else(|e| e.into_inner()))
}

/// The 4 KiB pages of title memory that what shaders wrote was put into,
/// and the frame it last was: in pieces made when first needed and never let
/// go. Some 20,000 pages a frame are noted by the relay and the landing
/// threads: in a map behind one lock that was 309 waits for it and 280 looks
/// at its table in the 40 s of a profile, as many as all else of the landings'
/// notes (run faults-5).
struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

/// Of 256 MiB: the frame (its low 31 bits and one), 0 for never.
type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        // (Most are noted several times a frame: no write then.)
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    /// Whether `page` was noted in a frame from `since` on, up to `now`.
    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        // SAFETY: null, or a piece, which is never freed.
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

/// A page's number, spread.
#[derive(Default)]
struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// What shaders wrote is about to go into title memory at `[at, at + len)`.
pub(crate) fn landing(at: usize, len: usize) {
    {
        let frame = crate::frame::current();
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    writing(at, len);
}


/// What shaders wrote went into title memory through another view of the
/// same pages (`crate::inplace::beside`): `pages` (of 4 KiB, by number)
/// hold some of it, all of them in `spans` (address, bytes).
///
/// Nothing faulted and no guard was opened. A guarded block stays read-only,
/// clean, and known by its bit ([`PUBLISHED`]), all of which say that the
/// title wrote nothing there: our write is an entry of the journal, which
/// every answer about the block comes from, the quick ones and the guards'
/// alike (a block whose guard is off they report anyway). So neither the
/// guards' lock nor a protection is touched here, or by the next refresh.
/// Noted after the bytes are in, never before: a copy that read the block
/// before they were did so with the number of an asking made before that,
/// which is under the one given here, and takes it again; noted before, a
/// copy could read the older bytes with a number above the note's.
///
/// Returns the note's number, and for each 64 KiB block noted the number of
/// the block's last write before (0: none is known).
pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    // The same pages at other addresses: copies of the memory there have not
    // what was put in either.
    let elsewhere: Vec<(usize, Vec<usize>)> = spans.iter().flat_map(|&(at, len)| elsewhere(at, len)).collect();
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        let others = || elsewhere.iter().flat_map(|(_, others)| others.iter().map(|other| other / PAGE));
        if port_journal() {
            // Renderer port #7: shared, the parts of its pages held.
            let shards = shards_of_pages(blocks.iter().map(|b| b.0).chain(others()));
            noted = with_landed_notes(shards, |held| {
                let now = next_asking();
                for (block, parts) in blocks {
                    before.push((block, held.note(block, parts, now)));
                }
                for other in others() {
                    held.note(other, WHOLE, now);
                }
                port7_count(P7_SHARED_NOTES, 1);
                now
            });
        } else {
            let mut j = journal_mut();
            let now = next_asking();
            noted = now;
            for (block, parts) in blocks {
                before.push((block, j.note(block, parts, now)));
            }
            for other in others() {
                j.note(other, WHOLE, now);
            }
        }
    }
    for &(at, len) in spans {
        // The runtime's table's pages there or at the same pages elsewhere
        // (`crate::soft`): not in the journal, stamped.
        crate::soft::precise_bytes_changed(at, len);
        // A placed texture there changes with no descriptor written.
        crate::descriptor::host::remapped(at, len);
    }
    note_beside_write(spans, &elsewhere);
    for other in elsewhere.into_iter().flat_map(|(_, others)| others) {
        crate::descriptor::host::remapped(other, BLOCK);
    }
    (noted, before)
}

/// DirectStorage completed a write through an owned view of streamed pages.
/// Publish dirty ranges without opening any of the title's guarded aliases.
pub fn storage_landed_beside(spans: &[(usize, usize)]) {
    let mut pages: Vec<_> = spans.iter().filter(|r| r.1 != 0).flat_map(|&(at, len)| {
        at / KERNEL_PAGE..at.saturating_add(len).div_ceil(KERNEL_PAGE)
    }).collect();
    if pages.is_empty() {
        return;
    }
    pages.sort_unstable();
    pages.dedup();
    for &(at, len) in spans {
        crate::recomp_mem::invalidate_synced(at as u64, len as u64);
    }
    let _ = landed_beside(&pages, spans);
}

/// Whether every write of the title's to 64 KiB block `block` so far is in
/// the journal ([`PUBLISHED`]).
pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

/// Whether shaders' writes went into a page of `[at, at + len)` in the last
/// `frames` frames.
pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

/// Whether every block of `[at, at + len)` is view memory written since a
/// host copy last took it: guarded then, and the guard is off. (Written by
/// the title, or by us putting a flight's shader writes into it, if not
/// beside the guard, [`landed_beside`].) Not for
/// blocks no copy ever took, which were never guarded: the caller's range
/// lies in a copy a flight was given, which took all of it. (Nor for blocks
/// read-only by way of another view of their page: whether they were written
/// since is not known.)
pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let g = guards_shared();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded (all of a block's pages), guarding them again
/// before the caller copies them. `None` if the memory is not a view.
fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `VICTORY_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let known = !*ASK.get_or_init(|| victory_core::env::var_os("VICTORY_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            // (Renderer port #6: shared, a look only.)
            let of = |g: &Guards| g.protected.contains(first) || g.absent.contains(first);
            if port_guard() { of(&guards_timed_shared()) } else { of(&guards_timed()) }
        });
    if !known && !is_view(start, end) {
        return None;
    }
    install();
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let unsure: Vec<usize> = {
        let of = |g: &Guards| -> Option<Vec<usize>> {
            if g.clean.count_union_in(&g.held, first, last) == last - first && !BESIDE.any(first, last) {
                return None;
            }
            Some(g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect())
        };
        // (Renderer port #6: shared, a look only. A block a fault opens
        // meanwhile was clean, read-only and unwritten when looked at.)
        let unsure = if port_guard() { of(&guards_timed_shared()) } else { of(&guards_timed()) };
        match unsure {
            Some(unsure) => unsure,
            None => {
                // Nothing written, mapped or new since the range was last taken.
                #[cfg(feature = "diagnostics")]
                tally(3, 1);
                return Some(Vec::new());
            }
        }
    };
    let mut came: Vec<(usize, bool)> = Vec::new();
    let mut uncommitted_until = first;
    for block in unsure {
        // One question for the blocks of a region.
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block >= uncommitted_until {
            // The hole may have been given up, and its address be the
            // title's heap's, or code's, now: not ours to guard.
            came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
        }
    }
    let rest = rest();
    if port_guard() {
        // (Renderer port #6: known for a view from now on.)
        if !VIEWS.all(first, last) {
            (first..last).for_each(|block| VIEWS.set(block));
        }
        return Some(guard_shared(first, last, &came, rest));
    }
    let mut g = guards_timed();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            protect(&g, from, to);
            run = None;
            // Faults of the title's wait for the lock: each block is done on
            // its own, and looked at anew below.
            drop(g);
            g = guards_timed();
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            if let Some((from, to)) = run.take() {
                protect(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            if cover(&g, block, block + 1, None) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    Some(written)
}

/// The rest of [`guard`] with renderer port #6: the lock shared, and a
/// block's claim held while its state changes. What a fault opens meanwhile
/// is opened before or after the block's state is looked at and changed,
/// never in between; a block whose claim another holds (a fault, a cover of
/// another range's) is left as it is, written: told so now, and looked at
/// again at the next asking.
fn guard_shared(first: usize, last: usize, came: &[(usize, bool)], rest: std::time::Duration) -> Vec<usize> {
    if !came.is_empty() {
        // `absent` and `foreign` are both atomic bitsets and `Asking::hold(first, last)`
        // keeps other askings off this range: no exclusive `GUARDS` lock needed.
        let g = guards_timed_shared();
        for &(block, view) in came {
            if g.absent.remove(block) && !view {
                g.foreign.insert(block);
            }
        }
    }
    port6_count(P6_GUARDS, 1);
    let g = guards_timed_shared();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = g.clean.word(word) & !BESIDE.word(word) | g.absent.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    let mut run: Option<(usize, usize)> = None;
    for &block in &written {
        if let Some((from, to)) = run
            && to != block
        {
            protect_claimed(&g, from, to);
            run = None;
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            if let Some((from, to)) = run.take() {
                protect_claimed(&g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            // (No other claim is held here.)
            let mut claims = Claims::wait_for(&[block]);
            if g.protected.contains(block) && !g.clean.contains(block) && cover(&g, block, block + 1, Some(&mut claims)) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect_claimed(&g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect_claimed(&g, from, to);
    }
    drop(g);
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    written
}

/// [`protect`] of `[from, to)` with the lock shared: of the blocks whose
/// claims can be had now, each run, its other views' blocks only where their
/// claims can be had too.
fn protect_claimed(g: &Guards, from: usize, to: usize) {
    #[cfg(test)]
    in_flight(Step::Found);
    let mut claims = Claims::none();
    let mut start = None;
    for block in from..to {
        if claims.try_one(block) {
            start.get_or_insert(block);
        } else if let Some(s) = start.take() {
            protect_run(g, s, block, &mut claims);
        }
    }
    if let Some(s) = start {
        protect_run(g, s, to, &mut claims);
    }
}

fn protect_run(g: &Guards, from: usize, to: usize, claims: &mut Claims) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to, Some(claims));
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `VICTORY_GUARD_HOLES=0` looks at the first address only, as before.
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| victory_core::env::var_os("VICTORY_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `VICTORY_VIEW_GUARD=0` leaves the other views as they are, as before.
fn protect(g: &Guards, from: usize, to: usize) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to, None);
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`VICTORY_VIEW_GUARD`).
const fn view_guard() -> bool {
    true
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
///
/// With the lock shared (renderer port #6), `claims` holds the claims of
/// `[from, to)`'s blocks, and gets those of the other views' blocks it can
/// have now; a view whose block's claim cannot be had is not covered.
fn cover(g: &Guards, from: usize, to: usize, claims: Option<&mut Claims>) -> bool {
    let mut entries: Vec<(usize, Vec<usize>)> = Vec::new();
    let mut unique_others: Vec<usize> = Vec::new();
    for (page, others) in elsewhere(from * BLOCK, (to - from) * BLOCK) {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.aliased.insert(block);
        let other_blocks: Vec<usize> = others.into_iter().map(|o| o / BLOCK).collect();
        unique_others.extend_from_slice(&other_blocks);
        entries.push((block, other_blocks));
    }
    if unique_others.is_empty() {
        return true;
    }
    unique_others.sort_unstable();
    unique_others.dedup();
    let results = protect_aliases_batch(g, &unique_others, claims);
    let mut all = true;
    for (block, other_blocks) in entries {
        let covered = other_blocks.iter().all(|ob| {
            unique_others
                .binary_search(ob)
                .ok()
                .is_some_and(|idx| results[idx].0)
        });
        if !covered {
            all = false;
            g.clean.remove(block);
        }
    }
    all
}

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
#[allow(dead_code)]
fn protect_alias(g: &Guards, block: usize, claims: Option<&mut Claims>) -> bool {
    protect_alias_was(g, block, claims).0
}

/// [`protect_alias`], and whether the block was read-only already (or a page
/// of the runtime's table, which faults), as found once its claim is held:
/// if not, what came through it until now was not seen, and the table pages
/// it shows are to be taken as written ([`guard_soft_aliases`]). (Looked at
/// before the claim, a fault could open the block between the look and the
/// claim: the block was made read-only again with nothing told of what was
/// written through it meanwhile.)
fn protect_alias_was(g: &Guards, block: usize, claims: Option<&mut Claims>) -> (bool, bool) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    if let Some(claims) = claims
        && !claims.holds(block)
        && !claims.try_one(block)
    {
        // Another changes it now (a fault opens it): not covered.
        return (false, false);
    }
    // Shown by the runtime's table and not mapped (`crate::soft`): nothing
    // writes it in place without a fault, which tells of it.
    if crate::soft::any(block * BLOCK, (block + 1) * BLOCK) {
        return (true, true);
    }
    g.aliased.insert(block);
    if g.protected.contains(block) {
        return (true, true);
    }
    if g.left_alone(block) || g.rests(block, rest()) {
        return (false, false);
    }
    #[cfg(test)]
    in_flight(Step::AliasFound);
    // Ahead of the protection.
    PROTECTED.set(block);
    #[cfg(test)]
    in_flight(Step::AliasNoted);
    // (Again, with the bit set: [`left_alone_now`].)
    if left_alone_now(block) {
        PROTECTED.clear(block);
        return (false, false);
    }
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    forget_guard_writable(block * BLOCK, BLOCK);
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    guard_class(block, 1);
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(8, started.elapsed().as_nanos() as u64);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        #[cfg(test)]
        in_flight(Step::AliasReadOnly);
        g.protected.insert(block);
        #[cfg(feature = "diagnostics")]
        crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        return (true, false);
    }
    if done {
        // Not for us to guard: as it was.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    (false, false)
}

/// Coalesced batch version of [`protect_alias_was`] for a sorted, deduplicated
/// slice of 64 KiB alias blocks. Returns a parallel `Vec<(now, guarded)>` with
/// identical semantics to calling [`protect_alias_was`] on each block, while
/// issuing one `VirtualProtect` per contiguous run of blocks (falling back to
/// single-block `VirtualProtect` if a run crosses a view boundary or unexpected
/// protection).
fn protect_aliases_batch(g: &Guards, blocks: &[usize], mut claims: Option<&mut Claims>) -> Vec<(bool, bool)> {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let mut results = vec![(false, false); blocks.len()];
    // Indices into `blocks` that are claimed, marked aliased + PROTECTED, and
    // ready for RW->RO VirtualProtect. Because `blocks` is strictly ascending,
    // `need_vp` is also strictly ascending.
    let mut need_vp: Vec<usize> = Vec::new();
    for (pos, &block) in blocks.iter().enumerate() {
        let mut claimed_here = false;
        if let Some(ref mut c) = claims
            && !c.holds(block)
        {
            if !c.try_one(block) {
                continue;
            }
            claimed_here = true;
        }
        if crate::soft::any(block * BLOCK, (block + 1) * BLOCK) {
            if claimed_here && let Some(ref mut c) = claims {
                c.release_last(block);
            }
            results[pos] = (true, true);
            continue;
        }
        g.aliased.insert(block);
        if g.protected.contains(block) {
            if claimed_here && let Some(ref mut c) = claims {
                c.release_last(block);
            }
            results[pos] = (true, true);
            continue;
        }
        if g.left_alone(block) || g.rests(block, rest()) {
            if claimed_here && let Some(ref mut c) = claims {
                c.release_last(block);
            }
            continue;
        }
        #[cfg(test)]
        in_flight(Step::AliasFound);
        PROTECTED.set(block);
        #[cfg(test)]
        in_flight(Step::AliasNoted);
        if left_alone_now(block) {
            PROTECTED.clear(block);
            if claimed_here && let Some(ref mut c) = claims {
                c.release_last(block);
            }
            continue;
        }
        need_vp.push(pos);
    }
    let protect_one = |pos: usize, results: &mut [(bool, bool)]| {
        let block = blocks[pos];
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        forget_guard_writable(block * BLOCK, BLOCK);
        // SAFETY: title view memory; only its protection changes.
        let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
        guard_class(block, 1);
        #[cfg(feature = "diagnostics")]
        {
            tally(5, 1);
            tally(8, started.elapsed().as_nanos() as u64);
        }
        if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            #[cfg(test)]
            in_flight(Step::AliasReadOnly);
            g.protected.insert(block);
            #[cfg(feature = "diagnostics")]
            crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
            results[pos] = (true, false);
            return;
        }
        if done {
            // SAFETY: as above; restore unexpected protection.
            unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        }
        PROTECTED.clear(block);
    };
    static SPLIT_REGIONS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let split_regions = *SPLIT_REGIONS.get_or_init(|| {
        victory_core::env::var_os("VICTORY_GUARD_ALIAS_REGIONS").is_some_and(|value| value == "1")
    });
    #[cfg(feature = "diagnostics")]
    let mut protect_span = crate::timeline::span("soft aliases: protect mapped runs");
    #[cfg(feature = "diagnostics")]
    let mut single_blocks = 0;
    let mut i = 0;
    while i < need_vp.len() {
        let mut j = i + 1;
        while j < need_vp.len() && blocks[need_vp[j]] == blocks[need_vp[j - 1]] + 1 {
            j += 1;
        }
        while i < j {
            let remaining = j - i;
            if remaining == 1 {
                protect_one(need_vp[i], &mut results);
                #[cfg(feature = "diagnostics")]
                {
                    single_blocks += 1;
                }
                break;
            }
            let from = blocks[need_vp[i]];
            #[cfg(feature = "diagnostics")]
            let started = std::time::Instant::now();
            // A contiguous address run can cross several distinct Windows
            // regions. Protect each homogeneous part under the same claims.
            let (bytes, done) = protect_view_region(from * BLOCK, remaining * BLOCK, PAGE_READONLY, split_regions);
            let run_len = bytes / BLOCK;
            let end = i + run_len;
            #[cfg(feature = "diagnostics")]
            tally(8, started.elapsed().as_nanos() as u64);
            if done {
                guard_class(from, run_len);
                #[cfg(feature = "diagnostics")]
                tally(5, run_len as u64);
                for &pos in &need_vp[i..end] {
                    let block = blocks[pos];
                    #[cfg(test)]
                    in_flight(Step::AliasReadOnly);
                    g.protected.insert(block);
                    #[cfg(feature = "diagnostics")]
                    crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
                    results[pos] = (true, false);
                }
            } else {
                #[cfg(feature = "diagnostics")]
                {
                    single_blocks += run_len as u64;
                }
                for &pos in &need_vp[i..end] {
                    protect_one(pos, &mut results);
                }
            }
            i = end;
        }
        i = j;
    }
    #[cfg(feature = "diagnostics")]
    protect_span.args(need_vp.len() as u64, single_blocks);
    results
}

/// The pages of `[start, end)` the runtime's table shows (`crate::soft`)
/// are never guarded (nothing is mapped there), so [`cover`] never makes
/// their other views read-only: the title's page pool, a view of the same
/// physical pages, which the title (or a read into it) writes. Here those
/// views are guarded on the table pages' behalf, noted aliased, so that a
/// write through one opens it ([`open_given`]) and stamps the table's page.
///
/// Returns the table pages (addresses) to take as written now: those a view
/// of which could not be guarded (so at each asking until it can be), and
/// those a view of which was not guarded until now. A view is open after a
/// write to it faulted, and stays open while it rests ([`Guards::rests`])
/// or the kernel writes it: what the title wrote there meanwhile faulted on
/// nothing, and only the first write stamped the table's page. As [`guard`]
/// tells a block it makes read-only as written, so is the table's page whose
/// view is made read-only again. Each with whether a view of it was open
/// until now, and whether all of its views are guarded now (not: one rests
/// open, the kernel writes it, or another holds its claim). With view
/// guarding off (`VICTORY_VIEW_GUARD=0`), nothing.
pub(crate) fn guard_soft_aliases(start: usize, end: usize) -> Vec<(usize, bool, bool)> {
    if !view_guard() || end <= start {
        return Vec::new();
    }
    if !soft_guard_quick() {
        return guard_soft_aliases_as_before(start, end);
    }
    // The buffers of this thread's last call (nothing here runs another).
    thread_local! {
        static BUFFERS: std::cell::RefCell<(Vec<(usize, usize, usize)>, Vec<usize>)> = const { std::cell::RefCell::new((Vec::new(), Vec::new())) };
    }
    BUFFERS.with(|buffers| match buffers.try_borrow_mut() {
        Ok(mut buffers) => {
            let (pages, others) = &mut *buffers;
            guard_soft_aliases_in(start, end, pages, others)
        }
        Err(_) => guard_soft_aliases_in(start, end, &mut Vec::new(), &mut Vec::new()),
    })
}

/// Whether [`guard_soft_aliases`] goes the quick way (`VICTORY_SOFT_GUARD_QUICK=0`:
/// as before; A/B-able by that name). The same answers and the same guards
/// set, with less work for each page:
/// - only the table's pages are looked up in the runtime's census, into
///   buffers kept by the thread (before: a vector for every page of the range
///   shown twice, the table's or not, and an ordered map looked up for each);
/// - a table page all of whose other views are read-only by our hand, noted
///   aliased already and claimed by nobody (or are the table's pages
///   themselves) takes no claims: [`protect_alias`] would change nothing of
///   them and say covered. Who opens such a view (a fault, a kernel write,
///   [`open_given`]) holds its claim or the lock alone, and clears its aliased
///   and read-only bits before the view can be written, telling the table's
///   pages first ([`crate::soft::view_opened`]); who guards one stamps the
///   table's pages before it lets go of the claim ([`stamp_soft_written`]).
///   Bits read set with no claim held are a look made before such an opening
///   and after such a guarding, as a claim taken first would be.
///
/// What it was (profile of play-20261128-012521, driving at 20-22 fps):
/// these askings were 46 s of the refreshes' 90 s of wall time on the seven
/// threads that refresh, and the refresh flushes the submitting thread waits
/// for 16.8 ms a frame (101.7 ms of the threads' time).
pub(crate) fn soft_guard_quick() -> bool {
    #[cfg(test)]
    if SOFT_QUICK_OFF_IN_TEST.get() {
        return false;
    }
    true
}

/// Since the last frame line: [`guard_soft_aliases`] calls the quick way,
/// the table's pages they looked at that are shown elsewhere too, and of
/// those the pages all of whose other views were guarded already.
static SOFT_ALIAS_LOOKS: Counts<4> = Counts::new();

/// Whether [`guard_soft_aliases`] looks first with no lock
/// (`VICTORY_SOFT_GUARD_FREE=0`: under the guards' lock and the census's, as
/// [`soft_guard_quick`] alone; A/B-able by that name). Each table page's
/// other address comes from what the census said of it last
/// (`crate::inplace::alias_of`, forgotten when a view of its physical page is
/// mapped or unmapped), and a page whose other view is read-only, noted
/// aliased and claimed by nobody is left out with no lock taken, if nobody
/// held the guards alone meanwhile ([`GUARDS_ALONE`]). The rest go the quick way,
/// under the lock. (The same look as [`soft_guard_quick`]'s, the same
/// answers: what opens a view clears its bits holding its claim or the lock
/// alone before it can be written, and tells the table's pages first.)
///
/// What it was (release profile of play-20261128-023003): the quick way's
/// askings were 35% of the refresh flushes' 41 ms a frame of the threads'
/// time, ~50,000 table pages a frame of which 98.7% were left out, a quarter
/// of that time waiting for the guards' or the census's lock shared.
pub(crate) fn soft_guard_free() -> bool {
    #[cfg(test)]
    if SOFT_FREE_OFF_IN_TEST.get() {
        return false;
    }
    true
}

/// Whether the table pages found guarded at every other view are remembered
/// as quiet ([`crate::soft::QUIET`]'s bits) and the next askings skip them a
/// word at a time (`VICTORY_SOFT_QUIET=0`: each looked at again, as
/// [`soft_guard_free`] alone; A/B-able by that name).
///
/// What it was (profile of play-20261128-124847, driving at 25 fps): looking
/// at the ~63,000 table pages a frame of which 99% had nothing to do, each
/// with five reads of memory far apart (the table's bit, the remembered
/// address, the other view's three bits), was 17 ms of the 64 ms a frame of
/// the refreshing threads' time (the submitting thread and six others wait
/// 10.5 ms a frame for the flushes of refreshes). A quiet page is a bit of a
/// word; what opens or changes a view clears it.
pub(crate) fn soft_quiet() -> bool {
    #[cfg(test)]
    if SOFT_QUIET_OFF_IN_TEST.get() {
        return false;
    }
    true
}

/// Since the last frame line: table pages skipped as quiet, pages noted
/// quiet, and (diagnostic, [`quiet_check`]) pages found skipped wrongly.
static SOFT_QUIET_COUNTS: Counts<3> = Counts::new();
/// [`quiet_check`]'s, for what is said of it.
static QUIET_WRONG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Diagnostic (`VICTORY_SOFT_QUIET_CHECK=1`; off by default): every page an
/// asking skips as quiet is looked at as without [`soft_quiet`], and said if
/// it is not guarded (and not a moment later either: an opening beside it
/// is seen between its steps). The count stays 0 if the bits are right.
fn quiet_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_SOFT_QUIET_CHECK").is_some_and(|v| v == "1"))
}

/// The other view at `other` of a table page's physical page: read-only by
/// our hand, aliased, claimed by nobody, or a page of the table itself. (In
/// this order, the claim last: who guards a view stamps its table pages
/// before letting go of the claim, `stamp_soft_written`.)
fn guarded_for_table(other: usize) -> bool {
    let block = other / BLOCK;
    if crate::soft::any(block * BLOCK, (block + 1) * BLOCK) {
        return true;
    }
    let set = PROTECTED_BLOCKS.contains(block) && ALIASED_BLOCKS.contains(block);
    std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
    set && !BUSY.any(block, block + 1)
}

/// [`quiet_check`] of the table pages `skipped` (a bit each) of word `word`.
fn check_quiet(word: usize, skipped: u64) {
    let guarded = |page: usize| crate::inplace::pages_of(page * BLOCK).into_iter().filter(|&at| at != page * BLOCK).all(guarded_for_table);
    for bit in BitsOf(skipped) {
        let page = word * 64 + bit;
        let mut quiet = true;
        for _ in 0..4 {
            if guarded(page) {
                quiet = false;
                break;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
            if crate::soft::quiet_word(word) >> bit & 1 == 0 || !crate::soft::any(page * BLOCK, page * BLOCK + 1) {
                quiet = false;
                break;
            }
        }
        if quiet {
            SOFT_QUIET_COUNTS.add(2, 1);
            let n = QUIET_WRONG.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 16 || n.is_power_of_two() {
                tracing::warn!(
                    page = format_args!("{:#x}", page * BLOCK),
                    views = ?crate::inplace::pages_of(page * BLOCK).into_iter().map(|at| format!("{at:#x}:{}", block_state(at))).collect::<Vec<_>>(),
                    "a table page was skipped as quiet though a view of its physical page is not guarded (VICTORY_SOFT_QUIET_CHECK=1)"
                );
            }
        }
    }
}

/// [`soft_guard_free`]'s look at the table pages of `[start, end)` (whole
/// blocks): those whose other views may need guarding (or telling) go into
/// `pages` and `others` as [`crate::inplace::shown_elsewhere_into`] gives
/// them, for the look under the lock; how many were left out.
fn table_pages_unguarded(start: usize, end: usize, pages: &mut Vec<(usize, usize, usize)>, others: &mut Vec<usize>) -> u64 {
    use std::sync::atomic::Ordering::SeqCst;
    let guarded_already = guarded_for_table;
    let by_bits = soft_quiet();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let (mut noted, mut skipped) = (0u64, 0u64);
    for free in [true, false] {
        pages.clear();
        others.clear();
        let before = GUARDS_ALONE.load(SeqCst);
        let free = free && before.is_multiple_of(2);
        let mut quiet = 0u64;
        for word in first / 64..last.div_ceil(64) {
            let table = crate::soft::table_word(word) & in_word(word * 64, first, last);
            if table == 0 {
                continue;
            }
            // (Set and cleared by who holds the page's lock, a moment each:
            // a page found set here was guarded at that moment. The bits
            // before anything else is read.)
            let skip = if by_bits { table & crate::soft::quiet_word(word) } else { 0 };
            if skip != 0 {
                quiet += u64::from(skip.count_ones());
                skipped += u64::from(skip.count_ones());
                if quiet_check() {
                    check_quiet(word, skip);
                }
            }
            for bit in BitsOf(table & !skip) {
                let page = (word * 64 + bit) * BLOCK;
                let at = others.len();
                match crate::inplace::alias_of(page) {
                    crate::inplace::Alias::Alone => {
                        if by_bits {
                            crate::soft::note_quiet(page / BLOCK, || crate::inplace::alias_known(page) == Some(crate::inplace::Alias::Alone));
                        }
                        continue;
                    }
                    crate::inplace::Alias::One(other) => {
                        if free && guarded_already(other) {
                            quiet += 1;
                            if by_bits {
                                noted += 1;
                                crate::soft::note_quiet(page / BLOCK, || {
                                    crate::inplace::alias_known(page) == Some(crate::inplace::Alias::One(other)) && guarded_already(other)
                                });
                            }
                            continue;
                        }
                        others.push(other);
                    }
                    crate::inplace::Alias::Many => {
                        // The census is read for this page alone: a read guard
                        // kept across the loop deadlocked (2026-11-28, hang at
                        // loading). `alias_of` above takes the same lock again
                        // for the next page. A writer waiting meanwhile (the
                        // title unmapping, `title_memory_changed`) holds back
                        // that second read: std's RwLock lets no new reader in
                        // ahead of a waiting writer. So the writer waited for
                        // our first guard, and every reader of the census
                        // waited for the writer.
                        let mut census = crate::inplace::ViewsCursor::open();
                        census.other_pages_into(page, others);
                        if others.len() == at {
                            continue;
                        }
                        if free && others[at..].iter().all(|&other| guarded_already(other)) {
                            if by_bits {
                                noted += 1;
                                // (With the census held: the views stay the
                                // ones found, until the bit is set.)
                                crate::soft::note_quiet(page / BLOCK, || others[at..].iter().all(|&other| guarded_already(other)));
                            }
                            drop(census);
                            others.truncate(at);
                            quiet += 1;
                            continue;
                        }
                    }
                }
                pages.push((page, at, others.len() - at));
            }
        }
        std::sync::atomic::fence(SeqCst);
        if !free || GUARDS_ALONE.load(SeqCst) == before {
            if noted != 0 {
                SOFT_QUIET_COUNTS.add(1, noted);
            }
            if skipped != 0 {
                SOFT_QUIET_COUNTS.add(0, skipped);
            }
            return quiet;
        }
        // Someone held the guards alone meanwhile: all of it under the lock.
    }
    0
}

/// [`guard_soft_aliases`] the quick way ([`soft_guard_quick`]).
fn guard_soft_aliases_in(start: usize, end: usize, pages: &mut Vec<(usize, usize, usize)>, others: &mut Vec<usize>) -> Vec<(usize, bool, bool)> {
    // (However many views show the page: a page the title maps at many
    // addresses at once is still one page its pool writes.)
    let mut quiet = 0u64;
    if soft_guard_free() {
        quiet = table_pages_unguarded(start / BLOCK * BLOCK, end, pages, others);
    } else {
        crate::inplace::shown_elsewhere_into(start / BLOCK * BLOCK, end, |page| crate::soft::any(page, page + BLOCK), pages, others);
    }
    SOFT_ALIAS_LOOKS.add(0, 1);
    SOFT_ALIAS_LOOKS.add(1, pages.len() as u64 + quiet);
    SOFT_ALIAS_LOOKS.add(3, quiet);
    if pages.is_empty() {
        SOFT_ALIAS_LOOKS.add(2, quiet);
        return Vec::new();
    }
    guard_soft_aliases_collected(pages, others, quiet)
}

/// Bulk version of [`guard_soft_aliases`] over the sorted, merged page ranges
/// returned by [`merge_page_ranges`]. The caller uses these same ranges to
/// snapshot pending notices before guards are set. A single
/// [`protect_aliases_batch`] coalesces contiguous pool blocks across ranges.
pub(crate) fn guard_soft_aliases_page_ranges(ranges: &[(usize, usize)]) -> Vec<(usize, bool, bool)> {
    if !view_guard() || ranges.is_empty() {
        return Vec::new();
    }
    let bytes = |(first, last): (usize, usize)| (first * BLOCK, last.saturating_mul(BLOCK));
    if !soft_guard_quick() {
        let mut all = Vec::new();
        for (start, end) in ranges.iter().copied().map(bytes) {
            all.extend(guard_soft_aliases_as_before(start, end));
        }
        return all;
    }

    let mut pages: Vec<(usize, usize, usize)> = Vec::new();
    let mut others: Vec<usize> = Vec::new();
    let mut quiet = 0u64;
    let free = soft_guard_free();
    let mut tmp_pages: Vec<(usize, usize, usize)> = Vec::new();
    let mut tmp_others: Vec<usize> = Vec::new();
    for (start, end) in ranges.iter().copied().map(bytes) {
        if free {
            quiet += table_pages_unguarded(start, end, &mut tmp_pages, &mut tmp_others);
        } else {
            crate::inplace::shown_elsewhere_into(
                start,
                end,
                |page| crate::soft::any(page, page + BLOCK),
                &mut tmp_pages,
                &mut tmp_others,
            );
        }
        if !tmp_pages.is_empty() {
            let base = others.len();
            others.extend_from_slice(&tmp_others);
            pages.extend(tmp_pages.iter().map(|&(page, first, count)| (page, base + first, count)));
        }
    }
    SOFT_ALIAS_LOOKS.add(0, 1);
    SOFT_ALIAS_LOOKS.add(1, pages.len() as u64 + quiet);
    SOFT_ALIAS_LOOKS.add(3, quiet);
    if pages.is_empty() {
        SOFT_ALIAS_LOOKS.add(2, quiet);
        return Vec::new();
    }
    guard_soft_aliases_collected(&pages, &others, quiet)
}

fn guard_soft_aliases_collected(
    pages: &[(usize, usize, usize)],
    others: &[usize],
    mut quiet: u64,
) -> Vec<(usize, bool, bool)> {
    install();
    let mut written = Vec::new();
    let by_bits = soft_quiet();
    let mut newly_covered: Vec<(usize, usize, usize)> = Vec::new();
    let mut each = |g: &Guards, mut claims: Option<&mut Claims>| {
        let mut pending_pages: Vec<usize> = Vec::new();
        let mut to_protect: Vec<usize> = Vec::new();
        for (idx, &(page, first, count)) in pages.iter().enumerate() {
            let others = &others[first..first + count];
            // Every other view guarded for the table's pages already: nothing
            // to change, nothing to tell (see [`soft_guard_quick`]).
            let guarded_already = |other: usize| {
                let block = other / BLOCK;
                (g.protected.contains(block) && g.aliased.contains(block) && !BUSY.any(block, block + 1))
                    || crate::soft::any(block * BLOCK, (block + 1) * BLOCK)
            };
            if others.iter().all(|&other| guarded_already(other)) {
                quiet += 1;
                if by_bits {
                    newly_covered.push((page, first, count));
                }
                continue;
            }
            pending_pages.push(idx);
            for &other in others {
                to_protect.push(other / BLOCK);
            }
        }
        if pending_pages.is_empty() {
            return;
        }
        // Sort & deduplicate alias blocks so we claim in ascending order
        // (deadlock-free) and coalesce contiguous 64 KiB blocks into a single
        // VirtualProtect syscall (1 TLB shootdown per contiguous run instead
        // of 1 per 64 KiB block).
        to_protect.sort_unstable();
        to_protect.dedup();
        let results = protect_aliases_batch(g, &to_protect, claims.as_deref_mut());
        for idx in pending_pages {
            let (page, first, count) = pages[idx];
            let others = &others[first..first + count];
            let (mut covered, mut opened) = (true, false);
            for &other in others {
                let block = other / BLOCK;
                let (now, guarded) = to_protect
                    .binary_search(&block)
                    .map_or((false, false), |pos| results[pos]);
                covered &= now;
                opened |= now && !guarded;
            }
            if covered && by_bits {
                newly_covered.push((page, first, count));
            }
            if !covered || opened {
                written.push((page, opened, covered));
            }
        }
    };
    if port_guard() {
        let g = guards_timed_shared();
        let mut claims = Claims::none();
        each(&g, Some(&mut claims));
        stamp_soft_written(&g, &written);
    } else {
        let g = guards_timed();
        each(&g, None);
        stamp_soft_written(&g, &written);
    }
    if by_bits && !newly_covered.is_empty() {
        let mut noted = 0u64;
        let mut cur = Vec::new();
        let mut census: Option<crate::inplace::ViewsCursor> = None;
        for (page, first, count) in newly_covered {
            let slice = &others[first..first + count];
            if count == 1 {
                let other = slice[0];
                crate::soft::note_quiet(page / BLOCK, || {
                    crate::inplace::alias_known(page) == Some(crate::inplace::Alias::One(other))
                        && guarded_for_table(other)
                });
                noted += 1;
            } else {
                // Keep lock order identical to `table_pages_unguarded`:
                // open `ViewsCursor` (census read) BEFORE `note_quiet` (quiet
                // page lock), hoisted once across all multi-alias pages.
                let cursor = census.get_or_insert_with(crate::inplace::ViewsCursor::open);
                cur.clear();
                cursor.other_pages_into(page, &mut cur);
                if !cur.is_empty() && cur.iter().all(|&other| guarded_for_table(other)) {
                    crate::soft::note_quiet(page / BLOCK, || cur.iter().all(|&other| guarded_for_table(other)));
                    noted += 1;
                }
            }
        }
        if noted != 0 {
            SOFT_QUIET_COUNTS.add(1, noted);
        }
    }
    SOFT_ALIAS_LOOKS.add(2, quiet);
    written
}

/// The table's pages [`guard_soft_aliases`] answers (a view of theirs
/// opened until now, or one that cannot be guarded now) stamped, before the
/// guards' lock and the claims of their views are let go: from the moment a
/// view is read-only and noted so, another asking finds nothing to do for
/// its table page (with renderer port #6, once the claim is let go) and
/// answers from the stamps, so the stamp of what came through it while it
/// was open must be there by then. (Stamped after, by the caller, an asking
/// beside could miss a write made before it: the test
/// `no_write_through_the_pool_is_lost_between_askers`.) A leaf lock.
fn stamp_soft_written(g: &Guards, written: &[(usize, bool, bool)]) {
    if written.is_empty() {
        return;
    }
    let pages: Vec<usize> = written.iter().map(|w| w.0).filter_map(|page| {
        let number = page / BLOCK;
        if fault_soft_short() && crate::soft::dirty_parts_on()
            && let crate::inplace::Alias::One(other) = crate::inplace::alias_of(page)
            && sample_short_guard(g, other / BLOCK, Some(number)).is_some()
        {
            return None;
        }
        Some(number)
    }).collect();
    crate::soft::stamp_now(&pages);
}

/// [`guard_soft_aliases`] as it was before [`soft_guard_quick`].
fn guard_soft_aliases_as_before(start: usize, end: usize) -> Vec<(usize, bool, bool)> {
    // (However many views show the page: a page the title maps at many
    // addresses at once is still one page its pool writes.)
    let pairs: Vec<(usize, Vec<usize>)> = crate::inplace::shown_elsewhere_up_to(start / BLOCK * BLOCK, end, usize::MAX)
        .into_iter()
        .filter(|(page, _)| crate::soft::any(*page, page + BLOCK))
        .collect();
    if pairs.is_empty() {
        return Vec::new();
    }
    install();
    let mut written = Vec::new();
    let mut each = |g: &Guards, mut claims: Option<&mut Claims>| {
        for (page, others) in &pairs {
            let (mut covered, mut opened) = (true, false);
            for &other in others {
                // Read-only since before (or a page of the table itself,
                // which faults): nothing came through it unseen. (As found
                // under the block's claim.)
                let (now, guarded) = protect_alias_was(g, other / BLOCK, claims.as_deref_mut());
                covered &= now;
                opened |= now && !guarded;
            }
            if !covered || opened {
                written.push((*page, opened, covered));
            }
        }
    };
    if port_guard() {
        let g = guards_timed_shared();
        let mut claims = Claims::none();
        each(&g, Some(&mut claims));
        stamp_soft_written(&g, &written);
    } else {
        let g = guards_timed();
        each(&g, None);
        stamp_soft_written(&g, &written);
    }
    written
}

/// The runtime mapped `[at, at + len)`, a page its table showed, at a
/// fault (`crate::soft::title_memory_soft_mapped`): a view from now on.
/// What the guards noted while nothing was mapped there (absent, a known
/// hole, its bits) is forgotten, so that it is guarded and asked about as
/// any view.
pub(crate) fn soft_page_mapped(at: usize, len: usize) {
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    if port_guard() {
        let g = guards_shared();
        guards_settled(&g, first, last);
        let absent: Vec<usize> = g.absent.range(first..last).collect();
        for block in absent {
            g.absent.remove(block);
            g.held.remove(block);
        }
        for block in first..last {
            PUBLISHED.clear(block);
        }
        return;
    }
    let absent = {
        let g = guards_shared();
        guards_settled(&g, first, last);
        g.absent.range(first..last).next().is_some()
    };
    if absent {
        let g = guards();
        let absent: Vec<usize> = g.absent.range(first..last).collect();
        for block in absent {
            g.absent.remove(block);
            g.held.remove(block);
        }
    }
    for block in first..last {
        PUBLISHED.clear(block);
    }
}

/// Diagnostics (`VICTORY_REFRESH_CHECK`): what the guards hold of the 64 KiB
/// block at `at`, in letters: P read-only by our hand (and p: its bit),
/// C clean, A absent, H a known hole, L aliased, R resting after a write,
/// K left alone (the kernel writes it or a mapping changes), B written
/// beside, U its bit says all of its writes are in the journal, W its 4 KiB
/// pages can be written now, T the runtime's table shows it.
pub(crate) fn block_state(at: usize) -> String {
    let block = at / BLOCK;
    let g = guards_shared();
    let mut s = String::new();
    for (on, letter) in [
        (g.protected.contains(block), 'P'),
        (PROTECTED.any(block, block + 1), 'p'),
        (g.clean.contains(block), 'C'),
        (g.absent.contains(block), 'A'),
        (g.held.contains(block), 'H'),
        (g.aliased.contains(block), 'L'),
        (g.rests(block, rest()), 'R'),
        (g.left_alone(block), 'K'),
        (BESIDE.any(block, block + 1), 'B'),
        (PUBLISHED.any(block, block + 1), 'U'),
        (writable(block * BLOCK), 'W'),
        (crate::soft::any(block * BLOCK, (block + 1) * BLOCK), 'T'),
    ] {
        if on {
            s.push(letter);
        }
    }
    if s.is_empty() {
        s.push('-');
    }
    s
}

/// Native view blocks last opened by our guard code while their mapping was
/// leased. Missing bits give no information about the OS protection.
static GUARD_WRITABLE: Bits = Bits::new();

fn watch_view_protection() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let requested = victory_core::env::var_os("VICTORY_WATCH_VIEW_PROTECTION");
        let allowed = match requested.as_deref() {
            Some(value) => value != "0" && !crate::memory::rt_enabled(),
            None => victory_core::config::native_1440p60_defaults(),
        };
        let on = allowed
            && !crate::switch::on("VICTORY_COLOR_READ_SAMPLE")
            && !crate::switch::on("VICTORY_SERIES_X_BUFFER_SAMPLE");
        if on {
            let source = if requested.is_none() { "profile" } else { "environment" };
            tracing::info!(target: "victory_gpu::native60_memory", source, "trusted XMem view protection enabled");
        }
        on
    })
}

fn forget_guard_writable(at: usize, len: usize) {
    if len != 0 && watch_view_protection() {
        for block in GUARD_WRITABLE.set_in(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK)) {
            GUARD_WRITABLE.clear(block);
        }
    }
}

struct OwnedGuardView {
    at: usize,
    len: usize,
    _mapping: Reading,
}

/// `MapViewOfFile3` native physical views belong to XMem and are created
/// read-write. The same registry holds logical soft views, so rule those out.
/// Try rather than wait while holding guard locks or block claims.
fn owned_guard_view(at: usize, len: usize) -> Option<OwnedGuardView> {
    let end = at.checked_add(len)?;
    const MAX_TRACKED_RUN: usize = 8 << 20;
    if !watch_view_protection() || !at.is_multiple_of(BLOCK) || !len.is_multiple_of(BLOCK) || len == 0 || len > MAX_TRACKED_RUN {
        return None;
    }
    let mapping = title_memory_reading_now_of(at, len)?;
    if crate::soft::any(at, end) || !crate::inplace::within_one_registered_view(at, len) {
        return None;
    }
    Some(OwnedGuardView { at, len, _mapping: mapping })
}

impl OwnedGuardView {
    /// Change the view only while the caller holds its claims and has proved
    /// the run committed with identical compatible access. Failure leaves
    /// the ordinary query and per-block fallback in charge.
    fn protect(&self, wanted: u32) -> bool {
        use windows_sys::Win32::System::Memory::VirtualProtect;
        let mut old = 0;
        // SAFETY: a live leased view of the exact range and an output pointer.
        let done = unsafe { VirtualProtect(self.at as _, self.len, wanted, &mut old) != 0 };
        #[cfg(feature = "diagnostics")]
        if done && crate::timeline::on() {
            crate::timeline::told("watch: trusted view protection", self.at, self.len as u64);
        }
        done
    }
}

/// Changes a homogeneous committed run under the caller's guard lock.
/// A single query covers a run, avoids a protection call if already
/// correct, and avoids rolling back mixed flags using only the first page.
fn protect_uniform_view(at: usize, len: usize, wanted: u32) -> bool {
    protect_view_region(at, len, wanted, false).1
}

/// Protects a complete region or its block-aligned prefix. The returned byte
/// count is also the range to retry block by block if protection failed.
fn protect_view_region(at: usize, len: usize, wanted: u32, split_regions: bool) -> (usize, bool) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualProtect, VirtualQuery,
    };
    if wanted == PAGE_READONLY && watch_view_protection() {
        let mapping = if let Some(end) = at.checked_add(len)
            && GUARD_WRITABLE.all(at / BLOCK, end / BLOCK)
        {
            owned_guard_view(at, len)
        } else {
            None
        };
        forget_guard_writable(at, len);
        if let Some(mapping) = mapping
            && mapping.protect(wanted)
        {
            return (len, true);
        }
    }
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the query fills the local structure.
    if unsafe { VirtualQuery(at as _, &mut info, size_of_val(&info)) } == 0 {
        return (if split_regions { BLOCK } else { len }, false);
    }
    let available = (info.BaseAddress as usize).saturating_add(info.RegionSize).saturating_sub(at);
    let bytes = if split_regions && available < len {
        // A 64 KiB block that crosses a region boundary takes the existing
        // single-block fallback even if only its first 4 KiB are different.
        (available / BLOCK * BLOCK).max(BLOCK)
    } else {
        len
    };
    if available < bytes || info.State != MEM_COMMIT || !matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE) {
        return (bytes, false);
    }
    if info.Protect == wanted {
        return (bytes, true);
    }
    let mut previous = 0;
    // SAFETY: one committed region, held against changes by the caller.
    (bytes, unsafe { VirtualProtect(at as _, bytes, wanted, &mut previous) != 0 })
}

/// [`protect`] for one range, without the other views of its pages.
fn protect_here(g: &Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let set = |from: usize, to: usize| {
        if (from..to).all(|block| g.protected.contains(block)) {
            return true;
        }
        if to - from > 1 {
            let done = protect_uniform_view(from * BLOCK, (to - from) * BLOCK, PAGE_READONLY);
            if done {
                guard_class(from, to - from);
                #[cfg(feature = "diagnostics")]
                tally(5, (to - from) as u64);
            }
            return done;
        }
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        forget_guard_writable(from * BLOCK, BLOCK);
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        if done || to - from == 1 {
            guard_class(from, to - from);
            #[cfg(feature = "diagnostics")]
            tally(5, (to - from) as u64);
        }
        #[cfg(feature = "diagnostics")]
        tally(8, started.elapsed().as_nanos() as u64);
        done
    };
    let note = |g: &Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
    };
    let run = |from: usize, to: usize| {
        if set(from, to) {
            #[cfg(test)]
            in_flight(Step::ReadOnly);
            note(g, from, to);
            return;
        }
        protect_each(g, from, to, &set, &note);
    };
    // Ahead of the protection (`PROTECTED`).
    (from..to).for_each(|block| PROTECTED.set(block));
    #[cfg(test)]
    in_flight(Step::Noted);
    // What the kernel has begun to write or the runtime is remapping since the
    // caller looked is left open ([`left_alone_now`]: looked at with the bits set).
    let mut at = from;
    for (first, last) in left_alone_in(from, to) {
        if at < first {
            run(at, first);
        }
        for block in first.max(at)..last {
            // (Unless it is read-only by now: guarded as another view's block
            // between the caller's look at it and its claim. It is not ours
            // to take the bit of; the write finds it, and opens the block.)
            if !g.protected.contains(block) {
                PROTECTED.clear(block);
            }
        }
        at = at.max(last);
    }
    if at < to {
        run(at, to);
    }
}

/// [`protect_here`] block by block, of a run that could not be made read-only
/// as one; the blocks' bits are set.
fn protect_each(g: &Guards, from: usize, to: usize, set: &impl Fn(usize, usize) -> bool, note: &impl Fn(&Guards, usize, usize)) {
    let mut uncommitted_until = from;
    for block in from..to {
        // (Not one question a block of a region that is not there.)
        if block >= uncommitted_until && set(block, block + 1) {
            note(g, block, block + 1);
            continue;
        }
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block < uncommitted_until {
            let hole = known_holes() && placeholder(block);
            #[cfg(test)]
            in_flight(Step::Absent);
            g.absent.insert(block);
            if hole {
                g.held.insert(block);
            }
        }
        // (After what was found is noted: [`guards_settled`].)
        PROTECTED.clear(block);
    }
}

/// Whether [`uncommitted_end`] answers from the kernel's record of the
/// allocation when that settles it (`VICTORY_REGION_QUERY=1`; unset or `0`:
/// always `VirtualQuery`, as before). Moving street 6.12, 3 runs each: off
/// 26.47 FPS median, on 26.25: no gain here, so off. Ported from ReVIctory 627da77: `VirtualQuery`
/// walks the page tables to the end of the run it reports, which the title's
/// big graphics reservations make long; the record answers a placeholder, an
/// allocation reserved whole and one committed whole at once, and the rest
/// is asked of `VirtualQuery` as before.
fn region_query() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| victory_core::env::var_os("VICTORY_REGION_QUERY").is_some_and(|v| v == "1"))
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    if region_query()
        && let Some(region) = query_region(block)
    {
        let end = region.allocation_base.saturating_add(region.region_size) / BLOCK;
        if region.region_type & REGION_PLACEHOLDER != 0 {
            return end.max(block);
        }
        if region.region_type & REGION_PRIVATE != 0 {
            if region.commit_size == 0 {
                return end.max(block);
            }
            if region.commit_size >= region.region_size {
                return block;
            }
        }
    }
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
fn open(g: &Guards, start: usize, end: usize) -> usize {
    open_given(g, start, end, None)
}

/// [`open`]; `given`: the blocks of the page's views, for a fault opening one
/// block with the lock shared, which holds their claims ([`open_faulted`]).
fn open_given(g: &Guards, start: usize, end: usize, given: Option<&[usize]>) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.aliased.remove(block);
            // A view the runtime's table's pages of this physical page are
            // guarded through (`crate::soft`, [`guard_soft_aliases`]) is
            // opened for writing: those pages are looked at again once it is
            // guarded again.
            crate::soft::view_opened(block * BLOCK, BLOCK);
            let others: Vec<usize> = match given {
                Some(given) => given.to_vec(),
                None => crate::inplace::pages_of(block * BLOCK).into_iter().map(|p| p / BLOCK).collect(),
            };
            for other in others {
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    PUBLISHED.clear(other);
                    continue;
                }
                g.aliased.remove(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// Gives write access back to `blocks`, guarded ones.
fn unguard(g: &Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // Read the owner bits before any are cleared. The caller keeps these
    // blocks under claims (or holds GUARDS exclusively).
    let tracked = watch_view_protection() && blocks.iter().all(|&block| g.protected.contains(block));
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    for &block in blocks {
        forget_guard_writable(block * BLOCK, BLOCK);
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        // (What opened it through `open_given` told the table's pages of the
        // view it took out of `aliased`.)
        if g.aliased.contains(block) {
            crate::soft::guard_opened(block);
        }
    }
    #[cfg(test)]
    in_flight(Step::Opening);
    let unguard_one = |block: usize| {
        let at = block * BLOCK;
        let mapping = if tracked { owned_guard_view(at, BLOCK) } else { None };
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect(at as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0 {
                if !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
                    // An unexpected protection keeps its original access.
                    VirtualProtect(at as *const _, BLOCK, old, &mut old);
                } else if mapping.is_some() {
                    GUARD_WRITABLE.set(block);
                }
            }
        }
        PROTECTED.clear(block);
    };
    if blocks.len() <= 1 {
        for &block in blocks {
            unguard_one(block);
        }
    } else {
        // Coalesce contiguous 64 KiB blocks into one VirtualProtect call per run
        // (with single-block fallback across view boundaries).
        let sorted_buf;
        let ordered: &[usize] = if blocks.windows(2).all(|w| w[0] < w[1]) {
            blocks
        } else {
            let mut v = blocks.to_vec();
            v.sort_unstable();
            v.dedup();
            sorted_buf = v;
            &sorted_buf
        };
        let mut i = 0;
        while i < ordered.len() {
            let mut j = i + 1;
            while j < ordered.len() && ordered[j] == ordered[j - 1] + 1 {
                j += 1;
            }
            let run_len = j - i;
            if run_len == 1 {
                unguard_one(ordered[i]);
            } else {
                let from = ordered[i];
                let at = from * BLOCK;
                let len = run_len * BLOCK;
                let mapping = if tracked { owned_guard_view(at, len) } else { None };
                if mapping.as_ref().is_some_and(|mapping| mapping.protect(PAGE_READWRITE))
                    || protect_uniform_view(at, len, PAGE_READWRITE)
                {
                    for block in from..from + run_len {
                        if mapping.is_some() {
                            GUARD_WRITABLE.set(block);
                        }
                        PROTECTED.clear(block);
                    }
                } else {
                    for &block in &ordered[i..j] {
                        unguard_one(block);
                    }
                }
            }
            i = j;
        }
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
    }
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    crate::soft::bytes_changed(at, len);
    // The length is the title's (`fread`'s size times count, saturated).
    let end = at.saturating_add(len);
    let last = end.div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let opened = if port_guard() {
            let g = guards_timed_shared();
            open_range_shared(&g, at, end)
        } else {
            let g = guards_timed();
            open(&g, at, end)
        };
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    // A placed texture there changes with no descriptor written.
    crate::descriptor::host::remapped(at, len);
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]).
pub struct KernelWrite(usize, usize);

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    let end = at.saturating_add(len);
    let (first, last) = (at / BLOCK, end.div_ceil(BLOCK));
    if len != 0 {
        // Record the range BEFORE looking for protected blocks: a refresh
        // that looks whether the kernel writes a block after this finds that
        // it does and leaves it open; one that looked before this had set the
        // block's bit of `PROTECTED` before that ([`kernel_left_alone`]), and
        // the opening below finds the bit, waits for the claim the refresh
        // holds until the block is read-only and noted so, and opens it. (The
        // refresh's first look, as it walks its range, is made with neither
        // bit nor claim, and is only to spare it the second.)
        KERNEL_WRITES.write().unwrap_or_else(|e| e.into_inner()).push((first, last));
        KERNEL_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if our_writes_noted() {
            OUR_WRITES_ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        #[cfg(test)]
        in_flight(Step::WriteNoted);
    }
    if port_guard() {
        let g = guards_timed_shared();
        if PROTECTED.any(first, last) {
            open_range_shared(&g, at, end);
        }
        let has_absent = len != 0 && g.absent.range(first..last).next().is_some();
        drop(g);
        if has_absent {
            let g = guards_timed();
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    PUBLISHED.clear(block);
                }
            }
        }
    } else {
        let g = guards_timed();
        open(&g, at, end);
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    PUBLISHED.clear(block);
                }
            }
        }
    }
    crate::descriptor::host::remapped(at, len);
    KernelWrite(first, if len == 0 { first } else { last })
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        if self.0 == self.1 {
            return;
        }
        note_our_write(self.0 * BLOCK, (self.1 - self.0) * BLOCK);
        let mut kernel = KERNEL_WRITES.write().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = kernel.iter().position(|&r| r == (self.0, self.1)) {
            kernel.swap_remove(i);
            KERNEL_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
        if our_writes_noted() {
            OUR_WRITES_ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// What `VICTORY_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match victory_core::env::var("VICTORY_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Upstream's c75fdba does the same for its trackers (its `Writing` marks
/// the pages once more when dropped; page destinations are reported at
/// each address showing them). Here it is counted always and acted on as
/// [`page_writes`] says. Called without the runtime's page-table lock;
/// takes the guards' lock, then, alone, the lock of the ranges kept for
/// the texture pass.
pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    note_our_write(at, len);
    crate::recomp_mem::invalidate_synced(at as u64, len as u64);
    let mode = page_writes();
    let end = at.saturating_add(len);
    // The runtime's table's pages there and at other addresses of the same
    // physical pages (`crate::soft`).
    crate::soft::bytes_changed(at, len);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            return;
        }
    }
    if port_guard() {
        let g = guards_shared();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open_range_shared(&g, at, end);
        }
    } else {
        let g = guards();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&g, at, end);
        }
    }
    // A placed texture there changed with no descriptor written.
    crate::descriptor::host::page_written(at, len);
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    if !view_guard() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    if !ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        return;
    }
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    if port_guard() {
        let g = guards_shared();
        // `PROTECTED` is set ahead of `cover`'s view lookup, so claiming every
        // `PROTECTED` block in `ranges` in sorted order waits out any in-flight
        // guard and opens every guarded view together without taking `GUARDS`
        // exclusively.
        let guarded = || {
            let mut blocks: Vec<usize> =
                ranges.iter().flat_map(|&(at, n)| PROTECTED.set_in(at / BLOCK, (at + n).div_ceil(BLOCK))).collect();
            blocks.sort_unstable();
            blocks.dedup();
            blocks
        };
        let mut wanted = guarded();
        let _claims = loop {
            if wanted.is_empty() {
                return;
            }
            #[cfg(test)]
            in_flight(Step::ViewsFound);
            let claims = Claims::wait_for(&wanted);
            // Another view may have been guarded since the look, and made
            // clean relying on one of these before it was claimed: that one
            // is to be opened with them (they are not told as written, and it
            // would be taken for unwritten beside them, writable). A guard
            // that comes after this look does not get these claims, and its
            // block is not clean.
            let now = guarded();
            if now.iter().all(|block| wanted.binary_search(block).is_ok()) {
                break claims;
            }
            drop(claims);
            wanted = now;
        };
        let blocks: Vec<usize> = wanted.into_iter().filter(|&b| g.protected.contains(b)).collect();
        if blocks.is_empty() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
        unguard(&g, &blocks);
        return;
    }
    let g = guards();
    let blocks: Vec<usize> =
        ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
    #[cfg(feature = "diagnostics")]
    ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
    unguard(&g, &blocks);
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    // Note changing ranges FIRST (SeqCst) so no concurrent shared guard starts
    // protecting them while we open.
    for &other in &others {
        add_changing_range(other / BLOCK, other / BLOCK + 1);
    }
    if port_guard() {
        let g = guards_shared();
        for &other in &others {
            g.clean.remove(other / BLOCK);
            PUBLISHED.clear(other / BLOCK);
        }
        open_range_shared(&g, at, at.saturating_add(len));
        for other in others {
            open_range_shared(&g, other, other + BLOCK);
        }
        return;
    }
    let g = guards();
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        PUBLISHED.clear(other / BLOCK);
    }
    open(&g, at, at.saturating_add(len));
    for other in others {
        open(&g, other, other + BLOCK);
    }
}

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
///
/// Only with `VICTORY_MAPPING_RANGES=0` ([`by_range`]); otherwise reads and
/// changes hold the bytes they touch ([`Spans`]).
static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Whether a read in place and a change of mapping keep apart only when
/// their bytes meet ([`Spans`]), not whatever memory each touches
/// ([`MAPPING`]); `VICTORY_MAPPING_RANGES=0` holds all of title memory for
/// each, as before. On by default.
///
/// With one lock over all of title memory each texture refresh waited for
/// every change of mapping anywhere, and each change for the refresh under
/// way. While the world streams in the title changes mappings 650-1,100
/// times a frame, many a page at a time (`XMemMapPhysicalPagesScatter`
/// maps each page on its own). With the one lock the refreshes waited 203
/// ms of an 801 ms frame for title memory to hold still; holding only the
/// bytes touched, 0 ms of a 486 ms frame (medians, a pair of runs).
pub(crate) fn by_range() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| ranges_value(victory_core::env::var_os("VICTORY_MAPPING_RANGES").as_deref()))
}

/// Whether `VICTORY_MAPPING_RANGES`'s `value` asks for the range locks: set,
/// and not `0` (only `=0` restores the one lock).
fn ranges_value(value: Option<&std::ffi::OsStr>) -> bool {
    value.is_none_or(|v| v != "0")
}

/// Reads of title memory in place under way, and changes of its mapping, by
/// the bytes they touch ([`by_range`]).
///
/// A read registers its one range; a change of mapping the ranges of the
/// bytes it changes (a page-mapping copy may change many pages at once). A
/// read waits while a change's bytes meet its own; a change waits while a
/// read's bytes meet its own, or a change already under way does. A change
/// that is only waiting still keeps reads out of its bytes, so that one read
/// after another cannot keep it waiting.
///
/// The cost is by the readers and changes there are at once, not by the
/// bytes: a read is 24 bytes (its number and two ends) and a change 40 and
/// 16 a range. They leave on drop; the two vectors keep the room they grew
/// to, so this is the most there ever were, a few hundred bytes in game.
/// Waiting is on [`SPANS`] and [`SPANS_LEFT`], a mutex and a condition
/// variable taken for a few pushes and comparisons, not for the read or the
/// change, so reads of bytes that do not meet still go on in parallel.
struct Spans {
    /// To tell them apart.
    next: u64,
    /// Reads under way: number, start and end.
    reads: Vec<(u64, usize, usize)>,
    /// Changes: number, the ranges they change, and whether under way (else
    /// waiting for the reads over those bytes to end; no read begins over
    /// them meanwhile).
    changes: Vec<Change>,
    /// Threads waiting on [`SPANS_LEFT`].
    waiting: usize,
}

/// A change of mapping in [`Spans`]: its number, the ranges of title memory
/// whose mapping it changes, and whether it is under way.
struct Change {
    id: u64,
    ranges: Vec<(usize, usize)>,
    under_way: bool,
}

impl Change {
    /// Whether the change touches a byte of `[at, end)`.
    fn meets(&self, at: usize, end: usize) -> bool {
        if at >= end {
            return false;
        }
        let first = self.ranges.partition_point(|&(_, stop)| stop <= at);
        self.ranges.get(first).is_some_and(|&(start, _)| start < end)
    }
}

static SPANS: Mutex<Spans> = Mutex::new(Spans { next: 0, reads: Vec::new(), changes: Vec::new(), waiting: 0 });

/// Told when a read or a change ends while a thread waits.
static SPANS_LEFT: Condvar = Condvar::new();

fn spans() -> std::sync::MutexGuard<'static, Spans> {
    SPANS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits until a read or a change ends.
fn spans_wait(mut s: std::sync::MutexGuard<'static, Spans>) -> std::sync::MutexGuard<'static, Spans> {
    s.waiting += 1;
    let mut s = SPANS_LEFT.wait(s).unwrap_or_else(|e| e.into_inner());
    s.waiting -= 1;
    s
}

/// The ranges of `ranges` that are not empty, sorted and with those that
/// meet or touch joined, so that a change holds each stretch once.
fn merged(ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut sorted: Vec<(usize, usize)> = ranges.iter().copied().filter(|&(start, stop)| start < stop).collect();
    sorted.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(sorted.len());
    for (start, stop) in sorted {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(stop),
            _ => out.push((start, stop)),
        }
    }
    out
}

/// A read of `[at, end)` under way in [`SPANS`]: waits for no change of
/// mapping to touch those bytes, then notes the read.
fn begin_read(at: usize, end: usize) -> Span {
    let mut s = spans();
    while s.changes.iter().any(|c| c.meets(at, end)) {
        s = spans_wait(s);
    }
    s.next += 1;
    let id = s.next;
    s.reads.push((id, at, end));
    Span(id, false)
}

/// [`begin_read`] if no change of mapping touches `[at, end)` now: `None`
/// while one does (or waits to).
fn begin_read_now(at: usize, end: usize) -> Option<Span> {
    let mut s = spans();
    if s.changes.iter().any(|c| c.meets(at, end)) {
        return None;
    }
    s.next += 1;
    let id = s.next;
    s.reads.push((id, at, end));
    Some(Span(id, false))
}

/// A change of the mapping of `ranges` under way in [`SPANS`]: waits for no
/// read to be under way over those bytes, and for no change already under
/// way to touch them, then notes the change.
fn begin_change(ranges: &[(usize, usize)]) -> Span {
    let ranges = merged(ranges);
    let mut s = spans();
    s.next += 1;
    let id = s.next;
    s.changes.push(Change { id, ranges, under_way: false });
    while {
        let change = s.changes.iter().find(|c| c.id == id).expect("change held until Span drops");
        s.reads.iter().any(|&(_, from, to)| change.meets(from, to))
            || s.changes.iter().any(|other| {
                other.id != id && other.under_way
                    && other.ranges.iter().any(|&(from, to)| change.meets(from, to))
            })
    } {
        s = spans_wait(s);
    }
    if let Some(c) = s.changes.iter_mut().find(|c| c.id == id) {
        c.under_way = true;
    }
    Span(id, true)
}

/// A read's or a change's place in [`SPANS`] (its number, and whether a
/// change), given up when dropped.
struct Span(u64, bool);

impl Drop for Span {
    fn drop(&mut self) {
        let mut s = spans();
        if self.1 {
            s.changes.retain(|c| c.id != self.0);
        } else if let Some(i) = s.reads.iter().position(|r| r.0 == self.0) {
            s.reads.swap_remove(i);
        }
        if s.waiting > 0 {
            SPANS_LEFT.notify_all();
        }
    }
}

/// What a read or a change of mapping holds: its bytes ([`by_range`]) or the
/// lock over all of title memory ([`MAPPING`]).
enum Kept<G> {
    All(#[allow(dead_code)] G),
    Bytes(#[allow(dead_code)] Span),
}

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping {
    #[allow(dead_code)]
    held: Kept<std::sync::RwLockWriteGuard<'static, ()>>,
}

impl Drop for Remapping {
    fn drop(&mut self) {
        // The change is done: what is there now may be guarded.
        if let Some((owner, true)) = CHANGING.take() {
            clear_changing_ranges(owner);
        }
        CHANGES.fetch_add(CHANGE_STEP - 1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The low bits count active remaps. The high bits advance on every begin
/// and end, including when two disjoint remaps overlap.
const CHANGE_COUNT_BITS: u32 = 16;
const CHANGE_STEP: u64 = 1 << CHANGE_COUNT_BITS;
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// The ID of this thread's remap and whether it marked any blocks.
    static CHANGING: std::cell::Cell<Option<(u64, bool)>> = const { std::cell::Cell::new(None) };
}

/// For [`again_after_change`]: a change epoch, odd while any remap is active.
pub(crate) fn changes() -> u64 {
    let state = CHANGES.load(std::sync::atomic::Ordering::SeqCst);
    ((state >> CHANGE_COUNT_BITS) << 1) | u64::from(state & (CHANGE_STEP - 1) != 0)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Wait for active remaps to finish, for at most 2 ms.
pub(crate) fn change_over() {
    if changes().is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while !changes().is_multiple_of(2) && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

/// [`changes`], when no change is under way (or one has been for a second).
fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for.
fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open_faulted(at).0 != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
///
/// Holds all of title memory: a change whose bytes are known takes
/// [`title_memory_remapping_of`] or [`title_memory_remapping_of_ranges`].
pub fn title_memory_remapping() -> Remapping {
    remapping(&[(0, usize::MAX)], by_range())
}

/// [`title_memory_remapping`] of a change of the mapping of `[at, at + len)`
/// only ([`by_range`]): reads of other bytes go on, and it waits only for
/// reads of these. `len` 0 changes nothing.
///
/// `at..at + len` must be all the bytes whose mapping the change touches:
/// `unmap` takes a view away whole and maps again the parts of it outside
/// the range, so a caller gives the views reaching out of it too
/// (`victory_hle`'s xmem `reach`).
pub fn title_memory_remapping_of(at: usize, len: usize) -> Remapping {
    remapping(&[(at, at.saturating_add(len))], by_range())
}

/// [`title_memory_remapping`] of a change of the mapping of many ranges at
/// once: one view of the runtime's table may map or unmap pages far apart
/// (a copy of a batch), and all of them change before any read of any may
/// begin.
pub fn title_memory_remapping_of_ranges(ranges: &[(usize, usize)]) -> Remapping {
    remapping(ranges, by_range())
}

/// [`title_memory_remapping`], holding `ranges` by the bytes they touch
/// (`by_range`) or the one lock ([`MAPPING`]).
fn remapping(ranges: &[(usize, usize)], by_range: bool) -> Remapping {
    // For the title's own threads ([`came_back`]).
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let held = if by_range {
        Kept::Bytes(begin_change(ranges))
    } else {
        Kept::All(MAPPING.write().unwrap_or_else(|e| e.into_inner()))
    };
    let state = CHANGES.fetch_add(CHANGE_STEP + 1, std::sync::atomic::Ordering::SeqCst);
    let owner = state >> CHANGE_COUNT_BITS;
    CHANGING.set(Some((owner, false)));
    Remapping { held }
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] Kept<std::sync::RwLockReadGuard<'static, ()>>);

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// (Found so by `crate::texture::committed`, or by the record of the views:
/// what the title has unmapped and a thread of ours is still to unmap, the
/// system alone says is there, `crate::soft::title_memory_leaving`.)
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    reading(0, usize::MAX, by_range())
}

/// [`title_memory_reading`] for `[at, at + len)` only: reads of other bytes
/// go on, and the runtime changes no mapping of these
/// ([`title_memory_remapping_of`]). A caller gives the bytes it reads and no
/// others.
pub fn title_memory_reading_of(at: usize, len: usize) -> Reading {
    reading(at, at.saturating_add(len), by_range())
}

/// [`title_memory_reading`], holding `[at, end)` by the bytes it touches
/// (`by_range`) or the one lock ([`MAPPING`]).
fn reading(at: usize, end: usize, by_range: bool) -> Reading {
    if !by_range {
        return Reading(Kept::All(MAPPING.read().unwrap_or_else(|e| e.into_inner())));
    }
    Reading(Kept::Bytes(begin_read(at, end)))
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    reading_now(0, usize::MAX, by_range())
}

/// [`title_memory_reading_of`] if it can be had at once: `None` while the
/// runtime changes a mapping of those bytes (or waits to).
pub fn title_memory_reading_now_of(at: usize, len: usize) -> Option<Reading> {
    reading_now(at, at.saturating_add(len), by_range())
}

/// [`title_memory_reading_now`], holding `[at, end)` by the bytes it
/// touches (`by_range`) or the one lock ([`MAPPING`]).
fn reading_now(at: usize, end: usize, by_range: bool) -> Option<Reading> {
    if !by_range {
        return match MAPPING.try_read() {
            Ok(guard) => Some(Reading(Kept::All(guard))),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(Kept::All(e.into_inner()))),
            Err(std::sync::TryLockError::WouldBlock) => None,
        };
    }
    begin_read_now(at, end).map(|span| Reading(Kept::Bytes(span)))
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
pub fn title_memory_remapped(at: usize, len: usize) {
    note_our_write(at, len);
    crate::recomp_mem::invalidate_synced(at as u64, len as u64);
    crate::texback::remapped(at, len);
    open_remapped(at, len);
}

fn open_remapped(at: usize, len: usize) {
    forget_guard_writable(at, len);
    if port_guard() {
        let g = title_memory_changed_shared(at, len);
        open_range_shared(&g, at, at.saturating_add(len));
        return;
    }
    open(&title_memory_changed(at, len), at, at.saturating_add(len));
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    unmapping(at, len, false);
}

/// Invalidates the changed soft mapping runs under the caller's remap
/// guard. Publish all block ranges once so readers cannot guard any of
/// these pages while their old mapping records are being removed.
pub fn title_memory_unmapping_runs(runs: impl Iterator<Item = (usize, usize)> + Clone) {
    add_changing_ranges(runs.clone().filter(|&(_, len)| len != 0).map(|(at, len)| {
        (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK))
    }));
    for (at, len) in runs {
        unmapping(at, len, true);
    }
}

/// Replace soft views under a single remapping guard. Every newly shown run
/// must be covered by the changed runs, whose invalidations also cover the
/// new mapping. Reopen protection on the newly shown ranges as before.
pub fn title_memory_replaced_runs(
    changed: impl Iterator<Item = (usize, usize)> + Clone,
    shown: impl IntoIterator<Item = (usize, usize)>,
) {
    title_memory_unmapping_runs(changed);
    for (at, len) in shown {
        open_remapped(at, len);
    }
}

fn unmapping(at: usize, len: usize, ranges_published: bool) {
    forget_guard_writable(at, len);
    crate::shadow::forget_physical_views(at as u64, len as u64);
    note_our_write(at, len);
    crate::recomp_mem::invalidate_synced(at as u64, len as u64);
    crate::texback::remapped(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    forget_views(first, last);
    forget_opened_views(first, last);
    if !ranges_published && len != 0 {
        add_changing_range(first, last);
    }
    if port_guard() {
        let g = title_memory_changed_shared(at, len);
        let mut blocks: Vec<usize> = PROTECTED.set_in(first, last).collect();
        blocks.extend(g.protected.range(first..last));
        blocks.sort_unstable();
        blocks.dedup();
        if !blocks.is_empty() {
            let _claims = Claims::wait_for(&blocks);
            for block in blocks {
                g.protected.remove(block);
                g.clean.remove(block);
                PUBLISHED.clear(block);
                PROTECTED.clear(block);
            }
        }
        return;
    }
    let g = title_memory_changed(at, len);
    let blocks: Vec<usize> = g.protected.range(first..last).collect();
    for block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
    }
}

/// The end of the range the intercepted VirtualFree is about to release.
pub fn title_memory_release_end(at: usize, len: usize) -> usize {
    let end = if len == 0 { allocation_end(at, at) } else { at.saturating_add(len) };
    forget_guard_writable(at, end.saturating_sub(at));
    end
}

/// Complete metadata invalidation after a successful VirtualFree.
pub fn title_memory_release_done(at: usize, end: usize) {
    if end <= at {
        return;
    }
    forget_guard_writable(at, end - at);
    crate::shadow::forget_physical_views(at as u64, (end - at) as u64);
    crate::shadow::discard_released(at as u64, end as u64);
    let first = at / BLOCK;
    let last = end.div_ceil(BLOCK);
    forget_opened_views(first, last);
    let mut journal = journal_mut();
    for shard in 0..SHARDS {
        if shards_of(first, last) & (1u64 << shard) == 0 {
            continue;
        }
        journal.update_shard(shard, |part| {
            for (page, _) in part.written.extract_if(first..last, |_, _| true) {
                part.parts.remove(&page);
            }
        });
    }
}

fn forget_opened_views(first: usize, last: usize) {
    if RESTING.any(first, last) || SHORT_GUARDS.any(first, last) {
        let g = guards_shared();
        let mut opened = g.opened.lock().unwrap_or_else(|e| e.into_inner());
        for block in RESTING.set_in(first, last).chain(SHORT_GUARDS.set_in(first, last)) {
            opened.remove(&block);
            RESTING.clear(block);
            SHORT_GUARDS.clear(block);
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
    }
    for block in BESIDE.set_in(first, last) {
        BESIDE.clear(block);
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    forget_guard_writable(at, len);
    if len != 0 {
        note_our_write(at, len);
        crate::recomp_mem::invalidate_synced(at as u64, len as u64);
    } else {
        watch_reservation_freed(at);
        note_global_our_write();
    }
    gpu_only_freed(at, len);
    crate::shadow::gpu_readonly_freed(at, len);
    // Title memory in place there (`crate::inplace`): let go first, so the
    // heap on its pages does not refuse the call. (Asked of Windows only
    // with something in place.)
    crate::inplace::title_memory_released(at, || if len != 0 { at.saturating_add(len) } else { allocation_end(at, at) });
    if len != 0 {
        forget_views(at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    } else if VIEWS.any(at / BLOCK, at / BLOCK + 1) {
        forget_views(at / BLOCK, allocation_end(at, at).div_ceil(BLOCK).max(at / BLOCK + 1));
    }
    let first = at / BLOCK;
    if port_guard() {
        let g = guards_shared();
        if len != 0 {
            guards_settled(&g, first, at.saturating_add(len).div_ceil(BLOCK));
        }
        let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next()];
        let Some(noted) = noted.into_iter().flatten().min() else {
            return;
        };
        let end = if len != 0 {
            at.saturating_add(len).div_ceil(BLOCK)
        } else {
            allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
        };
        if noted >= end {
            return;
        }
        if len == 0 {
            guards_settled(&g, first, end);
        }
        let absent: Vec<usize> = g.absent.range(first..end).collect();
        for block in absent {
            g.absent.remove(block);
            if g.held.remove(block) {
                PUBLISHED.clear(block);
            }
        }
        let foreign: Vec<usize> = g.foreign.range(first..end).collect();
        for block in foreign {
            g.foreign.remove(block);
        }
        open_range_shared(&g, at, end * BLOCK);
        return;
    }
    {
        let g = guards_shared();
        if len != 0 {
            guards_settled(&g, first, at.saturating_add(len).div_ceil(BLOCK));
        }
        let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next()];
        let Some(noted) = noted.into_iter().flatten().min() else {
            return;
        };
        let end = if len != 0 {
            at.saturating_add(len).div_ceil(BLOCK)
        } else {
            allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
        };
        if noted >= end {
            return;
        }
    }
    let g = guards();
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).collect();
    for block in foreign {
        g.foreign.remove(block);
    }
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&g, at, end * BLOCK);
}

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// What is known of `[first, last)` as view memory ([`VIEWS`]) is forgotten.
fn forget_views(first: usize, last: usize) {
    if !VIEWS.any(first, last) {
        return;
    }
    let set: Vec<usize> = VIEWS.set_in(first, last).collect();
    for block in set {
        VIEWS.clear(block);
    }
}

/// Shared-lock version of [`title_memory_changed`] for renderer port #6:
/// clears atomic block bitsets under `guards_shared()` (claiming any aliased
/// blocks before clearing `g.aliased`) so streaming remaps never take
/// `GUARDS` exclusively.
fn title_memory_changed_shared(at: usize, len: usize) -> std::sync::RwLockReadGuard<'static, Guards> {
    crate::descriptor::host::remapped(at, len);
    crate::inplace::views_gone(at, len);
    crate::inplace::title_memory_freeing(at, len);
    let g = guards_shared();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    guards_settled(&g, range.start, range.end);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).collect();
    for block in foreign {
        g.foreign.remove(block);
    }
    let aliased: Vec<usize> = g.aliased.range(range).collect();
    if !aliased.is_empty() {
        let _claims = Claims::wait_for(&aliased);
        for block in aliased {
            g.aliased.remove(block);
        }
    }
    g
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
fn title_memory_changed(at: usize, len: usize) -> GuardsAlone {
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    crate::descriptor::host::remapped(at, len);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone(at, len);
    // And nothing stays in place over it.
    crate::inplace::title_memory_freeing(at, len);
    let g = guards();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).collect();
    for block in foreign {
        g.foreign.remove(block);
    }
    let aliased: Vec<usize> = g.aliased.range(range).collect();
    for block in aliased {
        g.aliased.remove(block);
    }
    g
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{
        EXCEPTION_ACCESS_VIOLATION, NTSTATUS, STATUS_GUARD_PAGE_VIOLATION,
    };
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        let mut fault = crate::timeline::span("a fault looked at");
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A page the runtime's table shows and nothing maps yet
        // (`crate::soft`): mapped now, and the access made again.
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && r.ExceptionInformation[0] <= WRITE
            && crate::soft::fault(r.ExceptionInformation[1], r.ExceptionInformation[0] == WRITE, r.ExceptionAddress as usize)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => {
                    // A guard page of title memory fails the copy as the kernel's read would: the
                    // fault cleared its guard flag, so it is set again (or counted, if it cannot be).
                    if r.ExceptionCode == STATUS_GUARD_PAGE_VIOLATION {
                        rearm_guard((r.NumberParameters >= 2).then(|| r.ExceptionInformation[1]));
                    }
                    fail(exit)
                }
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        fault.args(at as u64, r.ExceptionAddress as u64);
        let block = at / BLOCK;
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        let mut ours_seen = false;
        for _ in 0..3 {
            ours_seen |= PROTECTED.any(block, block + 1);
            if !PROTECTED.any(block, block + 1) && writable(at) {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            let (opened, _waited) = open_faulted(at);
            #[cfg(feature = "diagnostics")]
            let waited = _waited;
            if opened != 0 {
                // Renderer port #2's fallback says who wrote a block of the heap.
                crate::port_descriptors::faulted(at, r.ExceptionAddress as usize);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = began.elapsed().saturating_sub(waited).as_nanos() as u64;
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // A block of ours each time opened by another between this look and
        // its claim, and guarded again before the next look (many threads
        // writing a page that askings guard again at once): the store made
        // again faults anew if the block is read-only again, and is looked at
        // then. (Before, the third such round was taken for an access
        // violation of the title's own: the test
        // `no_write_through_the_pool_is_lost_between_askers` crashed in some
        // runs of 40, as it was before any change to the askings.)
        if ours_seen && ours.is_none() {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// Sets the guard flag again on the page holding `at` (the address the fault
/// reported, if it did), with the protection the page has now: the fault
/// cleared the flag. False, and counted by [`not_rearmed`], if the address is
/// not known, the page is not committed any more, or its protection cannot be
/// set.
fn rearm_guard(at: Option<usize>) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, VirtualProtect, VirtualQuery,
    };
    let done = at.is_some_and(|at| {
        let page = at / KERNEL_PAGE * KERNEL_PAGE;
        forget_guard_writable(page, KERNEL_PAGE);
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let mut old = 0;
        // SAFETY: valid out pointers of the right size; the protection change is of one page, and
        // only if that page is committed.
        unsafe {
            VirtualQuery(page as *const _, &mut info, size_of_val(&info)) != 0
                && info.State == MEM_COMMIT
                && VirtualProtect(page as *const _, KERNEL_PAGE, info.Protect | PAGE_GUARD, &mut old) != 0
        }
    });
    if !done {
        not_rearmed(at);
    }
    done
}

/// Guard pages that a copy stopped at and that could not be guarded again.
static NOT_REARMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Counts a guard page that could not be guarded again; the first is said
/// (the title may then not grow its stack, or catch that guard, at the page).
fn not_rearmed(at: Option<usize>) {
    if NOT_REARMED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
        tracing::warn!(
            at = format_args!("{:#x}", at.unwrap_or(0)),
            "guard not re-armed: a copy of title memory took a guard page and it could not be set again (0: no address)"
        );
    }
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

/// The places of a guard being set (and of an opening) that a test has
/// something done at ([`IN_FLIGHT_IN_TEST`]).
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    /// A run of blocks was found to be guarded: nothing claimed or noted yet.
    Found,
    /// The run is noted in [`PROTECTED`], not read-only yet.
    Noted,
    /// The run is read-only, not noted so in [`Guards::protected`] yet.
    ReadOnly,
    /// A block was found not there (and what kind of hole it is), and that is
    /// not noted yet.
    Absent,
    /// As `Found`, of another view's block ([`protect_alias_was`]).
    AliasFound,
    /// As `Noted`, of another view's block.
    AliasNoted,
    /// As `ReadOnly`, of another view's block.
    AliasReadOnly,
    /// Blocks being opened are not noted read-only any more, and are still.
    Opening,
    /// [`kernel_writing`] noted its range, and looked at no guard yet.
    WriteNoted,
    /// [`views_mapped`] looked what is guarded, and has claimed none of it.
    ViewsFound,
}

#[cfg(test)]
thread_local! {
    /// Called at each [`Step`] of what this thread guards and opens (itself
    /// not called again by what it does).
    #[allow(clippy::type_complexity)]
    static IN_FLIGHT_IN_TEST: std::cell::RefCell<Option<Box<dyn FnMut(Step)>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn in_flight(step: Step) {
    let hook = IN_FLIGHT_IN_TEST.take();
    if let Some(mut hook) = hook {
        hook(step);
        IN_FLIGHT_IN_TEST.set(Some(hook));
    }
}

/// What a test holds while it uses what the whole process shares here and
/// beside: the guards (their tables, their handler, the protections they
/// set), the journal and the submission's one standing asking, the views of
/// title memory (`crate::inplace`), the runtime's table (`crate::soft`) and
/// changes of mapping. Such tests run one at a time ([`one_test_at_a_time`]).
///
/// Run side by side they told each other's blocks as written (a block a
/// test had just guarded and found clean was told written at its next
/// asking), ended each other's standing asking, and one test's loop waited
/// for a guard or a read in place another test's work kept away. The test
/// switches of this thread (`REST_IN_TEST` and the others) are as they are
/// by default while this is taken and again when it is let go, whether the
/// test passed or not.
#[cfg(test)]
pub(crate) struct OneTest(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

#[cfg(test)]
impl OneTest {
    fn switches_off() {
        REST_IN_TEST.set(std::time::Duration::ZERO);
        HOT_IN_TEST.set(0);
        PORT_GUARD_IN_TEST.set(false);
        SOFT_QUICK_OFF_IN_TEST.set(false);
        SOFT_FREE_OFF_IN_TEST.set(false);
        SOFT_QUIET_OFF_IN_TEST.set(false);
        PORT_JOURNAL_IN_TEST.set(false);
        crate::titlewrite::ON_IN_TEST.set(false);
        IN_FLIGHT_IN_TEST.set(None);
    }
}

#[cfg(test)]
impl Drop for OneTest {
    fn drop(&mut self) {
        // (Before the lock is let go: the field is dropped after this.)
        OneTest::switches_off();
    }
}

/// Waits for the other tests of shared guard state to be done ([`OneTest`]).
/// Taken first thing in each such test, in any module, and held to its end;
/// never twice by one thread.
#[cfg(test)]
pub(crate) fn one_test_at_a_time() -> OneTest {
    static ONE: Mutex<()> = Mutex::new(());
    // (A test that failed holding it let it go: the next goes on.)
    let one = OneTest(ONE.lock().unwrap_or_else(|e| e.into_inner()));
    OneTest::switches_off();
    one
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod watch_tests;
