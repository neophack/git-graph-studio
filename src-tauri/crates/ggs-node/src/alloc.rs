//! `ggs-node`'s global allocator: size-class free lists in front of the system heap.
//!
//! Loading a multi-megabyte bundle is millions of small, short-lived allocations — every
//! token, AST node, scope binding and bytecode buffer is its own `Box` or `Vec` — and on
//! Windows each one was a `HeapAlloc`/`HeapFree` round trip: a third of the parse and
//! compile time of Claude Code's 3 MB bundle (the 2026-09-27 activation profile). Pure Rust,
//! like the rest of the sidecar (plan §3.1): no C allocator is linked.
//!
//! Blocks up to [`MAX_SMALL`] bytes (alignment up to 16) are served from 16-byte size
//! classes carved out of large chunks; anything bigger, or more aligned, goes straight to
//! the system heap. The JS thread — the one that does all the heavy work — keeps its own
//! lock-free lists ([`enable_thread_cache`]); every other thread shares one spin-lock
//!-guarded pool, so a short-lived helper thread leaves nothing stranded behind when it
//! exits. A
//! block may be freed on a different thread than it was allocated on: every small block of
//! a class is interchangeable, so it simply joins the freeing side's list. Chunks are never
//! handed back to the system — the lists keep the peak for reuse, the usual trade of a
//! size-class allocator.
//!
//! Only the `ggs-node` binary installs it (`src/bin/ggs_node.rs`); the app does not.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, UnsafeCell};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// The bytes of the large (system-heap) blocks currently live. The JS engine's collector
/// paces itself by its own boxes alone, and a box is small while what it holds is not: a
/// string, an ArrayBuffer's bytes, a parsed tree all live out here, uncounted. The run
/// loop reads this to collect when out-of-heap memory grows (see `node_runtime`'s
/// `collect_on_external_pressure`). Only maintained where this allocator is installed.
static LARGE_LIVE: AtomicUsize = AtomicUsize::new(0);

/// The live bytes of large blocks (0 where `GgsAlloc` is not the global allocator).
pub fn large_live_bytes() -> usize {
    LARGE_LIVE.load(Ordering::Relaxed)
}

/// The largest size served from the size classes.
pub const MAX_SMALL: usize = 512;
/// The size-class step, and the alignment every small block carries.
const STEP: usize = 16;
const CLASSES: usize = MAX_SMALL / STEP;
/// One refill from the system heap: large enough that refills are rare, small enough that
/// the tail a thread leaves in its last chunk does not matter.
const CHUNK: usize = 256 * 1024;
/// Maximum number of free blocks a thread-local pool keeps per size class before flushing
/// a batch back to [`SHARED`]. Large enough that normal JS-thread parse/compile bursts
/// stay 100% lock-free in L1/L2 cache with zero spinlock traffic, while still capping
/// cross-thread producer/consumer accumulation (e.g. I/O threads allocating and the JS
/// thread freeing) so memory cannot grow unboundedly.
const LOCAL_CLASS_CAP: usize = 4096;
/// Number of blocks transferred per batch between a thread-local pool and [`SHARED`].
const TRANSFER_BATCH: usize = 512;

/// Total number of `CHUNK` allocations requested from `System` (for diagnostics & tests).
static SYSTEM_CHUNKS: AtomicUsize = AtomicUsize::new(0);

/// Number of `CHUNK`s allocated from `System` so far.
#[cfg(test)]
pub fn system_chunk_count() -> usize {
    SYSTEM_CHUNKS.load(Ordering::Relaxed)
}

/// A set of size-class free lists plus the chunk currently being carved.
struct Pool {
    free: [*mut u8; CLASSES],
    free_len: [usize; CLASSES],
    bump: *mut u8,
    end: *mut u8,
}

impl Pool {
    const fn new() -> Self {
        Self {
            free: [ptr::null_mut(); CLASSES],
            free_len: [0; CLASSES],
            bump: ptr::null_mut(),
            end: ptr::null_mut(),
        }
    }

    /// Carve one block of `class` from the current bump chunk, requesting a new chunk
    /// from `System` when the current chunk does not have enough room left.
    #[cold]
    #[inline(never)]
    unsafe fn carve(&mut self, class: usize) -> *mut u8 {
        let size = (class + 1) * STEP;
        if (self.end as usize) - (self.bump as usize) < size {
            // Recycle any remaining tail of the old chunk into smaller size classes so
            // it is not stranded.
            unsafe { self.retire_bump_tail() };
            // SAFETY: CHUNK is non-zero and STEP a power of two.
            let chunk = unsafe { System.alloc(Layout::from_size_align_unchecked(CHUNK, STEP)) };
            if chunk.is_null() {
                return chunk;
            }
            SYSTEM_CHUNKS.fetch_add(1, Ordering::Relaxed);
            self.bump = chunk;
            // SAFETY: `chunk` spans CHUNK bytes.
            self.end = unsafe { chunk.add(CHUNK) };
        }
        let block = self.bump;
        // SAFETY: checked above that `size` bytes remain before `end`.
        self.bump = unsafe { block.add(size) };
        block
    }

    /// Slice any remaining bytes in `bump..end` into blocks pushed onto `self.free`.
    unsafe fn retire_bump_tail(&mut self) {
        let mut rem = (self.end as usize).saturating_sub(self.bump as usize);
        if rem < STEP {
            self.bump = ptr::null_mut();
            self.end = ptr::null_mut();
            return;
        }
        for class in (0..CLASSES).rev() {
            let size = (class + 1) * STEP;
            while rem >= size {
                let block = self.bump;
                self.bump = unsafe { block.add(size) };
                rem -= size;
                unsafe { self.give_raw(class, block) };
            }
        }
        self.bump = ptr::null_mut();
        self.end = ptr::null_mut();
    }

    /// Pop up to `max` blocks of `class` as an intrusive singly-linked segment
    /// `(head, tail, count)`. Returns `(null, null, 0)` when the list is empty.
    #[cold]
    #[inline(never)]
    unsafe fn pop_batch(&mut self, class: usize, max: usize) -> (*mut u8, *mut u8, usize) {
        let head = self.free[class];
        if head.is_null() || max == 0 {
            return (ptr::null_mut(), ptr::null_mut(), 0);
        }
        let mut tail = head;
        let mut count = 1usize;
        while count < max {
            let next = unsafe { *(tail as *mut *mut u8) };
            if next.is_null() {
                break;
            }
            tail = next;
            count += 1;
        }
        let rest = unsafe { *(tail as *mut *mut u8) };
        unsafe { *(tail as *mut *mut u8) = ptr::null_mut() };
        self.free[class] = rest;
        self.free_len[class] = self.free_len[class].saturating_sub(count);
        (head, tail, count)
    }

    /// Splice a non-empty singly-linked segment `(head..=tail)` of `count` blocks onto
    /// the front of `self.free[class]` in O(1).
    unsafe fn push_batch(&mut self, class: usize, head: *mut u8, tail: *mut u8, count: usize) {
        if head.is_null() || count == 0 {
            return;
        }
        unsafe { *(tail as *mut *mut u8) = self.free[class] };
        self.free[class] = head;
        self.free_len[class] = self.free_len[class].saturating_add(count);
    }

    /// A block of `class`, from its free list or carved from the current chunk.
    ///
    /// # Safety
    /// The pool's lists must only hold blocks of their own class (the allocator's
    /// invariant: only [`Pool::give_raw`] / [`Pool::push_batch`] pushes, with the class
    /// the block was served as).
    unsafe fn take_shared(&mut self, class: usize) -> *mut u8 {
        let head = self.free[class];
        if !head.is_null() {
            // SAFETY: a free block's first word is the next link, written by `give_raw`.
            self.free[class] = unsafe { *(head as *mut *mut u8) };
            self.free_len[class] = self.free_len[class].saturating_sub(1);
            return head;
        }
        unsafe { self.carve(class) }
    }

    /// Slow path for `take_local`: refill a batch from [`SHARED`] before carving.
    #[cold]
    #[inline(never)]
    unsafe fn refill_local(&mut self, class: usize) -> *mut u8 {
        let (batch_head, batch_tail, count) =
            with_shared(|shared| unsafe { shared.pop_batch(class, TRANSFER_BATCH) });
        if count > 0 {
            let next = unsafe { *(batch_head as *mut *mut u8) };
            if count > 1 {
                unsafe { self.push_batch(class, next, batch_tail, count - 1) };
            }
            return batch_head;
        }
        unsafe { self.carve(class) }
    }

    /// A block of `class` from a thread-local pool: fast lock-free pop, falling back to
    /// refilling a batch from [`SHARED`] before carving a new chunk from `System`.
    #[inline(always)]
    unsafe fn take_local(&mut self, class: usize) -> *mut u8 {
        let head = self.free[class];
        if !head.is_null() {
            // SAFETY: a free block's first word is the next link.
            self.free[class] = unsafe { *(head as *mut *mut u8) };
            self.free_len[class] = self.free_len[class].saturating_sub(1);
            return head;
        }
        unsafe { self.refill_local(class) }
    }

    /// Return a block of `class` to this pool's list without flushing.
    ///
    /// # Safety
    /// `block` must be a live block of `class` served by this allocator.
    #[inline(always)]
    unsafe fn give_raw(&mut self, class: usize, block: *mut u8) {
        // SAFETY: every block is at least STEP (16) bytes and 16-aligned: room for a link.
        unsafe { *(block as *mut *mut u8) = self.free[class] };
        self.free[class] = block;
        self.free_len[class] = self.free_len[class].saturating_add(1);
    }

    /// Slow path for `give_local`: flush a batch back to [`SHARED`].
    #[cold]
    #[inline(never)]
    unsafe fn flush_local(&mut self, class: usize) {
        let (head, tail, count) = unsafe { self.pop_batch(class, TRANSFER_BATCH) };
        if count > 0 {
            with_shared(|shared| unsafe { shared.push_batch(class, head, tail, count) });
        }
    }

    /// Return a block of `class` to a thread-local pool, flushing a batch back to
    /// [`SHARED`] when the local list exceeds [`LOCAL_CLASS_CAP`].
    #[inline(always)]
    unsafe fn give_local(&mut self, class: usize, block: *mut u8) {
        unsafe { self.give_raw(class, block) };
        if self.free_len[class] >= LOCAL_CLASS_CAP {
            unsafe { self.flush_local(class) };
        }
    }

    /// Drain all cached blocks and any unused bump-chunk tail into [`SHARED`].
    unsafe fn drain_to_shared(&mut self) {
        unsafe { self.retire_bump_tail() };
        let mut batches = [(ptr::null_mut::<u8>(), ptr::null_mut::<u8>(), 0usize); CLASSES];
        let mut any = false;
        for (class, slot) in batches.iter_mut().enumerate() {
            if !self.free[class].is_null() {
                *slot = unsafe { self.pop_batch(class, usize::MAX) };
                any = true;
            }
        }
        if any {
            with_shared(|shared| {
                for (class, &(head, tail, count)) in batches.iter().enumerate() {
                    if count > 0 {
                        unsafe { shared.push_batch(class, head, tail, count) };
                    }
                }
            });
        }
    }
}

/// The JS thread's own pool, and whether this thread uses it.
struct ThreadCache {
    enabled: Cell<bool>,
    pool: UnsafeCell<Pool>,
}

thread_local! {
    // Const-initialized and without drop glue: access never allocates, never registers a
    // destructor, and never fails — safe to reach from inside the global allocator.
    static CACHE: ThreadCache = const {
        ThreadCache { enabled: Cell::new(false), pool: UnsafeCell::new(Pool::new()) }
    };
}

/// The pool every thread without its own cache shares, behind a spin lock. The lock must
/// never be a `std::sync` lock: std 1.98's pthread `Mutex` lazily Box-allocates its OS
/// mutex on first lock (`sys::sync::once_box::OnceBox`), and that allocation re-enters
/// this allocator, whose shared path takes exactly that still-uninitialized lock — the
/// two call each other until the stack is gone (the release-profile sidecar died at its
/// first small allocation, 2026-09-28). A spin lock allocates nothing and reaches nothing
/// outside this module.
struct SharedPool {
    locked: AtomicBool,
    pool: UnsafeCell<Pool>,
}

// SAFETY: the raw pointers are plain addresses of heap blocks, only touched behind the
// spin lock (the `Sync` impl is what makes the static shareable across threads).
unsafe impl Sync for SharedPool {}

static SHARED: SharedPool = SharedPool {
    locked: AtomicBool::new(false),
    pool: UnsafeCell::new(Pool::new()),
};

/// Serve this thread's small allocations from a lock-free thread-local pool from now on —
/// the JS thread calls it before it builds its context. Blocks the thread frees afterwards
/// join its own lists (flushing excess batches back to the shared pool so cross-thread
/// traffic never leaks).
pub fn enable_thread_cache() {
    CACHE.with(|cache| cache.enabled.set(true));
}

/// Disable this thread's local cache and return all of its cached blocks and remaining
/// bump-chunk space to the shared pool. Worker threads MUST call this before exiting so
/// their pools are not permanently stranded.
pub fn disable_and_drain_thread_cache() {
    let _ = CACHE.try_with(|cache| {
        if cache.enabled.replace(false) {
            // SAFETY: this thread exclusively owns `cache.pool`, and `enabled` is already
            // false so no re-entrant allocation can touch `cache.pool`.
            unsafe { (&mut *cache.pool.get()).drain_to_shared() };
        }
    });
}

/// The size class of a small layout, or `None` for the system heap.
#[inline]
fn class_of(layout: &Layout) -> Option<usize> {
    if layout.size() <= MAX_SMALL && layout.align() <= STEP {
        // A zero-sized request still gets a real, distinct block (class 0).
        Some(layout.size().saturating_sub(1) / STEP)
    } else {
        None
    }
}

/// The layout a request goes out to `System` under. The system allocator's own adapter
/// asserts a nonzero size on every call and aborts the process on the violation (rustc
/// 1.99 turned the GlobalAlloc contract into a hard check — a zero-sized, over-aligned
/// round trip died exactly there on the Linux CI, in this module's own churn test).
/// The pool path serves zero sizes as real blocks; the forwarded path serves them as
/// one byte, and the caller's zero layout is normalized the same way on `dealloc`, so
/// every block leaves the system heap under the layout it entered with.
#[inline]
fn system_layout(layout: Layout) -> Layout {
    if layout.size() == 0 {
        // SAFETY: size 1 is nonzero; the alignment is the caller's own.
        unsafe { Layout::from_size_align_unchecked(1, layout.align()) }
    } else {
        layout
    }
}

/// Run `f` on the shared pool under its spin lock.
#[inline]
fn with_shared<R>(f: impl FnOnce(&mut Pool) -> R) -> R {
    // The pool work itself never allocates, so the spin lock is held across no re-entrant
    // path; waiting threads only burn `spin_loop` until the holder's pointer arithmetic is
    // done (pool operations are a linked-list pop/push and a bump-pointer carve).
    while SHARED
        .locked
        .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        std::hint::spin_loop();
    }
    // SAFETY: the spin lock above is the one writer gate on the shared pool.
    let result = f(unsafe { &mut *SHARED.pool.get() });
    SHARED.locked.store(false, Ordering::Release);
    result
}

#[inline]
unsafe fn alloc_small(class: usize) -> *mut u8 {
    let local = CACHE.try_with(|cache| {
        if cache.enabled.get() {
            // SAFETY: this thread exclusively owns `cache.pool` and `take_local` never
            // re-enters `GgsAlloc`.
            Some(unsafe { (&mut *cache.pool.get()).take_local(class) })
        } else {
            None
        }
    });
    if let Ok(Some(block)) = local {
        return block;
    }
    with_shared(|pool| unsafe { pool.take_shared(class) })
}

#[inline]
unsafe fn dealloc_small(class: usize, block: *mut u8) {
    let handled = CACHE.try_with(|cache| {
        if cache.enabled.get() {
            // SAFETY: this thread exclusively owns `cache.pool` and `give_local` never
            // re-enters `GgsAlloc`.
            unsafe { (&mut *cache.pool.get()).give_local(class, block) };
            true
        } else {
            false
        }
    });
    if matches!(handled, Ok(true)) {
        return;
    }
    with_shared(|pool| unsafe { pool.give_raw(class, block) });
}

/// The allocator `ggs-node` installs as `#[global_allocator]`.
pub struct GgsAlloc;

// SAFETY: small blocks come from STEP-aligned chunks in STEP-sized steps, so every block
// honours any alignment up to STEP and is at least as large as its class; everything else
// is the system allocator's. A block is only ever returned to a list of its own class
// (`class_of` is a pure function of the layout the caller must pass back unchanged).
unsafe impl GlobalAlloc for GgsAlloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match class_of(&layout) {
            // SAFETY: the pool invariant (see `Pool::take_shared` / `Pool::take_local`).
            Some(class) => unsafe { alloc_small(class) },
            None => {
                // SAFETY: forwarded with a nonzero size (see `system_layout`).
                let block = unsafe { System.alloc(system_layout(layout)) };
                if !block.is_null() {
                    LARGE_LIVE.fetch_add(layout.size(), Ordering::Relaxed);
                }
                block
            }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        match class_of(&layout) {
            // SAFETY: the caller hands back a block this allocator served for `layout`.
            Some(class) => unsafe { dealloc_small(class, block) },
            None => {
                LARGE_LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
                // SAFETY: forwarded with the size it was served under.
                unsafe { System.dealloc(block, system_layout(layout)) }
            }
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        match class_of(&layout) {
            Some(_) => {
                // SAFETY: as `alloc`; the block spans at least `layout.size()` bytes.
                let block = unsafe { self.alloc(layout) };
                if !block.is_null() {
                    unsafe { ptr::write_bytes(block, 0, layout.size()) };
                }
                block
            }
            None => {
                // SAFETY: forwarded with a nonzero size (see `system_layout`).
                let block = unsafe { System.alloc_zeroed(system_layout(layout)) };
                if !block.is_null() {
                    LARGE_LIVE.fetch_add(layout.size(), Ordering::Relaxed);
                }
                block
            }
        }
    }

    #[inline]
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller guarantees `new_size` fits the layout's alignment rules.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        match (class_of(&layout), class_of(&new_layout)) {
            // Same class: the block already has the room.
            (Some(old), Some(new)) if old == new => block,
            // Both large: the system heap can often grow in place.
            (None, None) => {
                // SAFETY: forwarded with nonzero sizes (see `system_layout`); the
                // copied span is the caller's, not the substituted byte.
                let new_size = if new_size == 0 { 1 } else { new_size };
                let moved = unsafe { System.realloc(block, system_layout(layout), new_size) };
                if !moved.is_null() {
                    LARGE_LIVE.fetch_add(new_size, Ordering::Relaxed);
                    LARGE_LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
                }
                moved
            }
            _ => {
                // SAFETY: a fresh block for the new layout, the overlap copied, the old
                // block returned under its own layout.
                unsafe {
                    let moved = self.alloc(new_layout);
                    if !moved.is_null() {
                        ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size));
                        self.dealloc(block, layout);
                    }
                    moved
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The allocator's own source must reach for no `std` lock or lazy initializer: the
    /// binary installs this module as the global allocator, and std 1.98's `Mutex` (and
    /// friends) Box-allocate their OS state on first use through the global allocator —
    /// a lock here re-entered the allocator and the two spun into a stack overflow
    /// (2026-09-28; the shared pool now guards itself with a bare `AtomicBool`). The
    /// allocator's unit tests below cannot catch this — they run under the test harness's
    /// own allocator — so the invariant is pinned at the source level.
    #[test]
    fn the_allocator_takes_no_std_locks() {
        // The patterns are concatenated so this test's own source never contains them,
        // and matched on word boundaries (`std::sync::atomic` stays legal — atomics
        // allocate nothing).
        let forbidden = [
            concat!("Mu", "tex"),
            concat!("Rw", "Lock"),
            concat!("Once", "Lock"),
            concat!("Lazy", "Lock"),
            concat!("Once", "Box"),
            concat!("once_", "box"),
            concat!("Cond", "var"),
            concat!("mp", "sc"),
        ];
        let source = include_str!("alloc.rs");
        let code = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let standalone = |at: usize, pattern: &str| -> bool {
            let before = code[..at].chars().next_back();
            let after = code[at + pattern.len()..].chars().next();
            let word = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
            !word(before) && !word(after)
        };
        for pattern in forbidden {
            let hits = code
                .match_indices(pattern)
                .filter(|(at, _)| standalone(*at, pattern))
                .count();
            assert!(
                hits == 0,
                "alloc.rs must not use {pattern}: a global allocator may not take a \
                 std lock or lazy initializer (std's lazy OS-mutex init allocates \
                 through the global allocator and re-enters this module)"
            );
        }
    }

    /// Allocate, fill, verify and free a spread of layouts through one allocator value,
    /// on a cached thread and on a shared-pool thread, with blocks crossing between them.
    fn churn(alloc: &GgsAlloc, rounds: usize, seed: u64) -> Vec<(usize, usize, usize)> {
        let mut state = seed;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut live: Vec<(usize, usize, usize)> = Vec::new();
        for round in 0..rounds {
            let size = (next() % 1200) as usize;
            let align = [1usize, 2, 4, 8, 16, 32][(next() % 6) as usize];
            let layout = Layout::from_size_align(size, align).unwrap();
            // SAFETY: a valid layout; the block is written only within its size.
            let block = unsafe { alloc.alloc(layout) };
            assert!(!block.is_null());
            assert_eq!(block as usize % align, 0, "alignment {align} honoured");
            let fill = (round % 251) as u8;
            unsafe { ptr::write_bytes(block, fill, size) };
            live.push((block as usize, size, align | (fill as usize) << 8));
            if next() % 3 == 0 && !live.is_empty() {
                let at = (next() as usize) % live.len();
                let (block, size, tag) = live.swap_remove(at);
                let (align, fill) = (tag & 0xff, (tag >> 8) as u8);
                for offset in 0..size {
                    // SAFETY: the block is live and `size` bytes long.
                    assert_eq!(unsafe { *(block as *const u8).add(offset) }, fill);
                }
                let layout = Layout::from_size_align(size, align).unwrap();
                // SAFETY: returned with the layout it was served for.
                unsafe { alloc.dealloc(block as *mut u8, layout) };
            }
        }
        live
    }

    fn free_all(alloc: &GgsAlloc, live: Vec<(usize, usize, usize)>) {
        for (block, size, tag) in live {
            let (align, fill) = (tag & 0xff, (tag >> 8) as u8);
            for offset in 0..size {
                // SAFETY: the block is live and `size` bytes long.
                assert_eq!(
                    unsafe { *(block as *const u8).add(offset) },
                    fill,
                    "no block was overwritten"
                );
            }
            let layout = Layout::from_size_align(size, align).unwrap();
            // SAFETY: returned with the layout it was served for.
            unsafe { alloc.dealloc(block as *mut u8, layout) };
        }
    }

    #[test]
    fn blocks_keep_their_contents_across_cached_and_shared_threads() {
        let alloc = GgsAlloc;
        // A cached thread allocates; its survivors are freed on a shared-pool thread,
        // and that thread's survivors come back to be freed on another cached thread.
        let from_cached = std::thread::spawn(move || {
            enable_thread_cache();
            churn(&GgsAlloc, 20_000, 0x9e37_79b9_7f4a_7c15)
        })
        .join()
        .unwrap();
        let from_shared = std::thread::spawn(move || {
            free_all(&GgsAlloc, from_cached);
            churn(&GgsAlloc, 20_000, 0x2545_f491_4f6c_dd1d)
        })
        .join()
        .unwrap();
        std::thread::spawn(move || {
            enable_thread_cache();
            free_all(&GgsAlloc, from_shared);
            let again = churn(&GgsAlloc, 5_000, 7);
            free_all(&GgsAlloc, again);
        })
        .join()
        .unwrap();
        let _ = alloc;
    }

    #[test]
    fn realloc_moves_between_classes_and_the_system_heap() {
        let alloc = GgsAlloc;
        let layout = Layout::from_size_align(8, 8).unwrap();
        // SAFETY: each step hands back the block with the layout it currently has.
        unsafe {
            let mut block = alloc.alloc(layout);
            for (i, byte) in b"ggs-node".iter().enumerate() {
                *block.add(i) = *byte;
            }
            let mut size = 8;
            for new_size in [12, 40, 500, 513, 4096, 100, 16, 3] {
                block = alloc.realloc(block, Layout::from_size_align(size, 8).unwrap(), new_size);
                assert!(!block.is_null());
                let kept = size.min(new_size).min(8);
                assert_eq!(
                    std::slice::from_raw_parts(block, kept),
                    &b"ggs-node"[..kept]
                );
                size = new_size;
            }
            alloc.dealloc(block, Layout::from_size_align(size, 8).unwrap());
        }
    }

    #[test]
    fn zeroed_blocks_are_zero_even_when_recycled() {
        let alloc = GgsAlloc;
        let layout = Layout::from_size_align(64, 16).unwrap();
        // SAFETY: blocks are written within their size and freed with their layout.
        unsafe {
            let dirty = alloc.alloc(layout);
            ptr::write_bytes(dirty, 0xAB, 64);
            alloc.dealloc(dirty, layout);
            let clean = alloc.alloc_zeroed(layout);
            assert!(std::slice::from_raw_parts(clean, 64)
                .iter()
                .all(|&b| b == 0));
            alloc.dealloc(clean, layout);
        }
    }

    /// A zero-sized, over-aligned request round-trips. `churn`'s random layouts hit
    /// this only by seed; rustc 1.99's hard `assert_unchecked` on the system
    /// allocator's nonzero-size contract made every miss abort the process — the
    /// pinned, deterministic shape of that regression.
    #[test]
    fn a_zero_sized_over_aligned_request_serves_and_frees() {
        let alloc = GgsAlloc;
        let layout = Layout::from_size_align(0, 32).unwrap();
        // SAFETY: the block is served for and freed under the same layout.
        unsafe {
            let block = alloc.alloc(layout);
            assert!(!block.is_null(), "the request is served");
            assert_eq!(block as usize % 32, 0, "the alignment is honoured");
            alloc.dealloc(block, layout);
            let zeroed = alloc.alloc_zeroed(layout);
            assert!(!zeroed.is_null());
            alloc.dealloc(zeroed, layout);
        }
    }

    #[test]
    fn cross_thread_alloc_free_recycles_without_unbounded_chunk_growth() {
        let layout = Layout::from_size_align(128, 16).unwrap();
        // Warm up once so baseline reflects initial chunk(s).
        let before = system_chunk_count();

        // Direction 1: shared-pool thread allocates, cached thread frees (I/O -> JS).
        for _ in 0..80 {
            let batch: Vec<usize> = std::thread::spawn(move || {
                (0..512)
                    .map(|_| unsafe { GgsAlloc.alloc(layout) } as usize)
                    .collect()
            })
            .join()
            .unwrap();
            std::thread::spawn(move || {
                enable_thread_cache();
                for addr in batch {
                    unsafe { GgsAlloc.dealloc(addr as *mut u8, layout) };
                }
                disable_and_drain_thread_cache();
            })
            .join()
            .unwrap();
        }

        // Direction 2: cached thread allocates, shared-pool thread frees (JS -> I/O).
        for _ in 0..80 {
            let batch: Vec<usize> = std::thread::spawn(move || {
                enable_thread_cache();
                let out: Vec<usize> = (0..512)
                    .map(|_| unsafe { GgsAlloc.alloc(layout) } as usize)
                    .collect();
                disable_and_drain_thread_cache();
                out
            })
            .join()
            .unwrap();
            std::thread::spawn(move || {
                for addr in batch {
                    unsafe { GgsAlloc.dealloc(addr as *mut u8, layout) };
                }
            })
            .join()
            .unwrap();
        }

        let after = system_chunk_count();
        // 80 * 512 * 128 B = 5 MiB per direction (10 MiB total, >40 chunks without recycling).
        // With bounded local caches + shared pool recycling + drain on exit, chunk growth stays tiny.
        let added = after.saturating_sub(before);
        assert!(
            added <= 8,
            "cross-thread alloc/free leaked chunks: added {added} chunks (before={before}, after={after})"
        );
    }
}
