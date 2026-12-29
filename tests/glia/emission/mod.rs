use super::{
    build, check, check_embedded, check_interface_memory, executor, invoke, runtime, timeout,
    Duration, Inject, Outcome, TickedExecutor,
};
use glia_frontend::{
    command::{core_wat, STAGE_LIMIT},
    types::Planning::{Full, Guarded},
};
mod cell;
mod oracle;
#[path = "../../../glia/frontend-cell/src/prelude.rs"]
mod prelude;
#[path = "../../../glia/frontend-cell/src/profile.rs"]
mod profile;
use oracle::{Event::*, *};
#[path = "../../../glia/frontend/tests/fixtures/doubling.rs"]
mod family;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!(
            "../../../glia/frontend/tests/fixtures/",
            $name,
            ".glia"
        ))
    };
}

fn compile(source: &str) -> String {
    let mut first = None;
    for planner in [Full, Guarded] {
        for revision in [1, 1, 7] {
            let mut work = profile::WORK;
            let a = prelude::analyze(source, revision, &mut work, planner).unwrap();
            let wat = core_wat(&a, &mut work, profile::PLAN, profile::EMIT).unwrap();
            assert!(wat.ends_with(")\n"));
            assert_eq!(first.get_or_insert_with(|| wat.clone()), &wat);
        }
    }
    first.unwrap()
}

mod arithmetic;
mod branching;
mod echo;
mod linked;
mod managed;
mod pipe;
mod qualification;
mod short_circuit;
mod string_calls;
mod strings;
mod write;

struct Pipeline<'a> {
    production: crate::command_driver::Driver,
    driver_meter: crate::command_driver::Driver,
    frontend: cell::Frontend,
    pool: &'a TickedExecutor,
    runtime: &'a runtime::Client,
    engine: wasmtime::Engine,
    driver: &'a executor::Client,
    assembler: &'a executor::Client,
}

impl Pipeline<'_> {
    async fn verify(&self, text: &str, component: &[u8]) -> (Vec<u8>, Vec<u8>) {
        self.verify_imports(text, component, &[]).await
    }

    async fn verify_imports(
        &self,
        text: &str,
        component: &[u8],
        imports: &[&str],
    ) -> (Vec<u8>, Vec<u8>) {
        self.verify_imports_memory(text, component, imports, !imports.is_empty())
            .await
    }

    async fn verify_imports_memory(
        &self,
        text: &str,
        component: &[u8],
        imports: &[&str],
        memory: bool,
    ) -> (Vec<u8>, Vec<u8>) {
        let wrapped = build(self.driver, self.assembler, "wrap", text)
            .await
            .unwrap();
        assert_eq!(wat::parse_bytes(&wrapped).unwrap(), component);
        let core = wat::parse_str(text).unwrap();
        check_embedded(component, &core);
        check_interface_memory(component, imports, memory);
        (core, wrapped)
    }

    async fn execute(&self, text: &str, expected: Outcome) {
        let component = build(self.driver, self.assembler, "core", text)
            .await
            .unwrap();
        let (core, _) = self.verify(text, &component).await;
        oracle::metered(&self.engine, &core, expected == Outcome::Unit);
        if expected == Outcome::Unit {
            self.run_command(&component).await;
            return;
        }
        // Only a direct Cell replay distinguishes the intended unreachable
        // trap from a nonzero command exit, timeout or unrelated fault.
        let observed = check(
            self.pool.runtime_engine(),
            &component,
            expected,
            Inject::Accept,
        )
        .await;
        assert!(observed.bytes.is_empty());
    }

    async fn run_command(&self, component: &[u8]) -> (u128, u128) {
        let (load, execute, out) = self.capture_command(component, None).await;
        assert!(out.is_empty());
        (load, execute)
    }

    async fn capture_command(
        &self,
        component: &[u8],
        record: Option<&str>,
    ) -> (u128, u128, Vec<u8>) {
        let start = std::time::Instant::now();
        let mut request = self.runtime.load_request();
        request.get().init_executable().set_bytecode(component);
        let reply = request.send().promise.await.unwrap();
        let command = ::cell::executable::loaded_bytecode(component, reply.get().unwrap()).unwrap();
        let loaded = std::time::Instant::now();
        let (status, out, err) =
            timeout(Duration::from_secs(30), invoke(&command, None, &[], false))
                .await
                .unwrap()
                .unwrap();
        let execute = loaded.elapsed().as_micros();
        assert_eq!(status, 0);
        assert!(err.is_empty());
        if let Some(name) = record {
            std::fs::write(format!("target/glia/{name}.stderr"), err).unwrap();
            std::fs::write(format!("target/glia/{name}.exit"), status.to_string()).unwrap();
        }
        ((loaded - start).as_micros(), execute, out)
    }

    async fn case(
        &self,
        source: &str,
        sig: &[Signature],
        calls: &[u32],
        events: &[Event],
    ) -> String {
        // The guest supplies the actual artifact. Native compilation is only
        // a byte-for-byte reference. Keep every probe out of the original.
        let text = self.frontend.run(source.as_bytes()).await.output.unwrap();
        assert_eq!(text, compile(source));
        assert_eq!(inspect(&text, sig), calls);
        let bytes = wat::parse_str(&text).unwrap();
        let component = self.production.build("source", source.as_bytes()).await;
        let (embedded, wrapped) = self.verify(&text, &component).await;
        assert_eq!(
            self.production.build("wat", text.as_bytes()).await,
            component
        );
        assert_eq!(self.production.build("wat", &wrapped).await, component);
        let fuel = oracle::metered(&self.engine, &embedded, true);
        self.run_command(&component).await;
        let copy = instrument(&text, sig, events);
        self.execute(&copy, Outcome::Unit).await;
        assert_eq!(
            text,
            self.frontend.run(source.as_bytes()).await.output.unwrap()
        );
        assert_eq!(bytes, wat::parse_str(&text).unwrap());
        eprintln!(
            "emission bodies={} calls={} events={} wat={} wasm={} core_fuel={fuel}",
            sig.len(),
            calls.len(),
            events.len(),
            text.len(),
            bytes.len()
        );
        text
    }

    // Negative controls must be valid commands that would otherwise return
    // success. Only the independent observations should trap.
    async fn corrupt(&self, text: &str, sig: &[Signature], events: &[Event], from: &str, to: &str) {
        let mutant = text.replacen(from, to, 1);
        assert_ne!(text, mutant);
        self.execute(&mutant, Outcome::Unit).await;
        self.execute(&instrument(&mutant, sig, events), Outcome::Fault)
            .await;
        eprintln!("oracle rejected successful mutant {from:?} -> {to:?}");
    }
}

fn identity(events: &mut Vec<Event>, body: usize, value: i32) {
    events.extend([Enter(body, Some(value)), Leave(body, Some(value))]);
}

async fn initialization(pipe: &Pipeline<'_>) {
    let sig = &[ID, UNIT];
    let mut original: Option<Vec<Event>> = None;
    let edited = fixture!("specialize/initialize").replace("id 33", "id 37");
    assert_eq!(edited, fixture!("emission/initialize-37"));
    for (source, roots, saved) in [
        (fixture!("specialize/initialize"), [11, 22, 44], 33),
        (edited.as_str(), [11, 22, 44], 37),
        (fixture!("emission/initialize-swapped"), [22, 11, 44], 33),
    ] {
        let mut events = Vec::new();
        for n in roots {
            identity(&mut events, 0, n);
        }
        events.push(Enter(1, None));
        for _ in 0..3 {
            identity(&mut events, 0, saved);
        }
        events.push(Leave(1, None));
        let text = pipe
            .case(source, sig, &[0, 0, 0, 0, 0, 0, 1], &events)
            .await;
        eprintln!("checked roots={roots:?} saved={saved} events={events:?}");
        let main = text
            .split_once("  (func (local i32)\n")
            .unwrap()
            .1
            .split_once("  )")
            .unwrap()
            .0;
        assert_eq!(main.matches("local.set 0").count(), 1);
        assert_eq!(main.matches("local.get 0").count(), 2);
        if let Some(reference) = &original {
            pipe.execute(&instrument(&text, sig, reference), Outcome::Fault)
                .await;
            eprintln!("oracle rejected changed source against original events roots={roots:?} saved={saved}");
        } else {
            original = Some(events);
        }
    }
    let text = pipe
        .frontend
        .run(fixture!("specialize/initialize").as_bytes())
        .await
        .output
        .unwrap();
    let events = original.unwrap();
    let (_, tail) = text
        .split_once("(export \"glia_main_v2\") (result i32) (local i32)\n")
        .unwrap();
    let (work, _) = tail.split_once("    i32.const 0\n").unwrap();
    let last = "    i32.const 44\n    call 0\n    drop\n    call 1\n";
    for (from, to) in [
        (work, ""),
        ("    i32.const 22\n    call 0\n    drop\n", ""),
        ("    local.get 0\n  )", "    i32.const 99\n  )"),
        (last, "    call 1\n    i32.const 44\n    call 0\n    drop\n"),
        ("    call 1\n", "    call 1\n    call 1\n"),
    ] {
        pipe.corrupt(&text, sig, &events, from, to).await;
    }
}

fn doubled(events: &mut Vec<Event>, depth: usize, body: usize) {
    events.push(Enter(body, Some(7)));
    if depth > 0 {
        for _ in 0..2 {
            doubled(events, depth - 1, body + 1);
        }
    }
    events.push(Leave(body, Some(7)));
}

#[test]
fn encode_large_families_without_executing_them() {
    let before = compile(fixture!("identity"));
    for depth in [12, 128, 512] {
        let mut sig = vec![ID; depth + 2];
        sig[0] = UNIT;
        let wat = compile(&family::doubling(depth));
        assert_eq!(inspect(&wat, &sig).len(), 2 * depth + 2);
        eprintln!(
            "depth={depth} wat={} wasm={}",
            wat.len(),
            wat::parse_str(wat).unwrap().len()
        );
    }
    assert_eq!(before, compile(fixture!("identity")));
}

#[test]
#[should_panic(expected = "missing function boundary")]
fn reject_missing_body_even_when_the_wrapper_validates() {
    let text = compile(include_str!("../conformance/m1/unit-main.glia"));
    let stub = text
        .replace("  (func\n  )\n", "")
        .replace("    call 0\n", "");
    inspect(&stub, &[UNIT]);
}

async fn stage_limits(p: &Pipeline<'_>) {
    let (driver, assembler) = (p.driver, p.assembler);
    // Core text fits exactly. Adding the command wrapper must fail.
    let mut text = compile(fixture!("identity"));
    text.push_str(&" ".repeat(STAGE_LIMIT - text.len()));
    p.production
        .reject("core", text.as_bytes(), "component WAT exceeds")
        .await;
    let reason = build(driver, assembler, "wrap", &text).await.unwrap_err();
    assert!(reason.contains("component WAT exceeds"), "{reason}");

    // Tiny named modules have more binary framing than text. Pad the
    // component to the text limit so encoding alone crosses the ceiling.
    let mut text = format!(
        "(component {} (@custom \"pad\" \"",
        "(core module (func $f))".repeat(8)
    );
    text.push_str(&"x".repeat(STAGE_LIMIT - text.len() - 3));
    text.push_str("\"))");
    assert!(wat::parse_str(&text).unwrap().len() > STAGE_LIMIT);
    p.production
        .reject("component", text.as_bytes(), "encoded component exceeds")
        .await;
    let reason = build(driver, assembler, "assemble", &text)
        .await
        .unwrap_err();
    assert!(reason.contains("encoded component exceeds"), "{reason}");
}

pub async fn test(
    pool: &TickedExecutor,
    runtime: &runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    let p = Pipeline {
        production: crate::command_driver::Driver::new(runtime, assembler).await,
        driver_meter: crate::command_driver::Driver::meter(runtime).await,
        frontend: cell::Frontend::new(pool, "frontend"),
        pool,
        runtime,
        engine: wasmtime::Engine::new(wasmtime::Config::new().consume_fuel(true)).unwrap(),
        driver,
        assembler,
    };
    assert_eq!(STAGE_LIMIT, ::cell::sched::MAX_COMPONENT_BYTES);
    p.production.controls(runtime).await;
    strings::test(&p).await;
    string_calls::test(&p).await;
    branching::test(&p).await;
    pipe::test(&p).await;
    short_circuit::test(&p).await;
    timeout(Duration::from_secs(90), echo::test(&p))
        .await
        .expect("echo completion or cleanup");
    write::test(&p).await;
    stage_limits(&p).await;
    qualification::test(&p).await;
    p.frontend.faults().await;
    arithmetic::test(&p).await;
    managed::test(&p).await;
    initialization(&p).await;
    let start = Enter(0, None);
    let end = Leave(0, None);
    p.case(
        include_str!("../conformance/m1/unit-main.glia"),
        &[UNIT],
        &[0],
        &[start, end],
    )
    .await;
    p.case(
        fixture!("specialize/unused-body"),
        &[UNIT],
        &[0],
        &[start, end],
    )
    .await;
    let poly = p
        .case(
            fixture!("identity"),
            &[UNIT, ID, UNIT],
            &[1, 2, 0],
            &[
                start,
                Enter(1, Some(42)),
                Leave(1, Some(42)),
                Enter(2, None),
                Leave(2, None),
                end,
            ],
        )
        .await;
    assert_eq!(poly.matches("drop").count(), 1);
    for (source, last) in [
        (fixture!("specialize/share"), 20),
        (fixture!("specialize/duplicate"), 10),
    ] {
        let mut events = vec![start];
        identity(&mut events, 1, 10);
        identity(&mut events, 1, last);
        events.push(end);
        let text = p.case(source, &[UNIT, ID], &[1, 1, 0], &events).await;
        assert_eq!(text.matches("drop").count(), 2);
        if last == 10 {
            p.corrupt(
                &text,
                &[UNIT, ID],
                &events,
                "    i32.const 10\n    call 1\n    drop\n",
                "",
            )
            .await;
        }
    }
    p.case(
        fixture!("specialize/aliases"),
        &[UNIT, ID, UNIT],
        &[1, 1, 2, 0],
        &[
            start,
            Enter(1, Some(1)),
            Leave(1, Some(1)),
            Enter(1, Some(2)),
            Leave(1, Some(2)),
            Enter(2, None),
            Leave(2, None),
            end,
        ],
    )
    .await;
    let events = [
        start,
        Enter(1, Some(1)),
        Leave(1, Some(1)),
        Enter(2, Some(2)),
        Leave(2, Some(2)),
        end,
    ];
    let shadow = p
        .case(
            fixture!("specialize/shadow"),
            &[UNIT, ID, ID],
            &[1, 2, 0],
            &events,
        )
        .await;
    p.corrupt(&shadow, &[UNIT, ID, ID], &events, "call 2", "call 1")
        .await;
    p.case(
        fixture!("specialize/constant"),
        &[UNIT, ONE, ID],
        &[1, 2, 0],
        &[
            start,
            Enter(1, None),
            Leave(1, Some(1)),
            Enter(2, Some(2)),
            Leave(2, Some(1)),
            end,
        ],
    )
    .await;
    let max = Some(i32::MAX);
    p.case(
        fixture!("emission/consume"),
        &[UNIT, ID, CONSUME],
        &[1, 2, 0],
        &[
            start,
            Enter(1, max),
            Leave(1, max),
            Enter(2, max),
            Leave(2, None),
            end,
        ],
    )
    .await;
    let wrapper = p
        .case(
            fixture!("emission/wrapper-local"),
            &[ID, UNIT],
            &[0, 0, 1],
            &[
                Enter(0, Some(9)),
                Leave(0, Some(9)),
                Enter(0, Some(9)),
                Leave(0, Some(9)),
                Enter(1, None),
                Leave(1, None),
            ],
        )
        .await;
    assert!(wrapper.contains("local.set 0\n    local.get 0"));
    let unit = p
        .case(
            fixture!("emission/erased-unit"),
            &[UNIT, UNIT, UNIT],
            &[1, 2, 0],
            &[
                start,
                Enter(1, None),
                Leave(1, None),
                Enter(2, None),
                Leave(2, None),
                end,
            ],
        )
        .await;
    assert!(!unit.contains("local"));
    assert!(unit.contains("call 1\n    return_call 2"));
    let mut events = vec![start];
    for _ in 0..3 {
        identity(&mut events, 1, 8);
    }
    events.push(end);
    let local = p
        .case(
            fixture!("emission/shadow-local"),
            &[UNIT, ID],
            &[1, 1, 1, 0],
            &events,
        )
        .await;
    for i in [0, 1] {
        assert!(local.contains(&format!("local.set {i}\n    local.get {i}")));
    }
    let n = Some(7);
    p.case(
        fixture!("specialize/nested"),
        &[UNIT, ID, UNIT, ID, UNIT],
        &[1, 2, 3, 3, 4, 4, 0],
        &[
            start,
            Enter(1, n),
            Enter(3, n),
            Leave(3, n),
            Enter(3, n),
            Leave(3, n),
            Leave(1, n),
            Enter(2, None),
            Enter(4, None),
            Leave(4, None),
            Enter(4, None),
            Leave(4, None),
            Leave(2, None),
            end,
        ],
    )
    .await;
    p.case(
        fixture!("specialize/order"),
        &[UNIT, ID, ID, ID],
        &[1, 2, 3, 0],
        &[
            start,
            Enter(1, Some(3)),
            Enter(3, Some(3)),
            Leave(3, Some(3)),
            Leave(1, Some(3)),
            Enter(2, Some(4)),
            Leave(2, Some(4)),
            end,
        ],
    )
    .await;
    for depth in [0, 1, 2, 4, 8] {
        let mut events = vec![start];
        doubled(&mut events, depth, 1);
        events.push(end);
        let mut sig = vec![ID; depth + 2];
        sig[0] = UNIT;
        let mut calls = vec![1];
        for i in 2..=depth + 1 {
            calls.extend([i as u32; 2]);
        }
        calls.push(0);
        p.case(&family::doubling(depth), &sig, &calls, &events)
            .await;
    }
}
