use std::io::Write;

#[cfg(feature = "allocator-metrics")]
mod allocation;

mod bindings {
    wit_bindgen::generate!({
        path: "../../../std/system/wit",
        world: "sync-command",
        generate_all,
    });
}

struct Qualification;

impl bindings::exports::wasi::cli::run::Guest for Qualification {
    async fn run() -> Result<(), ()> {
        let mut args = std::env::args().skip(1);
        let rows = args.next().unwrap().parse().unwrap();
        let retain = args.next().unwrap() == "1";
        let stop: usize = args.next().unwrap().parse().unwrap();
        let mut phase = 0;
        super::exercise(rows, retain, |_, result| {
            if phase == stop {
                let pages = core::arch::wasm32::memory_size::<0>() as u64;
                #[cfg(feature = "allocator-metrics")]
                let (live, peak) = allocation::sample();
                #[cfg(not(feature = "allocator-metrics"))]
                let (live, peak) = (0, 0);
                let mut output = std::io::stdout().lock();
                for value in [result, pages, live, peak] {
                    output.write_all(&value.to_le_bytes()).unwrap();
                }
                output.flush().unwrap();
                // End each prefix at a direct WASI exit. This supplies exact
                // terminal fuel evidence and excludes later Rust destructors.
                std::process::exit(0);
            }
            phase += 1;
        });
        Err(())
    }
}

bindings::export!(Qualification with_types_in bindings);
