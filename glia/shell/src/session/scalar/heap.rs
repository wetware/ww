//! Each named integer owns one root. Reservation precedes evaluation.
//! Dropping a reservation or a published root releases exactly that slot.
#[cfg(target_arch = "wasm32")]
mod storage {
    #[link(wasm_import_module = "glia-private")]
    unsafe extern "C" {
        fn reserve() -> u64;
        fn put(dest: u64, bits: i32) -> i32;
        fn alias(dest: u64, src: u64) -> i32;
        fn read(src: u64) -> i64;
        fn release(root: u64) -> i32;
    }

    pub(crate) struct Root(u64);

    // SAFETY: the statically linked library accepts scalar arguments only.
    // It checks bounds and generation before every access. Zero is invalid.
    impl Root {
        pub(crate) fn reserve() -> Option<Self> {
            let token = unsafe { reserve() };
            (token != 0).then(|| Self(token))
        }

        pub(crate) fn initialize(&mut self, n: i32, source: Option<&Self>) -> bool {
            unsafe {
                match source {
                    Some(src) => alias(self.0, src.0) == 1,
                    None => put(self.0, n) == 1,
                }
            }
        }

        pub(crate) fn read(&self) -> Option<i32> {
            u32::try_from(unsafe { read(self.0) })
                .ok()
                .map(|n| n as i32)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let released = unsafe { release(self.0) };
            debug_assert_eq!(released, 1);
        }
    }
}

// Native protocol tests have no component instance. Use the same ownership
// contract for the immediate payload. The library itself runs under Wasmtime.
#[cfg(not(target_arch = "wasm32"))]
mod storage {
    #[cfg(test)]
    use std::cell::Cell;

    #[cfg(test)]
    thread_local! {
        static LIVE: Cell<usize> = const { Cell::new(0) };
    }

    pub(crate) struct Root(Option<i32>);

    impl Root {
        pub(crate) fn reserve() -> Option<Self> {
            #[cfg(test)]
            LIVE.with(|live| live.set(live.get() + 1));
            Some(Self(None))
        }

        pub(crate) fn initialize(&mut self, n: i32, source: Option<&Self>) -> bool {
            if self.0.is_some() {
                return false;
            }
            self.0 = source.map_or(Some(n), Self::read);
            self.0.is_some()
        }

        pub(crate) fn read(&self) -> Option<i32> {
            self.0
        }

        #[cfg(test)]
        pub(crate) fn live_count() -> usize {
            LIVE.with(Cell::get)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            #[cfg(test)]
            LIVE.with(|live| live.set(live.get() - 1));
        }
    }
}

pub(super) use storage::Root;
