//! Separate measurement image only. Sample before formatting the report.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[global_allocator]
static HEAP: Meter = Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static INPUT: AtomicUsize = AtomicUsize::new(0);
static CHECKED: AtomicUsize = AtomicUsize::new(0);
static CHECK_WORK: AtomicUsize = AtomicUsize::new(0);

struct Meter;

// SAFETY: Delegate unchanged layouts to System. Counting never allocates.
// Default realloc includes overlapping old and new buffer requests.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            PEAK.fetch_max(
                LIVE.fetch_add(layout.size(), Relaxed) + layout.size(),
                Relaxed,
            );
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
}

pub fn snapshot() -> (usize, usize) {
    (std::arch::wasm32::memory_size::<0>(), LIVE.load(Relaxed))
}
pub fn input() {
    INPUT.store(LIVE.load(Relaxed), Relaxed);
}
pub fn checked(work: u32) {
    CHECKED.store(LIVE.load(Relaxed), Relaxed);
    CHECK_WORK.store((super::profile::WORK - work) as usize, Relaxed);
}
pub fn report((pages0, live0): (usize, usize), output: usize, work: u32) -> Vec<u8> {
    let (pages, live) = snapshot();
    let input = INPUT.load(Relaxed);
    let checked = CHECKED.load(Relaxed);
    let peak = PEAK.load(Relaxed);
    let check = CHECK_WORK.load(Relaxed);
    let total = (super::profile::WORK - work) as usize;
    let lower = total - check;
    format!("meter,{pages0},{pages},{live0},{input},{checked},{output},{peak},{live},{check},{lower},{total}\n")
        .into_bytes()
}
