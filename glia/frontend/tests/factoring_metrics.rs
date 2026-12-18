//! Native graph measurements. Parse each source separately from the graph.
#[path = "fixtures/families.rs"]
mod families;
#[path = "fixtures/measure.rs"]
mod measure;
use families::{Family, Family::*};
use glia_frontend::types::*;
use measure::Sample;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

const MODES: [u8; 8] = *b"ABCDEHIJ";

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

#[derive(Default)]
struct Counts {
    direct: u64,
    logical: u64,
    obligations: u64,
    logical_pins: u64,
    calls: u64,
    failed_call: u32,
}

// Independent arithmetic over fixture fan-out. Count only complete calls.
// A failing instantiate can leave partial physical rows before rollback.
// In these fixtures all direct joins in a layer follow its calls.
fn occurrences(family: Family, level: usize, mut uses: u32, failed: bool) -> Counts {
    let mut total = Counts::default();
    let (mut previous, mut obligations, mut pins, mut nested) = (0, 0, 0, 0);
    for i in 0..=level {
        let (calls, joins) = match (family, i) {
            (Residual, 0) => (0, 2),
            (Purity, 0) => (0, 4),
            (Input, 0) => (0, 2),
            (Input, 4) => (0, 1),
            (Input, _) => (32, 32),
            (Unary(n), _) if i < n => (0, 1),
            (Unary(_), _) | (Neutral, 15) | (Pins, 17) => (1, 2),
            (Mixed(_) | Capture(_) | Late(_) | Fixed(_) | Pinned(_) | Nested(_), _) => {
                (0, u64::from(i < level))
            }
            (_, 0) => (0, 0),
            (Purity, _) => (5, 0),
            (Residual | Private(_), _) => (2, 0),
            (Neutral | Pins, _) => (2, 2),
        };
        let completed = uses.min(calls);
        uses -= completed;
        let interrupted = i == level && failed;
        assert_eq!(completed < calls, interrupted);
        let local = if interrupted { 0 } else { joins };
        if interrupted {
            total.failed_call = completed + 1;
        }
        let count = u64::from(completed);
        // Each staged call binds both latent rows. The unary pin follows
        // all calls. A partial instantiation contributes no logical copies.
        let local_pins = u64::from(
            !interrupted
                && (matches!((family, i), (Purity | Private(_), 0) | (Pins, 1..=16))
                    || (matches!(family, Pinned(_)) && i < level)),
        );
        let equations = match (family, i) {
            (Residual, 0) => 2,
            (Residual | Purity, 1..) => 2 * count,
            _ => local_pins,
        };
        previous = local + count * previous;
        obligations = equations + count * obligations;
        pins = local_pins + count * pins;
        nested = count * (1 + nested);
        total.logical += previous;
        total.direct += local;
        total.obligations += obligations;
        total.logical_pins += pins;
        total.calls += nested;
    }
    assert_eq!(uses, 0);
    total
}

fn measure(family: Family, mode: u8) -> Result<usize, Error> {
    let identities = mode >= b'C';
    let covering = matches!(mode, b'H'..=b'J');
    let projecting = covering || mode == b'E';
    let factoring = projecting || matches!(mode, b'B' | b'D');
    let summarized = projecting && family == Residual;
    let covered = covering && family == Purity;
    let endpoints = matches!(mode, b'I' | b'J') && family == Pins;
    BYTES.set(Some((0, 0)));
    let mut graph = measure::graph(mode);
    let sample = Sample::run(&mut graph, family, mode);
    let (retained, peak) = BYTES.take().unwrap();
    let Sample {
        depth,
        rows,
        equations,
        stats,
        ref verdict,
        ..
    } = sample;
    let Counts {
        direct,
        logical,
        obligations,
        logical_pins,
        calls,
        failed_call,
    } = occurrences(family, depth, stats.uses, verdict.is_err());
    println!(
        "matrix {family:?} {} {sample} direct={direct},logical={logical},obligations={obligations},logical_pins={logical_pins},calls={calls},failed_call={failed_call},peak={peak},retained={retained} {}",
        mode as char, sample.outcome()
    );
    assert_eq!(stats.guard_attempts > 0, mode == b'J');
    assert!(stats.guard_fallbacks <= stats.guard_attempts);
    assert_eq!(stats.guard_work > 0, stats.guard_attempts > 0);
    assert!(stats.guard_declined_work <= stats.guard_work);
    assert_eq!(stats.guard_declined_work > 0, stats.guard_fallbacks > 0);
    assert_eq!(stats.fallback_work > 0, stats.guard_fallbacks > 0);
    if mode == b'J' {
        let expected = match family {
            Unary(n) => Some((n + 1, 0)),
            Fixed(n) => Some((n, 0)),
            Mixed(n) => Some((n, n.div_ceil(8))),
            Capture(n) | Late(n) | Pinned(n) => Some((n, n)),
            Nested(n) => Some((2 * n, n)),
            _ => None,
        };
        if let Some((attempts, fallbacks)) = expected {
            assert_eq!(stats.guard_attempts as usize, attempts);
            assert_eq!(stats.guard_fallbacks as usize, fallbacks);
            if fallbacks == 0 {
                assert_eq!(stats.older_work, 0);
            } else if matches!(family, Pinned(_)) {
                // Equality rejects before scanning any mutations.
                assert_eq!(stats.guard_declined_work, stats.guard_fallbacks);
            } else {
                // The unsafe merge follows a benign one.
                assert!(stats.guard_declined_work > stats.guard_fallbacks);
            }
        }
    }
    // A/C must bypass classification. B/D must classify without even
    // attempting projection, including when a candidate would decline.
    if family == Residual {
        assert_eq!(stats.classification > 0, factoring);
    }
    if !projecting {
        assert_eq!(
            (stats.summary_work, stats.summary_replay, stats.summaries),
            (0, 0, 0)
        );
    }
    // A–E must never attempt prefix recognition or retain its proofs.
    if covering {
        assert_eq!(stats.prefix_attempts, stats.summary_fallbacks);
    } else {
        assert_eq!(
            (
                stats.prefix_attempts,
                stats.prefix_fallbacks,
                stats.prefix_plans,
                stats.prefix_work,
                stats.prefix_declined_work,
                stats.prefix_bytes
            ),
            (0, 0, 0, 0, 0, 0)
        );
    }
    assert_eq!(
        stats.prefix_attempts,
        stats.prefix_plans + stats.prefix_fallbacks
    );
    assert_eq!(stats.prefix_attempts > 0, stats.prefix_work > 0);
    assert!(stats.prefix_declined_work <= stats.prefix_work);
    assert_eq!(stats.prefix_declined_work > 0, stats.prefix_fallbacks > 0);
    // Only I and J attempt endpoint recognition, and only after prefix fallback.
    assert_eq!(
        stats.endpoint_attempts,
        if matches!(mode, b'I' | b'J') {
            stats.prefix_fallbacks
        } else {
            0
        }
    );
    assert_eq!(
        stats.endpoint_attempts,
        stats.endpoint_plans + stats.endpoint_fallbacks
    );
    assert_eq!(stats.endpoint_attempts > 0, stats.endpoint_work > 0);
    assert!(stats.endpoint_declined_work <= stats.endpoint_work);
    assert_eq!(
        stats.endpoint_declined_work > 0,
        stats.endpoint_fallbacks > 0
    );
    assert_eq!(stats.endpoint_plans > 0, endpoints);
    assert_eq!(stats.endpoint_bytes > 0, endpoints);
    assert_eq!(stats.endpoint_replay > 0, endpoints);
    assert_eq!(
        stats.endpoint_work > stats.endpoint_declined_work,
        endpoints
    );
    let verdict = sample.verdict;
    let folded = u64::from(stats.empty_left + stats.empty_right + stats.identical);
    if matches!(family, Mixed(_) | Capture(_) | Nested(_)) {
        assert_eq!(folded, direct);
        let unions = if matches!(family, Mixed(_)) {
            depth.div_ceil(8)
        } else {
            depth
        };
        assert_eq!(stats.physical_unions as usize, unions);
    } else if identities
        && matches!(
            family,
            Neutral | Unary(_) | Input | Fixed(_) | Pinned(_) | Late(_)
        )
    {
        assert_eq!(folded, direct);
        assert_eq!(stats.physical_unions, 0);
    } else if identities && family == Pins {
        assert_eq!(folded * 2, direct);
    } else {
        assert_eq!(folded, 0);
        if summarized || covered {
            assert_eq!(stats.summaries > 0, summarized);
            assert!(logical > u64::from(stats.physical_unions));
            assert!(obligations > equations as u64);
        } else if verdict.is_ok() {
            assert_eq!(logical, u64::from(stats.physical_unions));
        } else {
            assert!(logical <= u64::from(stats.physical_unions));
        }
    }
    if !summarized && !covered && !endpoints {
        let skips = if factoring && matches!(family, Private(_)) {
            2
        } else {
            0
        };
        assert_eq!(
            (
                stats.removed_rows,
                stats.removed_equalities,
                stats.omitted_unknowns
            ),
            (skips, skips, skips)
        );
        if skips == 0 && verdict.is_ok() {
            assert_eq!(obligations, equations as u64);
        }
    }
    if verdict.is_ok() {
        assert_eq!(graph.constraints().len(), equations);
        assert_eq!(
            graph.joins().len() as u64,
            if identities { direct } else { 0 }
        );
    }
    match family {
        Pins if endpoints => {
            verdict?;
            assert_eq!((depth, stats.uses, stats.endpoint_plans), (17, 33, 15));
            assert_eq!(
                (logical, obligations, logical_pins, calls),
                (393_180, 196_589, 196_589, 393_179)
            );
            // Each wrapper contributes one pin. All calls except the two
            // to the unpinned identity replay one pin on a fresh union.
            assert_eq!(equations, 16 + stats.uses as usize - 2);
            assert_eq!(stats.physical_unions as usize, equations + 1); // main joins output
            assert_eq!((stats.removed_rows, stats.removed_equalities), (58, 58));
        }
        Purity if covered => {
            verdict?;
            assert_eq!((depth, rows, equations), (6, 2_771, 1_516));
            assert_eq!(
                (stats.removed_rows, stats.removed_equalities),
                (3_960, 2_175)
            );
            assert_eq!(
                (logical, obligations, logical_pins, calls),
                (78_124, 68_341, 19_531, 24_405)
            );
            // The sixth plan is stored even though this fixture never replays it.
            assert_eq!((stats.prefix_plans, stats.prefix_bytes), (6, 10_224));
            assert!(stats.prefix_work > 0 && stats.replay_work > 0);
        }
        Residual if summarized => {
            verdict?;
            assert_eq!(depth, 15);
        }
        Mixed(n) | Capture(n) | Late(n) | Fixed(n) | Pinned(n) | Nested(n) => {
            verdict?;
            assert_eq!(depth, n);
        }
        Unary(_) | Private(12) => verdict?,
        Private(_) if factoring => verdict?,
        Neutral | Input if identities => verdict?,
        _ => {
            assert_eq!(verdict, Err(Error::RowLimit));
            assert_eq!(rows, MAX_ROWS);
            if family == Purity {
                assert_eq!((depth, failed_call, equations), (6, 2, 24_593));
            }
            if family == Pins && identities {
                assert_eq!((depth, failed_call, equations), (16, 1, 65_519));
                if mode == b'H' {
                    assert!(stats.prefix_fallbacks > 0);
                    assert_eq!(stats.prefix_declined_work, stats.prefix_work);
                }
            }
        }
    }
    if factoring && matches!(family, Private(_)) {
        assert_eq!((equations, stats.unknowns), (1, 1));
    }
    Ok(peak)
}

#[test]
fn default_plans_independent_definitions_locally_and_scans_unsafe_merges() -> Result<(), Error> {
    // Bypass the measurement selector. Unary includes main. Capture alternates
    // an older variable winning and losing a merge with a fresh arrow.
    for family in [Unary(256), Capture(2)] {
        let mut graph = Graph::default();
        let mut work = family.budget();
        let mut tx = graph.begin(&mut work)?;
        families::run(&mut tx, family, &mut 0, true)?;
        let stats = tx.scheme_stats();
        tx.commit()?;
        if let Unary(n) = family {
            assert_eq!(stats.guard_attempts as usize, n + 1);
            assert_eq!(stats.guard_fallbacks, 0);
            assert_eq!(stats.older_work, 0);
            assert_eq!(stats.planning_rows, 1); // Only main allocates a row.
        } else {
            assert_eq!((stats.guard_attempts, stats.guard_fallbacks), (2, 2));
            assert_eq!(stats.guard_declined_work, stats.guard_work);
            assert!(stats.older_work > 0);
            assert!(stats.fallback_work >= stats.older_work);
        }
    }
    Ok(())
}

#[test]
fn default_completes_the_492_byte_graph_through_main() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = Pins.budget();
    let mut depth = 0;
    let mut tx = graph.begin(&mut work)?;
    families::run(&mut tx, Pins, &mut depth, true)?;
    let plans = tx.scheme_stats().endpoint_plans;
    let rows = tx.row_count();
    tx.commit()?;
    assert_eq!((depth, plans), (17, 15));
    assert_eq!((rows, graph.constraints().len()), (66, 47));
    Ok(())
}

#[test]
fn default_covers_all_six_wrappers_of_the_348_byte_graph() -> Result<(), Error> {
    let mut graph = Graph::default();
    let mut work = Purity.budget();
    let mut depth = 0;
    let mut tx = graph.begin(&mut work)?;
    families::run(&mut tx, Purity, &mut depth, true)?;
    let stats = tx.scheme_stats();
    tx.commit()?;
    assert_eq!((depth, stats.prefix_plans), (6, 6));
    assert_eq!(graph.constraints().len(), 1_516);
    Ok(())
}

#[test]
fn default_projects_the_867_byte_chain_at_every_freeze() -> Result<(), Error> {
    // Exercise the constructor directly, independent of the mode selector.
    let mut graph = Graph::default();
    let mut work = Residual.budget();
    let mut depth = 0;
    let mut tx = graph.begin(&mut work)?;
    families::run(&mut tx, Residual, &mut depth, true)?;
    let stats = tx.scheme_stats();
    tx.commit()?;
    assert_eq!(depth, 15);
    assert_eq!(stats.summaries as usize, depth + 1);
    assert_eq!(stats.summary_fallbacks, 0);
    assert!(stats.summary_replay > 0);
    assert!((0..graph.constraints().len()).any(|i| graph.derivation(i).is_some()));
    Ok(())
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
        for mode in MODES {
            measure(family, mode)?;
        }
    }
    for n in [256, 512, 1024] {
        let mut src = String::new();
        for i in 0..n {
            src.push_str(&format!("let tok{i} x = x + {i} "));
        }
        src.push_str("let main () = perform IO::write_i32 (tok1 41)");
        glia_frontend::parse_file(&src).unwrap();
        for mode in MODES {
            measure(Unary(n), mode)?;
        }
    }
    Ok(())
}

#[test]
fn compare_capture_planning() -> Result<(), Error> {
    for family in [
        Mixed(256),
        Mixed(512),
        Mixed(1024),
        Capture(256),
        Capture(512),
        Late(256),
        Fixed(512),
        Pinned(256),
        Nested(256),
    ] {
        measure(family, b'I')?;
        measure(family, b'J')?;
    }
    Ok(())
}

#[test]
fn private_growth_stays_bounded_across_doubling() -> Result<(), Error> {
    for mode in MODES {
        let short = measure(Private(12), mode)?;
        let deep = measure(Private(24), mode)?;
        if matches!(mode, b'B' | b'D' | b'E' | b'H'..=b'J') {
            // Doubling nesting multiplies logical pin copies by over 4096.
            // Include all correspondence and allocator growth in the comparison.
            assert!(deep <= 4 * short);
        }
    }
    Ok(())
}

// Compare smaller chains on which every policy reaches a decision. Probe
// the last wrapper directly, even where the command never calls it.
#[test]
fn reduced_chains_keep_their_exact_latent_sets() -> Result<(), Error> {
    for family in [Neutral, Input, Pins] {
        for mode in MODES {
            let mut graph = measure::graph(mode);
            let mut work = family.budget();
            let mut tx = measure::begin(&mut graph, &mut work, mode)?;
            let binding = families::unary(&mut tx, 3, family, &mut 0, mode >= b'C')?;
            let instance = tx.instantiate(binding, 20..21)?;
            let ty = instance.ty;
            let Shape::Arrow { latent, .. } = tx.resolve(ty)?.1 else {
                panic!("expected arrow")
            };
            tx.commit()?;
            for input in [false, true] {
                let mut tx = measure::begin(&mut graph, &mut work, mode)?;
                let expected = tx.concrete(input.then_some(("input", None)), 21..22)?;
                tx.equal(latent, expected, 22..23)?;
                if input == (family == Input) {
                    tx.probe()?;
                } else {
                    let Err(Error::Conflict(proof)) = tx.probe() else {
                        panic!("missing conflict")
                    };
                    assert_eq!(proof.label.name(), "input");
                    assert_eq!(proof.required.span, if input { 21..22 } else { 2..3 });
                    assert_eq!(proof.primary.span, 22..23);
                    if family == Pins {
                        let pin = proof.pin().expect("lost explicit restriction");
                        assert_eq!(pin.origin.span, 4..5);
                        assert!(!pin.multiple);
                        let replay = pin.replay.as_ref().unwrap();
                        assert_eq!(replay.instance, instance.id);
                        assert_eq!(replay.usage.span, 20..21);
                        assert_eq!(replay.original, pin.origin);
                        assert_eq!((replay.binding, replay.declaration), (binding, binding));
                        assert_eq!(proof.absence[0].replay, pin.replay);
                    } else {
                        assert_eq!(proof.pin(), None);
                        assert_eq!(proof.absence[0].replay, None);
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn covering_keeps_ordered_occurrences_and_late_pins() -> Result<(), Error> {
    families::check_prefix().map(|_| ())
}

#[test]
fn endpoint_paths_and_persistent_pin() -> Result<(), Error> {
    families::check_endpoint().map(|_| ())
}
