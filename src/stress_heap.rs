//! Optional whole-process accounting for the developer stress binaries.
//! Never allocate, lock, log or unwind inside the allocator hooks.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[derive(Default)]
struct Counters {
    live: AtomicUsize,
    peak: AtomicUsize,
}

impl Counters {
    fn resize(&self, old: usize, new: usize) {
        if new > old {
            let extra = new - old;
            let current = self.live.fetch_add(extra, Relaxed).wrapping_add(extra);
            self.peak.fetch_max(current, Relaxed);
        } else if new < old {
            self.live.fetch_sub(old - new, Relaxed);
        }
    }
}

#[global_allocator]
static HEAP: Counters = Counters {
    live: AtomicUsize::new(0),
    peak: AtomicUsize::new(0),
};

// SAFETY: System owns every allocation. Each call forwards the original
// pointer and layout unchanged. Counters never touch the allocated storage.
// Failed reallocations leave the original allocation live.
unsafe impl GlobalAlloc for Counters {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            self.resize(0, layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            self.resize(0, layout.size());
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let next = unsafe { System.realloc(ptr, layout, size) };
        if !next.is_null() {
            self.resize(layout.size(), size);
        }
        next
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        self.resize(layout.size(), 0);
        unsafe { System.dealloc(ptr, layout) };
    }
}

pub(crate) fn snapshot() -> (usize, usize) {
    let live = HEAP.live.load(Relaxed);
    // An allocator thread may be between its live increment and peak update.
    (live, HEAP.peak.fetch_max(live, Relaxed).max(live))
}

#[test]
fn counters_track_live_requested_bytes_separately_from_peak() {
    let c = Counters::default();
    c.resize(0, 400);
    c.resize(0, 100);
    c.resize(100, 300);
    c.resize(400, 20);
    assert_eq!(c.live.load(Relaxed), 320);
    c.resize(20, 0);
    c.resize(300, 0);
    assert_eq!(c.live.load(Relaxed), 0);
    assert_eq!(c.peak.load(Relaxed), 700);
}
