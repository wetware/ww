use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    pub(super) static REQUESTED: Cell<usize> = const { Cell::new(0) };
    // Signed byte delta for trials that start and end with no live buffers.
    pub(super) static PEAK: Cell<isize> = const { Cell::new(0) };
    pub(super) static DELTA: Cell<isize> = const { Cell::new(0) };
    pub(super) static TRIAL: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

#[global_allocator]
static ALLOCATOR: Faults = Faults;

struct Faults;

// SAFETY: The counter uses constant-initialized, non-allocating thread-local
// storage. Only the selected request fails. System owns all live allocations.
unsafe impl GlobalAlloc for Faults {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let refuse = TRIAL.with(|trial| {
            let Some((count, fail)) = trial.get() else {
                return false;
            };
            REQUESTED.set(REQUESTED.get().saturating_add(layout.size()));
            trial.set(Some((count + 1, fail)));
            count + 1 == fail
        });
        if refuse {
            std::ptr::null_mut()
        } else {
            let ptr = System.alloc(layout);
            if !ptr.is_null() && TRIAL.get().is_some() {
                DELTA.set(DELTA.get().wrapping_add(layout.size() as isize));
                PEAK.set(PEAK.get().max(DELTA.get()));
            }
            ptr
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if TRIAL.get().is_some() {
            DELTA.set(DELTA.get().wrapping_sub(layout.size() as isize));
        }
        System.dealloc(ptr, layout);
    }
}
