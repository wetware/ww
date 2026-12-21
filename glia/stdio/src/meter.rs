//! Separate measurement image only. Sample before formatting the report.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

#[global_allocator]
static HEAP: Meter = Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
struct Meter;

// A successful compiler Cell consumes one input and sends one artifact.
// Include waiting for EOF and final completion. Exclude stderr telemetry.
static READ_US: AtomicU64 = AtomicU64::new(0);
static WRITE_US: AtomicU64 = AtomicU64::new(0);

pub(super) fn record_input(start: std::time::Instant) {
    READ_US.store(start.elapsed().as_micros() as u64, Relaxed);
}
pub(super) fn record_output(start: std::time::Instant) {
    WRITE_US.store(start.elapsed().as_micros() as u64, Relaxed);
}
pub fn transfers() -> (u64, u64) {
    (READ_US.load(Relaxed), WRITE_US.load(Relaxed))
}

// SAFETY: Delegate unchanged layouts to System. Counting never allocates.
// Default realloc includes overlapping old and new buffer requests.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            TOTAL.fetch_add(layout.size() as u64, Relaxed);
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

pub fn totals() -> (usize, u64) {
    (PEAK.load(Relaxed), TOTAL.load(Relaxed))
}

// The frontend incorporates the same counters into its phase report.
pub fn report(role: &str) -> Vec<u8> {
    let (pages, _) = snapshot();
    let (peak, allocated) = totals();
    let (read, write) = transfers();
    format!("heap,{role},{pages},{peak},{allocated},{read},{write}\n").into_bytes()
}
