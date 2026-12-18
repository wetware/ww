use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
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
            trial.set(Some((count + 1, fail)));
            count + 1 == fail
        });
        if refuse {
            std::ptr::null_mut()
        } else {
            System.alloc(layout)
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
    }
}
