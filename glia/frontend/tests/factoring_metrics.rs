//! Native graph measurements. Parse each source separately from the graph.
#[path = "fixtures/families.rs"]
mod families;
use families::{run, Family, Family::*};
use glia_frontend::types::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static BYTES: Cell<Option<(usize, usize)>> = const { Cell::new(None) };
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

fn measure(family: Family, reference: bool) -> Result<usize, Error> {
    let mut work = family.budget();
    let mut level = 0;
    BYTES.set(Some((0, 0)));
    let mut graph = if reference {
        Graph::reference()
    } else {
        Graph::default()
    };
    let mut tx = graph.begin(&mut work)?;
    let result = run(&mut tx, family, &mut level);
    let stats = tx.scheme_stats();
    let rows = tx.row_count();
    let equations = tx.constraints().len();
    let verdict = tx.commit();
    let (retained, peak) = BYTES.take().unwrap();
    println!("{family:?} reference={reference} level={level} rows={rows} eq={equations} work={} peak={peak} retained={retained} {verdict:?} {stats:?}", family.budget()-work);
    assert_eq!(verdict, result);
    let (expected_level, expected_rows, expected_eq) = match family {
        Residual => (13, MAX_ROWS, 49094),
        Purity => (6, MAX_ROWS, 24593),
        Neutral => (15, MAX_ROWS, 0),
        Input => (3, MAX_ROWS, 0),
        Pins => (15, MAX_ROWS, 32752),
        Unary(n) => (n, n + 5, 0),
        Private(n) if !reference => (n, 3, 1),
        Private(12) => (12, 8193, 8191),
        Private(_) => (15, MAX_ROWS, 49151),
    };
    assert_eq!(
        (level, rows, equations),
        (expected_level, expected_rows, expected_eq)
    );
    if expected_rows == MAX_ROWS {
        assert_eq!(verdict, Err(Error::RowLimit));
        assert!(graph.constraints().is_empty());
    } else {
        verdict?;
        assert_eq!(graph.constraints().len(), equations);
    }
    let skips = if !reference && matches!(family, Private(_)) {
        2
    } else {
        0
    };
    assert_eq!(
        (stats.removed_rows, stats.removed_equalities),
        (skips, skips)
    );
    Ok(peak)
}

#[test]
fn lincoln_expansion_limits_are_not_language_rejections() -> Result<(), Error> {
    for (family, src, len) in [
        (Residual, include_str!("fixtures/residual15.glia"), 867),
        (Purity, include_str!("fixtures/pin348.glia"), 348),
        (Neutral, include_str!("fixtures/neutral364.glia"), 364),
        (Input, include_str!("fixtures/input392.glia"), 392),
        (Pins, include_str!("fixtures/pinned492.glia"), 492),
    ] {
        assert_eq!(src.len(), len);
        glia_frontend::parse_file(src).unwrap();
        for reference in [true, false] {
            measure(family, reference)?;
        }
    }
    for n in [256, 512, 1024] {
        let mut src = String::new();
        for i in 0..n {
            src.push_str(&format!("let tok{i} x = x + {i} "));
        }
        src.push_str("let main () = perform IO::write_i32 (tok1 41)");
        glia_frontend::parse_file(&src).unwrap();
        for reference in [true, false] {
            measure(Unary(n), reference)?;
        }
    }
    Ok(())
}

#[test]
fn private_growth_stays_bounded_across_doubling() -> Result<(), Error> {
    measure(Private(12), true)?;
    measure(Private(24), true)?;
    let short = measure(Private(12), false)?;
    let deep = measure(Private(24), false)?;
    // Doubling nesting multiplies logical pin copies by over 4096.
    // Include all correspondence and allocator growth in the comparison.
    assert!(deep <= 4 * short);
    Ok(())
}
