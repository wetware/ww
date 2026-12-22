use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    pub(super) static BYTES: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
}

#[global_allocator]
static ALLOCATOR: Requests = Requests;

struct Requests;

// SAFETY: Delegate allocation and deallocation to System. The thread-local
// counter never allocates. The default realloc counts both live buffers.
unsafe impl GlobalAlloc for Requests {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            if let Some((live, peak)) = BYTES.get() {
                let live = live + layout.size();
                BYTES.set(Some((live, peak.max(live))));
            }
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if let Some((live, peak)) = BYTES.get() {
            BYTES.set(Some((live - layout.size(), peak)));
        }
        System.dealloc(ptr, layout);
    }
}
