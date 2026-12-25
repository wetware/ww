//! Opt-in parser qualification. Each row runs in a fresh ordinary Cell.
#[path = "../glia/frontend/tests/fixtures/arithmetic_cases.rs"]
mod arithmetic_cases;
#[path = "../glia/frontend/tests/fixtures/collections_cases.rs"]
mod collection_cases;
#[path = "../glia/frontend/tests/fixtures/operation_cases.rs"]
mod operation_cases;
#[path = "../glia/frontend/tests/fixtures/ordinary_cases.rs"]
mod ordinary_cases;
#[path = "../glia/frontend/tests/fixtures/pair_cases.rs"]
mod pair_cases;
#[path = "../glia/frontend/tests/fixtures/projection_cases.rs"]
mod projection_cases;
#[path = "../glia/frontend/tests/fixtures/purity_cases.rs"]
mod purity_cases;
#[path = "glia/retention_cases.rs"]
mod retention_cases;
mod support;
#[path = "support/ticked_executor.rs"]
mod ticked_executor;

use cell::{
    engine::compile_component,
    proc::{FuelScheduler, TerminalFuel},
    sched::MAX_COMPONENT_BYTES,
    Builder, Program,
};
use std::{fs, sync::Arc, time::Duration};
use tokio::{
    io::{duplex, AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

#[tokio::test]
#[ignore = "requires make test-glia-parser"]
async fn parser_cell() {
    let bytes = fs::read("target/glia/parser.wasm").unwrap();
    assert!(bytes.len() <= MAX_COMPONENT_BYTES);
    let mut memories = vec![];
    for payload in wasmparser::Parser::new(0).parse_all(&bytes) {
        if let wasmparser::Payload::MemorySection(section) = payload.unwrap() {
            for memory in section {
                memories.push(memory.unwrap().maximum);
            }
        }
    }
    assert_eq!(memories, [Some(2048)], "expected one capped 128 MiB memory");
    println!("component bytes: {}", bytes.len());

    let pool = ticked_executor::TickedExecutor::new();
    let engine = pool.runtime_engine();
    let image = Arc::new(compile_component(&engine.engine(), &bytes).unwrap());
    let metrics = engine.fuel_metrics();
    println!("case,entry,bytes,fuel_lower_bound,pages,peak_requested_bytes,result");
    let run = async |case: &str, mode: u8, src: &str, expected: &str| {
        let (mut tx, rx) = duplex(65536);
        let (out, mut reply) = duplex(4096);
        let (err, mut stderr) = duplex(4096);
        let (builder, _handles) = Builder::ordinary(
            Program::Precompiled(image.clone()),
            rx,
            out,
            err,
            support::filesystem_ownership(),
        );
        let cleanup = builder.filesystem_completion();
        let before = metrics.snapshot().oneshot_settled_units;
        let mut proc = builder
            .with_runtime_engine(engine.clone())
            .with_fuel_scheduler(FuelScheduler::new_oneshot(2_000_000_000, 10_000_000, 0))
            .build()
            .await
            .unwrap();
        let ready = tokio::sync::Notify::new();
        let send = async {
            ready.notified().await;
            tx.write_u8(mode).await.unwrap();
            tx.write_u32_le(src.len().try_into().unwrap())
                .await
                .unwrap();
            tx.write_all(src.as_bytes()).await.unwrap();
            tx.shutdown().await.unwrap();
        };
        let run = proc.run_status_borrowed(|| ready.notify_one());
        let (status, ()) = timeout(Duration::from_secs(30), async { tokio::join!(run, send) })
            .await
            .unwrap_or_else(|_| panic!("timeout in {case}"));
        let terminal = proc.terminal_fuel();
        drop(proc);
        let mut response = String::new();
        let mut errors = String::new();
        timeout(Duration::from_secs(5), async {
            reply.read_to_string(&mut response).await.unwrap();
            stderr.read_to_string(&mut errors).await.unwrap();
            cleanup.wait().await.unwrap();
        })
        .await
        .unwrap();
        assert!(errors.is_empty(), "{case}: {errors}");
        assert_eq!(status.unwrap(), 0, "{case}");
        let settled = metrics.snapshot().oneshot_settled_units - before;
        // Exact retirements already contribute to the settled counter.
        let fuel = match terminal {
            Some(TerminalFuel::LowerBound(x)) => settled + x,
            Some(TerminalFuel::Exact(_) | TerminalFuel::NoLiveGrant) => settled,
            _ => panic!("missing fuel evidence for {case}"),
        };
        let response = if matches!(mode, b'R' | b'S' | b'T' | b'G' | b'A'..=b'E' | b'H'..=b'N' | b'V'..=b'Y')
        {
            let (work, rest) = response.split_once(' ').unwrap();
            println!("{case} {work}");
            rest
        } else {
            &response
        };
        let mut fields = response.trim_end().splitn(5, ' ');
        let mut number = || fields.next().unwrap().parse::<usize>().unwrap();
        let limits = (number(), number());
        let pages = number();
        let peak = number();
        let verdict = fields.next().unwrap();
        println!(
            "{case},{},{},{fuel},{pages},{peak},{verdict}",
            mode as char,
            src.len()
        );
        assert_eq!(verdict, expected, "{case}");
        limits
    };

    if std::env::var_os("GLIA_MEASURE_RETENTION").is_some() {
        // Reuse the same source judgments and causal assertions as K/L.
        for (name, command, expected) in purity_cases::cases() {
            let input = format!("pure-{name}\0{}\0{command}", purity_cases::PRELUDE);
            for mode in *b"XY" {
                run(&format!("closed-pure-{name}"), mode, &input, expected).await;
            }
        }
        for (name, src, modes, expected) in retention_cases::cases() {
            for (mode, outcome) in modes.into_iter().zip(expected) {
                run(&name, mode, &src, outcome).await;
            }
        }
        return;
    }

    for case in [
        "stages", "aliases", "deep", "shared", "products", "cycle", "exhaust",
    ] {
        run(case, b'T', case, "ok").await;
    }
    for case in [
        "combined",
        "inspect",
        "scheme",
        "factoring",
        "projection",
        "prefix",
        "endpoint",
        "identities",
        "correspondence",
        "wide",
        "repeated",
        "chain",
        "conflict",
        "work",
        "storage",
        "allocation",
    ] {
        run(case, b'G', case, "ok").await;
    }
    // A/C replay in full. B/D factor. C/D/E/H/I/J use checked joins.
    // E stops after projection. H stops after covering. I and J use default replay.
    for (case, expected) in [
        ("private12", ["ok"; 6]),
        (
            "private24",
            ["RowLimit", "ok", "RowLimit", "ok", "ok", "ok"],
        ),
        (
            "residual",
            ["RowLimit", "RowLimit", "RowLimit", "RowLimit", "ok", "ok"],
        ),
        (
            "purity",
            [
                "RowLimit", "RowLimit", "RowLimit", "RowLimit", "RowLimit", "ok",
            ],
        ),
        ("neutral", ["RowLimit", "RowLimit", "ok", "ok", "ok", "ok"]),
        ("input", ["RowLimit", "RowLimit", "ok", "ok", "ok", "ok"]),
        ("pins", ["RowLimit"; 6]),
        ("unary256", ["ok"; 6]),
        ("unary512", ["ok"; 6]),
        ("unary1024", ["ok"; 6]),
    ] {
        for (mode, outcome) in b"ABCDEH".iter().copied().zip(expected) {
            run(case, mode, case, outcome).await;
        }
        // Both planners must complete every fixture, including main.
        for mode in *b"IJ" {
            run(case, mode, case, "ok").await;
        }
    }
    for case in [
        "mixed256",
        "mixed512",
        "mixed1024",
        "capture256",
        "capture512",
        "late256",
        "fixed512",
        "pinned256",
        "nested256",
    ] {
        for mode in *b"IJ" {
            run(case, mode, case, "ok").await;
        }
    }
    // R uses the full scan. S exercises the default from the same source.
    for (case, src, expected) in [
        (
            "source-unit",
            include_str!("glia/conformance/m1/unit-main.glia"),
            "unit",
        ),
        (
            "source-id",
            include_str!("../glia/frontend/tests/fixtures/identity.glia"),
            "identity",
        ),
        (
            "source-shadow",
            "let x () = () let main () = let x = x () in x",
            "shadow",
        ),
        (
            "source-capture",
            "let pass f = let call x = f x in call () let main () = ()",
            "capture",
        ),
        (
            "source-merged-call",
            include_str!("../glia/frontend/tests/fixtures/merged-call.glia"),
            "merged_call",
        ),
        (
            "source-apply",
            include_str!("../glia/frontend/tests/fixtures/apply.glia"),
            "apply",
        ),
        (
            "source-eta",
            include_str!("../glia/frontend/tests/fixtures/eta.glia"),
            "eta",
        ),
        (
            "source-weak",
            include_str!("../glia/frontend/tests/fixtures/weak.glia"),
            "mismatch",
        ),
        (
            "source-nested",
            include_str!("../glia/frontend/tests/fixtures/nested.glia"),
            "nested",
        ),
        (
            "source-occurs",
            "let bad = func f -> f f let main () = ()",
            "infinite",
        ),
        (
            "source-excess",
            "let k () = () let main () = k () () missing",
            "not_callable",
        ),
        ("source-name", "let main () = missing", "unresolved"),
        ("source-call", "let main () = 42 ()", "not_callable"),
        (
            "source-unused",
            "let main () = let unused = 42 () in ()",
            "not_callable",
        ),
        (
            "source-shared",
            "let bad f = let _ = f 42 in f () let main () = ()",
            "mismatch",
        ),
        ("source-pair", "let main () = (1, 2)", "mismatch"),
    ] {
        for mode in *b"RS" {
            run(case, mode, src, expected).await;
        }
    }
    // K and L supply the same selected declarations to full and default planning.
    let links = include_str!("../glia/frontend/tests/fixtures/links.glia");
    for mode in *b"KL" {
        run(
            "source-map",
            mode,
            "map\0\0let table = {\"é\": 1, \"e\u{301}\": 2} let main () = let _ = table in ()",
            "checked",
        )
        .await;
        run(
            "source-map-mixed",
            mode,
            "map\0\0let main () = let _ = {\"a\": 1, \"b\": \"x\"} in ()",
            "mismatch",
        )
        .await;
        run(
            "source-pipe",
            mode,
            "pipe\0\0let inc x = x + 1 let run () = 1 | inc | inc let main () = let _ = run () in ()",
            "checked",
        )
        .await;
        run(
            "source-pipe-mismatch",
            mode,
            "pipe\0\0let same x = x == \"a\" let main () = 1 | same",
            "mismatch",
        )
        .await;
        run(
            "source-pipe-not-callable",
            mode,
            "pipe\0\0let main () = 1 | 2",
            "not_callable",
        )
        .await;
        run(
            "source-pipe-short-circuit",
            mode,
            "short\0operation Test::left : unit -> bool !{input}\noperation Test::right : unit -> bool !{suspend}\0let choose b = if b then 1 else 0 let main () = let _ = perform Test::left () || perform Test::right () | choose in ()",
            "checked",
        )
        .await;
        run(
            "source-short-circuit-mismatch",
            mode,
            "short-mismatch\0\0let main () = let _ = true || 1 in ()",
            "mismatch",
        )
        .await;
        run(
            "source-short-circuit-conflict",
            mode,
            "short-conflict\0operation Test::left : unit -> bool !{input}\0let main () !pure = let _ = true || perform Test::left () in ()",
            "conflict",
        )
        .await;
        run(
            "source-lists",
            mode,
            &format!(
                "lists\0\0{}",
                include_str!("../glia/frontend/tests/fixtures/list-links.glia")
            ),
            "checked",
        )
        .await;
        for (case, source, verdict) in [
            (
                "empty-only",
                "let f xs = match xs {case [] -> ()} let main () = ()",
                "incomplete",
            ),
            (
                "cons-only",
                "let f xs = match xs {case [x, .._] -> x} let main () = ()",
                "incomplete",
            ),
            ("mixed", "let main () = let _ = [1, true] in ()", "mismatch"),
            ("tail", "let main () = let _ = [1, ..2] in ()", "mismatch"),
            ("self", "let f x = [x, ..x] let main () = ()", "infinite"),
            (
                "refutable",
                "let main () = let [x, .._] = [()] in x",
                "refutable",
            ),
            ("index", "let main () = first[1]", "index"),
            (
                "arm",
                "let main () !pure = let _ = [(), ..[perform emit 7]] in ()",
                "conflict",
            ),
        ] {
            let input = format!("{case}\0operation emit : i32 -> unit !{{output}}\0{source}");
            run(&format!("source-list-{case}"), mode, &input, verdict).await;
        }
        run(
            "source-bump",
            mode,
            &format!(
                "bump\0\0{}",
                include_str!("../glia/frontend/tests/fixtures/bump.glia")
            ),
            "checked",
        )
        .await;
        for (case, source, verdict) in [
            (
                "some-only",
                "let main () = match None {case Some _ -> ()}",
                "incomplete",
            ),
            (
                "none-only",
                "let main () = match None {case None -> ()}",
                "incomplete",
            ),
            (
                "different",
                "let main () = match None {case None -> () case Some _ -> 1}",
                "mismatch",
            ),
            (
                "refutable",
                "let main () = let Some x = Some () in x",
                "refutable",
            ),
            (
                "nonint",
                r#"let repeated p = let (_,n) = p in n > 1 let main () = let _ = repeated ("/docs", true) in ()"#,
                "mismatch",
            ),
            (
                "none-writes",
                "let main () !pure = match Some 1 {case Some _ -> () case None -> perform emit 7}",
                "conflict",
            ),
            (
                "some-writes",
                "let main () !pure = match None {case Some n -> perform emit 7 case None -> ()}",
                "conflict",
            ),
            (
                "callback",
                "let visit f x = match x {case None -> () case Some n -> f n} let main () !pure = visit (func n -> perform emit 7) None",
                "conflict",
            ),
        ] {
            let name = if verdict == "conflict" { "arm" } else { case };
            run(
                &format!("source-match-{case}"),
                mode,
                &format!("{name}\0operation emit : i32 -> unit !{{output}}\0{source}"),
                verdict,
            ).await;
        }
        run(
            "source-links",
            mode,
            &format!("links\0\0{links}"),
            "checked",
        )
        .await;
        run(
            "source-if-condition",
            mode,
            "condition\0\0let main () = if 1 then () else ()",
            "mismatch",
        )
        .await;
        run(
            "source-if-arms",
            mode,
            "arms\0\0let main () = if true then () else false",
            "mismatch",
        )
        .await;
    }
    for c in collection_cases::cases() {
        let profile = if c.schemes { "S" } else { "N" };
        let prelude = if c.prelude {
            collection_cases::PRELUDE
        } else {
            ""
        };
        let input = format!("pinned-{profile}-{}\0{prelude}\0{}", c.id, c.source);
        for mode in *b"KL" {
            run(&format!("source-pinned-{}", c.id), mode, &input, c.expected).await;
        }
    }
    for (name, command, expected) in operation_cases::cases() {
        let input = format!("{name}\0{}\0{command}", operation_cases::PRELUDE);
        for mode in *b"KL" {
            run(&format!("source-op-{name}"), mode, &input, expected).await;
        }
    }
    for (name, command, expected) in purity_cases::cases() {
        let input = format!("pure-{name}\0{}\0{command}", purity_cases::PRELUDE);
        for mode in *b"KL" {
            run(&format!("source-pure-{name}"), mode, &input, expected).await;
        }
    }
    for c in ordinary_cases::matrix()
        .chain(ordinary_cases::controls())
        .chain(ordinary_cases::m1())
    {
        // Equal envelope sizes for all unused declaration profiles.
        let input = format!("ordinary-{:12}\0{}\0{}", c.profile, c.prelude, c.source);
        for mode in *b"KLXY" {
            run(
                &format!("source-ordinary-{}-{}", c.id, c.profile),
                mode,
                &input,
                c.expected,
            )
            .await;
        }
    }
    for (name, command, expected) in projection_cases::cases().chain(projection_cases::controls()) {
        // Equal envelope sizes for the unused-inventory measurements.
        let input = format!("proj-{name:13}\0{}\0{command}", projection_cases::PRELUDE);
        for mode in *b"KLXY" {
            run(&format!("source-proj-{name}"), mode, &input, expected).await;
        }
    }
    for (name, command, expected) in pair_cases::cases() {
        let input = format!("pair-{name}\0{}\0{command}", pair_cases::PRELUDE);
        for mode in *b"KL" {
            run(&format!("source-pair-{name}"), mode, &input, expected).await;
        }
    }
    for (name, command, expected) in arithmetic_cases::cases() {
        let input = format!("arith-{name}\0{}\0{command}", arithmetic_cases::PRELUDE);
        for mode in *b"KL" {
            run(&format!("source-arith-{name}"), mode, &input, expected).await;
        }
    }
    for count in [64, 256] {
        let args = "() ".repeat(count);
        let source = format!("let main () = (func {args}-> ()) {args}");
        for mode in *b"RS" {
            run(&format!("source-wide{count}"), mode, &source, "wide").await;
        }
    }
    let (size, tokens) = run(
        "small",
        b'F',
        include_str!("glia/conformance/m1/map.glia"),
        "ok",
    )
    .await;
    // The research medium input repeats the 15 syntactically valid M1 files.
    let mut paths: Vec<_> = fs::read_dir("tests/glia/conformance/m1")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension().is_some_and(|x| x == "glia") && !path.ends_with("reject-syntax.glia")
        })
        .collect();
    paths.sort();
    let mut corpus = String::new();
    for path in paths {
        corpus.push_str(&fs::read_to_string(path).unwrap());
        corpus.push('\n');
    }
    run("medium", b'F', &corpus.repeat(50), "ok").await;
    let mut mixed = String::new();
    for i in 0..1200 {
        mixed.push_str(&format!(
            "let combine{i} f n = let a = f (n + {i}) in let b = f (a - {i}) in (a, b)\n"
        ));
    }
    mixed.push_str("let main () = ()");
    run("mixed", b'F', &mixed, "ok").await;

    for n in [size - 1, size, size + 1] {
        let limit = format!("SourceLimit {size}..{n}");
        for (mode, prefix) in [
            (b'F', "let x = 1"),
            (b'P', "x"),
            (b'O', "operation f : a -> b !{}"),
        ] {
            let input = format!("{prefix}{}", " ".repeat(n - prefix.len()));
            run("bytes", mode, &input, if n > size { &limit } else { "ok" }).await;
        }
    }
    run(
        "split",
        b'P',
        &format!("{}π", " ".repeat(size - 1)),
        &format!("SourceLimit {}..{}", size - 1, size + 1),
    )
    .await;
    for n in [tokens - 1, tokens, tokens + 1] {
        let option = if n % 2 == 1 { "Option " } else { "" };
        let effects = (n - 8) / 2;
        for (mode, input) in [
            (b'F', format!("let x = f{}", " x".repeat(n - 4))),
            (b'P', format!("{}1", "-".repeat(n - 1))),
            (
                b'O',
                format!(
                    "operation f : {option}a -> b !{{{}e}}",
                    "e,".repeat(effects - 1)
                ),
            ),
        ] {
            let limit = format!("TokenLimit {}..{}", input.len() - 1, input.len());
            run(
                "tokens",
                mode,
                &input,
                if n > tokens { &limit } else { "ok" },
            )
            .await;
        }
    }

    // Retain every open group through the error, forcing growth and
    // diagnostic simulation on a long LR stack before cleanup.
    let open = "(".repeat(tokens);
    run(
        "unfinished",
        b'P',
        &open,
        &format!("Syntax {tokens}..{tokens}"),
    )
    .await;
    // Fill both budgets with one long identifier and many short ones.
    let tail = " x".repeat(tokens - 1);
    let wide = format!("{}{tail}", "f".repeat(size - tail.len()));
    run("both", b'P', &wide, "ok").await;

    let depth = (tokens - 4) / 2;
    let grouped = format!("let f = {}1{}", "(".repeat(depth), ")".repeat(depth));
    run("groups", b'F', &grouped, "ok").await;
    run(
        "products",
        b'F',
        &format!("let f = {}1", "1*".repeat(depth)),
        "ok",
    )
    .await;
    run(
        "parameters",
        b'F',
        &format!("let f{} = 1", " x".repeat(tokens - 4)),
        "ok",
    )
    .await;
    run(
        "lambda",
        b'P',
        &format!("{}x", "func x -> ".repeat((tokens - 1) / 3)),
        "ok",
    )
    .await;
    let locals = format!("let f = {}x", "let x = 1 in ".repeat((tokens - 10) / 5));
    run("locals", b'F', &locals, "ok").await;
    let late = format!("{locals} let g = 1 + )");
    run(
        "late",
        b'F',
        &late,
        &format!("Syntax {}..{}", late.len() - 1, late.len()),
    )
    .await;
    let depth = (tokens - 1) / 5;
    run(
        "initializer",
        b'P',
        &format!("{}1{}", "let x = ".repeat(depth), " in x".repeat(depth)),
        "ok",
    )
    .await;
    let partial = "let x = ".repeat(tokens / 3);
    run(
        "partial",
        b'P',
        &partial,
        &format!("Syntax {0}..{0}", partial.len()),
    )
    .await;
}
