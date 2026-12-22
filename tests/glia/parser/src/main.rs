//! Single-request qualification probe. The host supplies a mode byte and
//! little-endian u32 length. Report metrics only after cleanup and reuse.
use glia_frontend::{parse_file, parse_phrase, parse_prelude, SOURCE_BYTES, TOKEN_BUDGET};
use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

mod analysis;
mod effects;
mod retention;
mod types;

#[global_allocator]
static HEAP: Meter = Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static FAIL_NEXT: AtomicBool = AtomicBool::new(false);
static PEAK: AtomicUsize = AtomicUsize::new(0);

struct Meter;

// SAFETY: Return null on injected failure. Otherwise forward pointers and layouts unchanged. Counters never allocate.
// GlobalAlloc's default realloc allocates before freeing the previous buffer,
// so the peak includes both buffers even for potentially in-place growth.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if FAIL_NEXT.swap(false, Relaxed) {
            return std::ptr::null_mut();
        }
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

fn main() {
    let mut input = std::io::stdin().lock();
    let mut header = [0; 5];
    input.read_exact(&mut header).unwrap();
    let len = u32::from_le_bytes(header[1..].try_into().unwrap()) as usize;
    assert!(len <= SOURCE_BYTES + 1);
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes).unwrap();
    let src = std::str::from_utf8(&bytes).unwrap();
    let before = LIVE.load(Relaxed);
    let mut work = 0;
    let mut measurement = None;
    let mut source = None;
    let mut retention = None;
    let result = match header[0] {
        mode @ (b'A'..=b'E' | b'H'..=b'J') => {
            measurement = Some(effects::measure(src, mode));
            Ok(())
        }
        mode @ (b'R' | b'S' | b'K' | b'L' | b'X' | b'Y') => {
            source = Some(analysis::run(src, mode));
            Ok(())
        }
        mode @ (b'M' | b'N' | b'V' | b'W') => {
            retention = Some(retention::run(src, mode));
            Ok(())
        }
        b'G' => {
            work = effects::run(src).unwrap();
            Ok(())
        }
        b'T' => {
            work = types::run(src);
            Ok(())
        }
        b'F' => parse_file(src).map(drop),
        b'P' => parse_phrase(src).map(drop),
        b'O' => parse_prelude(src).map(drop),
        _ => panic!("unknown entry"),
    };
    let error = result.err().map(|e| (e.kind, e.span));
    assert_eq!(LIVE.load(Relaxed), before);
    let peak = PEAK.load(Relaxed);
    #[cfg(target_arch = "wasm32")]
    let pages = std::arch::wasm32::memory_size::<0>();
    #[cfg(not(target_arch = "wasm32"))]
    let pages = 0;
    drop(bytes);

    parse_file("let main () = ()").unwrap();
    parse_phrase("f (-1)").unwrap();
    parse_prelude("operation f : unit -> unit !{}").unwrap();

    if let Some((sample, retained)) = measurement {
        let verdict = sample.outcome();
        println!(
            "{sample},retained={retained} {SOURCE_BYTES} {TOKEN_BUDGET} {pages} {peak} {verdict}"
        );
        return;
    }
    if let Some(sample) = retention {
        println!(
            "{sample} {SOURCE_BYTES} {TOKEN_BUDGET} {pages} {peak} {}",
            sample.verdict
        );
        return;
    }
    if let Some(sample) = source {
        print!(
            "work={},stages={},stage_bytes={}",
            sample.work,
            sample.stages,
            sample.stages * std::mem::size_of::<glia_frontend::analysis::Application>()
        );
        if let Some(s) = sample.stats {
            print!(
                ",planning={},planning_types={},planning_rows={},attempts={},fallbacks={},guard_work={},fallback_work={}",
                s.planning, s.planning_types, s.planning_rows, s.guard_attempts, s.guard_fallbacks,
                s.guard_work, s.fallback_work
            );
        }
        println!(
            " {SOURCE_BYTES} {TOKEN_BUDGET} {pages} {peak} {}",
            sample.verdict
        );
        return;
    }
    if work != 0 {
        print!("work={work} ");
    }
    print!("{SOURCE_BYTES} {TOKEN_BUDGET} {pages} {peak} ");
    match error {
        None => println!("ok"),
        Some((kind, span)) => println!("{kind:?} {span:?}"),
    }
}
