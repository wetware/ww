//! Managed-value lowering and generated-component qualification.
use super::{check, compile, timeout, Duration, Inject, Outcome, Pipeline};
use cell::{engine::wasm_engine, Builder, Program};
use glia_frontend::{
    analysis::{
        analyze_with_ordinary, analyze_with_pinned, OperationDeclaration, OperationKind,
        OrdinaryDeclaration, OrdinaryKind, PinnedDeclaration, PinnedKind, Prelude, ProjectionField,
        Retention,
    },
    command::{core_wat, STAGE_LIMIT},
    types::{Origin, Planning},
};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::{
    io::{duplex, AsyncWrite, AsyncWriteExt},
    sync::Notify,
};
use wasmtime::{
    component::{Component, Linker as ComponentLinker},
    AsContextMut, Caller, Engine, Instance, Linker, Memory, MemoryType, Module, Store, StoreLimits,
    StoreLimitsBuilder, Trap,
};

const LIST_PRELUDE: &str = concat!(
    include_str!("../../../glia/frontend/tests/fixtures/collections/preludes/collections.prelude"),
    "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\n",
    "operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\n",
    "operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}\n"
);
const SCHEMES: &str = include_str!(
    "../../../glia/frontend/tests/fixtures/collections/preludes/collections.schemes.tsv"
);

fn list_declarations() -> Vec<PinnedDeclaration> {
    [
        (PinnedKind::ListMap, "List::map"),
        (PinnedKind::ListFold, "List::fold"),
    ]
    .into_iter()
    .map(|(kind, name)| {
        let start = SCHEMES.find(name).unwrap();
        PinnedDeclaration {
            kind,
            origin: Origin {
                source: 7,
                span: start..start + name.len(),
            },
        }
    })
    .collect()
}

fn contracts(source: &str, revision: u32) -> Vec<OperationDeclaration> {
    [
        ("IO::read_byte", OperationKind::ReadByte),
        ("IO::write_byte", OperationKind::WriteByte),
        ("IO::write_string", OperationKind::WriteString),
    ]
    .into_iter()
    .map(|(name, kind)| {
        let start = source.find(name).unwrap();
        OperationDeclaration {
            kind,
            origin: Origin {
                source: revision,
                span: start..start + name.len(),
            },
        }
    })
    .collect()
}

fn list_wat(source: &str) -> String {
    let declarations = list_declarations();
    let operations = contracts(LIST_PRELUDE, 9);
    let mut first = None;
    for planner in [Planning::Full, Planning::Guarded] {
        for revision in [1, 1, 7] {
            let mut work = 10_000_000;
            let analysis = analyze_with_pinned(
                source,
                revision,
                Some(Prelude {
                    source: LIST_PRELUDE,
                    revision: 9,
                    contracts: &operations,
                }),
                &declarations,
                &mut work,
                planner,
                Retention::Conservative,
            )
            .unwrap();
            let text = core_wat(
                &analysis,
                &mut work,
                glia_frontend::command::SpecializationLimits {
                    bodies: 4096,
                    pending: 16384,
                    operations: 65536,
                    calls: 32768,
                    bytes: 8 << 20,
                },
                glia_frontend::command::Limits {
                    functions: 4097,
                    locals: 8192,
                    operations: 65536,
                    scratch_bytes: 1 << 20,
                    output_bytes: STAGE_LIMIT,
                },
            )
            .unwrap();
            assert_eq!(first.get_or_insert_with(|| text.clone()), &text);
        }
    }
    first.unwrap()
}

const IO_PRELUDE: &str = "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\noperation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\noperation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}";

fn ordinary_wat(source: &str) -> String {
    let declarations = [
        (
            OrdinaryKind::Projection(ProjectionField::First),
            "Pair::first",
        ),
        (
            OrdinaryKind::Projection(ProjectionField::Second),
            "Pair::second",
        ),
        (OrdinaryKind::ByteOfI32, "Byte::of_i32"),
        (OrdinaryKind::ByteToI32, "Byte::to_i32"),
        (OrdinaryKind::OptionFold, "Option::fold"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (kind, _))| OrdinaryDeclaration {
        kind,
        origin: Origin {
            source: 3,
            span: index..index + 1,
        },
    })
    .collect::<Vec<_>>();
    let operations = contracts(IO_PRELUDE, 4);
    let mut work = 10_000_000;
    let analysis = analyze_with_ordinary(
        source,
        1,
        Some(Prelude {
            source: IO_PRELUDE,
            revision: 4,
            contracts: &operations,
        }),
        &declarations,
        &mut work,
        Planning::Guarded,
        Retention::Conservative,
    )
    .unwrap();
    core_wat(
        &analysis,
        &mut work,
        glia_frontend::command::SpecializationLimits {
            bodies: 4096,
            pending: 16384,
            operations: 65536,
            calls: 32768,
            bytes: 8 << 20,
        },
        glia_frontend::command::Limits {
            functions: 4097,
            locals: 8192,
            operations: 65536,
            scratch_bytes: 1 << 20,
            output_bytes: STAGE_LIMIT,
        },
    )
    .unwrap()
}

async fn build_source(p: &Pipeline<'_>, source: &str) -> (String, Vec<u8>) {
    let sample = p.frontend.run(source.as_bytes()).await;
    let text = sample.output.unwrap();
    assert_eq!(text, compile(source));
    let component = p.production.build("source", source.as_bytes()).await;
    assert_eq!(p.production.build("wat", text.as_bytes()).await, component);
    (text, component)
}

async fn build_list(p: &Pipeline<'_>, source: &str) -> (String, Vec<u8>) {
    let text = list_wat(source);
    let component = p.production.build("wat", text.as_bytes()).await;
    (text, component)
}

async fn verify(p: &Pipeline<'_>, text: &str, component: &[u8]) {
    let read = text.contains("(import \"glia.command.v2\" \"read\"");
    let write = text.contains("(import \"glia.command.v2\" \"write\"");
    let mut imports = Vec::new();
    if read || write {
        imports.push("wasi:cli/types@0.3.0");
    }
    if read {
        imports.push("wasi:cli/stdin@0.3.0");
    }
    if write {
        imports.push("wasi:cli/stdout@0.3.0");
    }
    let (_, wrapped) = p.verify_imports(text, component, &imports).await;
    assert_eq!(p.production.build("wat", &wrapped).await, component);
}

async fn component_matrix(p: &Pipeline<'_>) {
    let cases = [
        (
            "entries",
            r#"let bump previous =
  match previous {
    case None -> Some 1
    case Some n -> Some (n + 1)
  }
let main () =
  let (a, b) = (1, "bc") in
  let p = (Some "x", Some "y") in
  let (left, right) = p in
  let _ = match left { case Some s -> perform IO::write_string s case None -> () } in
  let _ = match right { case Some s -> perform IO::write_string s case None -> () } in
  let r = match bump (Some 42) { case Some n -> n case None -> 0 } in
  if r == 43 && a == 1 then perform IO::write_string b else ()"#,
            b"xybc".as_slice(),
        ),
        (
            "read-eof",
            r#"let main () =
  let _ = (1, 2) in
  match perform IO::read_byte () {
    case None -> perform IO::write_string "E"
    case Some b -> perform IO::write_byte b
  }"#,
            b"E".as_slice(),
        ),
        (
            "bool-match",
            r#"let main () = let _ = (1, 2) in
match 1 == 2 {
  case true -> perform IO::write_string "T"
  case false -> perform IO::write_string "F"
}"#,
            b"F".as_slice(),
        ),
        (
            "short-circuit-if",
            r#"let main () =
  let _ = (1, 2) in
  let a = false && (let _ = perform IO::write_string "B" in true) in
  let b = true || (let _ = perform IO::write_string "C" in false) in
  let _ = if a then perform IO::write_string "X" else () in
  let _ = if b then () else perform IO::write_string "X" in
  let c = true && (let _ = perform IO::write_string "A" in true) in
  let d = false || (let _ = perform IO::write_string "D" in true) in
  if c && d then perform IO::write_string "Y" else ()"#,
            b"ADY".as_slice(),
        ),
        (
            "option-fold-capture",
            r#"let bump n = n + 1
let main () =
  let _ = (1, 2) in
  let k = 10 in
  let a = Option::fold 0 bump (Some 4) in
  let b = Option::fold 0 (func n -> n + k) (Some 7) in
  let c = (func n -> n + k) 5 in
  if a == 5 && b == 17 && c == 15 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"Y".as_slice(),
        ),
        (
            "option-fold-construction",
            r#"let main () =
  let _ = (1, 2) in
  let r = Option::fold
    (let _ = perform IO::write_string "d" in 0)
    (let _ = perform IO::write_string "c" in
     func n -> let _ = perform IO::write_string "s" in n + 1)
    (let _ = perform IO::write_string "o" in Some 1) in
  if r == 2 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"dcosY".as_slice(),
        ),
        (
            "poly-option",
            r#"let identity value =
  match value {
    case None -> None
    case Some inner -> Some inner
  }
let main () =
  let number = identity (Some 1) in
  let text = identity (Some "s") in
  let n = match number { case Some n -> n case None -> 0 } in
  let _ = n in
  match text { case Some s -> perform IO::write_string s case None -> () }"#,
            b"s".as_slice(),
        ),
        (
            "poly-pair",
            r#"let swap pair = let (a, b) = pair in (b, a)
let main () =
  let (word, amount) = swap (10, "ok") in
  let (n, flag) = swap (true, 5) in
  if flag && n == 5 && amount == 10 then perform IO::write_string word else ()"#,
            b"ok".as_slice(),
        ),
        (
            "option-fold-none-construction",
            r#"let main () =
  let _ = (1, 2) in
  let r = Option::fold
    (let _ = perform IO::write_string "d" in 5)
    (let _ = perform IO::write_string "c" in
     func n -> let _ = perform IO::write_string "s" in n + 1)
    (let _ = perform IO::write_string "o" in
     if false then Some 1 else None) in
  if r == 5 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"dcoY".as_slice(),
        ),
        (
            "option-byte-gc",
            r#"let main () =
  let _ = (1, 2) in
  Option::fold () (func b -> perform IO::write_byte b)
    (if true then Byte::of_i32 65 else Byte::of_i32 256)"#,
            b"A".as_slice(),
        ),
        (
            "escaped-unicode",
            r#"let main () = let _ = (1, 2) in let s = "⚗️\n\t\"\\é" in if s == "⚗️\n\t\"\\é" then perform IO::write_string s else ()"#,
            "⚗️\n\t\"\\é".as_bytes(),
        ),
    ];
    for (name, source, expected) in cases {
        let (text, component) = build_source(p, source).await;
        verify(p, &text, &component).await;
        for run in 0..2 {
            let (_, _, out) = p.capture_command(&component, Some(name)).await;
            assert_eq!(out, expected, "{name} run {run}");
        }
    }
    let read = build_source(
        p,
        r#"let main () =
  let xs = [1, 2, 3] in
  match perform IO::read_byte () {
    case None -> perform IO::write_string "N"
    case Some b ->
      let sum = match xs { case [a, c, d] -> a + c + d case _ -> 0 } in
      if sum == 6 then perform IO::write_byte b else perform IO::write_string "X"
  }"#,
    )
    .await;
    verify(p, &read.0, &read.1).await;
    for input in [b"Z".as_slice(), b"Q".as_slice()] {
        let mut request = p.runtime.load_request();
        request.get().init_executable().set_bytecode(&read.1);
        let reply = request.send().promise.await.unwrap();
        let command = ::cell::executable::loaded_bytecode(&read.1, reply.get().unwrap()).unwrap();
        let (status, out, err) = timeout(
            Duration::from_secs(30),
            crate::invoke(&command, None, input, false),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((status, out, err.as_slice()), (0, input.to_vec(), &[][..]));
    }

    let list_cases = [
        (
            "map-fold",
            r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2, 3] in
  let s = List::fold (func acc x -> acc * 10 + x) 0 xs in
  if s == 234 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"Y".as_slice(),
        ),
        (
            "sharing",
            r#"let main () =
  let tail = [2, 3] in
  let xs = [1, ..tail] in
  let r = match xs {
    case [x, ..rest] -> match rest { case [y, z] -> x * 100 + y * 10 + z case _ -> 0 }
    case [] -> 0
  } in
  if r == 123 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"Y".as_slice(),
        ),
        (
            "empty-polymorphic",
            r#"let empty = []
let none = None
let main () =
  let xs = List::map (func x -> x + 1) empty in
  let n = List::fold (func acc x -> acc + x) 0 xs in
  let s = match none { case Some v -> v case None -> "" } in
  if n == 0 && s == "" then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"Y".as_slice(),
        ),
        (
            "nested",
            r#"let main () =
  let ps = [(1, 2), (3, 4)] in
  let total = List::fold (func acc p ->
    match p { case (a, b) -> acc + a + b }) 0 ps in
  let rows = [[1, 2], [3]] in
  let sums = List::map (func row -> List::fold (func acc x -> acc + x) 0 row) rows in
  let nested = List::fold (func acc x -> acc + x) 0 sums in
  if total == 10 && nested == 6 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"Y".as_slice(),
        ),
        (
            "order",
            r#"let main () =
  let xs = List::map (func x ->
    let _ = perform IO::write_string "m" in x + 1) [1, 2, 3] in
  let s = List::fold (func acc x ->
    let _ = perform IO::write_string "f" in acc + x) 0 xs in
  if s == 9 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"mmmfffY".as_slice(),
        ),
        (
            "referenced-callbacks",
            r#"let bump x = x + 1
let add acc x = acc * 10 + x
let main () =
  let xs = List::map bump [1, 2, 3] in
  let s = List::fold add 0 xs in
  if s == 234 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"Y".as_slice(),
        ),
        (
            "callback-construction",
            r#"let visit n = let _ = perform IO::write_string "c" in n + 1
let main () =
  let xs = List::map (let _ = perform IO::write_string "b" in visit) [] in
  let empty = List::fold (func acc n -> acc + n) 0 xs in
  let total = List::fold
    (let _ = perform IO::write_string "d" in
     func acc n -> let _ = perform IO::write_string "f" in acc + n)
    (let _ = perform IO::write_string "s" in 0)
    (let _ = perform IO::write_string "l" in [1, 2]) in
  if empty == 0 && total == 3 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"bdslffY".as_slice(),
        ),
        (
            "nested-callback-effects",
            r#"let inner n = let _ = perform IO::write_string "i" in n + 1
let outer xs =
  let ys = List::map inner xs in
  let _ = perform IO::write_string "s" in
  ys
let main () =
  let _ = List::map outer [[1, 2], [3]] in
  perform IO::write_string "Y""#,
            b"iisisY".as_slice(),
        ),
        (
            "map-types-strings",
            r#"let main () =
  let paths = ["/about", "/docs"] in
  let mapped = List::map (func path -> path) paths in
  let _ = List::fold (func acc path ->
    let _ = perform IO::write_string path in acc) () mapped in
  perform IO::write_string "Y""#,
            b"/about/docsY".as_slice(),
        ),
        (
            "fold-types-mixed",
            r#"let keep acc s = acc
let main () =
  let total = List::fold (func acc n -> acc + n) 0 [1, 2, 3] in
  let joined = List::fold keep "seed" ["a", "b"] in
  if total == 6 then perform IO::write_string joined else perform IO::write_string "N""#,
            b"seed".as_slice(),
        ),
        (
            "poly-helper",
            r#"let same xs = List::map (func x -> x) xs
let main () =
  let ints = same [1, 2] in
  let words = same ["a", "b"] in
  let total = List::fold (func acc n -> acc + n) 0 ints in
  let _ = List::fold (func acc s ->
    let _ = perform IO::write_string s in acc) () words in
  if total == 3 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"abY".as_slice(),
        ),
        (
            "conditional-step",
            r#"let step acc n =
  let _ = perform IO::write_string "p" in
  if n == 2 then
    let _ = perform IO::write_string "x" in acc + n
  else
    let _ = perform IO::write_string "n" in acc + n
let main () =
  let total = List::fold step 0 [1, 2] in
  if total == 3 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            b"pnpxY".as_slice(),
        ),
    ];
    for (name, source, expected) in list_cases {
        let (text, component) = build_list(p, source).await;
        verify(p, &text, &component).await;
        for run in 0..2 {
            let (_, _, out) = p.capture_command(&component, Some(name)).await;
            assert_eq!(out, expected, "{name} run {run}");
        }
    }
    let projections = r#"let both value = (Pair::first value, Pair::second value)
let main () =
  let _ = (1, 2) in
  let pair = (7, "z") in
  let a = Pair::first pair in
  let b = Pair::second pair in
  let (x, y) = both (a, b) in
  if x == 7 then perform IO::write_string y else ()"#;
    let text = ordinary_wat(projections);
    let component = p.production.build("wat", text.as_bytes()).await;
    verify(p, &text, &component).await;
    for run in 0..2 {
        let (_, _, out) = p.capture_command(&component, Some("projections")).await;
        assert_eq!(out, b"z", "projections run {run}");
    }
}

async fn callback_failures(p: &Pipeline<'_>) {
    let source = r#"let main () =
  let xs = List::map (func x ->
    let _ = perform IO::write_string "m" in x + 1) [1, 2, 3] in
  let _ = List::fold (func acc x ->
    let _ = perform IO::write_string "f" in acc + x) 0 xs in ()"#;
    let (text, component) = build_list(p, source).await;
    verify(p, &text, &component).await;
    let full = check(
        p.pool.runtime_engine(),
        &component,
        Outcome::Unit,
        Inject::Accept,
    )
    .await;
    assert_eq!(full.bytes, b"mmmfff");
    assert_eq!(full.attempts, 6);
    for n in 1..=6 {
        let observed = check(
            p.pool.runtime_engine(),
            &component,
            Outcome::Failure,
            Inject::FailTransfer(n),
        )
        .await;
        assert_eq!(observed.attempts, n, "failure at write {n}");
        assert_eq!(observed.bytes, &b"mmmfff"[..n - 1]);
    }
    let blocked = check(
        p.pool.runtime_engine(),
        &component,
        Outcome::Cancelled,
        Inject::BlockTransfer(2),
    )
    .await;
    assert_eq!(blocked.bytes, b"m");
    assert_eq!(blocked.attempts, 1);

    let constructed = r#"let main () =
  let _ = List::map
    (let _ = perform IO::write_string "b" in
     func x -> perform IO::write_string "c")
    (let _ = perform IO::write_string "l" in [1]) in ()"#;
    let (text, component) = build_list(p, constructed).await;
    verify(p, &text, &component).await;
    let full = check(
        p.pool.runtime_engine(),
        &component,
        Outcome::Unit,
        Inject::Accept,
    )
    .await;
    assert_eq!(full.bytes, b"blc");
    assert_eq!(full.attempts, 3);
    for (n, prefix) in [(1, &b""[..]), (2, b"b"), (3, b"bl")] {
        let observed = check(
            p.pool.runtime_engine(),
            &component,
            Outcome::Failure,
            Inject::FailTransfer(n),
        )
        .await;
        assert_eq!(observed.attempts, n);
        assert_eq!(observed.bytes, prefix);
    }
}

async fn callback_failure_prefix() {
    let engine = wasm_engine().unwrap();
    let source = r#"let visit n =
  let _ = perform IO::write_string "v" in
  if n == 2 then
    let _ = perform IO::read_byte () in n
  else n
let main () =
  let _ = List::map visit [1, 2, 3] in ()"#;
    let text = list_wat(source);
    let (mut store, instance) = instantiate_core(
        &engine,
        &text,
        CoreState {
            fail_read: true,
            ..CoreState::default()
        },
    )
    .unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 1);
    assert_eq!(store.data().output, b"vv");
    store.data_mut().fail_read = false;
    store.data_mut().output.clear();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"vvv");
}

#[derive(Default)]
struct CoreState {
    memory: Option<Memory>,
    input: Vec<u8>,
    input_pos: usize,
    output: Vec<u8>,
    force_gc: bool,
    fail_write: bool,
    fail_read: bool,
    gc_calls: usize,
    write_calls: usize,
    limits: Option<StoreLimits>,
}

fn core_store(engine: &Engine, state: CoreState) -> wasmtime::Result<Store<CoreState>> {
    let mut store = Store::new(engine, state);
    store.set_epoch_deadline(u64::MAX);
    store.set_fuel(100_000_000)?;
    let memory = Memory::new(&mut store, MemoryType::new(2, Some(128)))?;
    store.data_mut().memory = Some(memory);
    if store.data().limits.is_some() {
        store.limiter(|state| state.limits.as_mut().unwrap());
    }
    Ok(store)
}

fn instantiate_core(
    engine: &Engine,
    wat: &str,
    state: CoreState,
) -> wasmtime::Result<(Store<CoreState>, Instance)> {
    let module = Module::new(engine, wat)?;
    let mut store = core_store(engine, state)?;
    let mut linker = Linker::new(engine);
    let memory = store.data().memory.unwrap();
    linker.define(&mut store, "glia.data.v2", "memory", memory)?;
    linker.func_wrap(
        "glia.command.v2",
        "write",
        |mut caller: Caller<'_, CoreState>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
            caller.data_mut().write_calls += 1;
            if caller.data().force_gc {
                caller.as_context_mut().gc(None)?;
                caller.data_mut().gc_calls += 1;
            }
            if ptr < 0 || len < 0 {
                return Ok(1);
            }
            let Some(end) = (ptr as usize).checked_add(len as usize) else {
                return Ok(1);
            };
            let memory = caller.data().memory.unwrap();
            let data = memory.data(&caller);
            if end > data.len() {
                return Ok(1);
            }
            let bytes = data[ptr as usize..end].to_vec();
            if caller.data().fail_write {
                return Ok(1);
            }
            caller.data_mut().output.extend_from_slice(&bytes);
            Ok(0)
        },
    )?;
    linker.func_wrap(
        "glia.command.v2",
        "read",
        |mut caller: Caller<'_, CoreState>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
            if caller.data().fail_read {
                return Ok(-1);
            }
            if ptr < 0 || len < 0 {
                return Ok(-1);
            }
            let memory = caller.data().memory.unwrap();
            if (ptr as usize)
                .checked_add(len as usize)
                .is_none_or(|end| end > memory.data_size(&caller))
            {
                return Ok(-1);
            }
            let (pos, bytes) = {
                let state = caller.data();
                let remaining = state.input.len().saturating_sub(state.input_pos);
                let n = (len as usize).min(remaining);
                let bytes = state.input[state.input_pos..state.input_pos + n].to_vec();
                (state.input_pos + n, bytes)
            };
            memory.write(&mut caller, ptr as usize, &bytes)?;
            caller.data_mut().input_pos = pos;
            Ok(bytes.len() as i32)
        },
    )?;
    let instance = linker.instantiate(&mut store, &module)?;
    Ok((store, instance))
}

fn call_main(store: &mut Store<CoreState>, instance: &Instance) -> wasmtime::Result<i32> {
    let main = instance.get_typed_func::<(), i32>(&mut *store, "glia_main_v2")?;
    main.call(&mut *store, ())
}

#[test]
fn command_failure_identity_survives_callback_and_tail_transfer() {
    let source = r#"let visit n =
  let _ = perform IO::read_byte () in
  let _ = perform IO::write_string "v" in n
let visit_tail n = visit n
let main () =
  let _ = List::map visit_tail [1, 2] in perform IO::write_string "end""#;
    let text = list_wat(source);
    assert!(text.contains("return_call"));
    // Only the test copy exposes the internal tag. The ABI still reports
    // both uncaught failures as 1, even after reusing the same instance.
    let probe = text.replacen("(global $exit ", "(global $exit (export \"probe\") ", 1);
    let engine = wasm_engine().unwrap();
    let (mut store, instance) = instantiate_core(&engine, &probe, CoreState::default()).unwrap();
    let tag = instance.get_global(&mut store, "probe").unwrap();
    for (read, write, expected, attempts) in [
        (true, true, 1, 0),
        (false, true, 2, 1),
        (false, false, 0, 3),
    ] {
        let state = store.data_mut();
        state.fail_read = read;
        state.fail_write = write;
        state.write_calls = 0;
        assert_eq!(
            call_main(&mut store, &instance).unwrap(),
            i32::from(expected != 0)
        );
        assert_eq!(tag.get(&mut store).i32(), Some(expected));
        assert_eq!(store.data().write_calls, attempts);
    }
    assert_eq!(store.data().output, b"vvend");
}

async fn forced_gc_and_replacement() {
    let engine = wasm_engine().unwrap();
    let source = r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2, 3, 4, 5, 6, 7, 8] in
  let sum = List::fold (func acc x ->
    let _ = perform IO::write_string "g" in acc + x) 0 xs in
  let again = List::fold (func acc x -> acc + x) 0 xs in
  if sum == 44 && again == 44 then perform IO::write_string "Y" else perform IO::write_string "N""#;
    let text = list_wat(source);
    let (mut store, instance) = instantiate_core(
        &engine,
        &text,
        CoreState {
            force_gc: true,
            ..CoreState::default()
        },
    )
    .unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"ggggggggY");
    assert_eq!(store.data().gc_calls, 9);
    assert!(store.data().write_calls == 9);
    let forced_calls = store.data().gc_calls;
    let forced_writes = store.data().write_calls;
    let capacity = store.gc_heap_capacity();
    assert!(capacity > 0);
    store.gc(None).unwrap();
    eprintln!("managed forced_gc calls={forced_calls} writes={forced_writes} capacity={capacity}");

    let failure_source = r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2, 3] in
  let sum = List::fold (func acc x ->
    let _ = perform IO::write_string "f" in acc + x) 0 xs in
  if sum == 9 then perform IO::write_string "Y" else perform IO::write_string "N""#;
    let text = list_wat(failure_source);
    let (mut store, instance) = instantiate_core(
        &engine,
        &text,
        CoreState {
            force_gc: true,
            fail_write: true,
            ..CoreState::default()
        },
    )
    .unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 1);
    assert!(store.data().output.is_empty());
    assert_eq!(store.data().gc_calls, 1);
    assert_eq!(store.data().write_calls, 1);
    store.data_mut().fail_write = false;
    store.data_mut().output.clear();
    store.data_mut().gc_calls = 0;
    store.data_mut().write_calls = 0;
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"fffY");
    assert_eq!(store.data().gc_calls, 4);

    let read_source = r#"let main () =
  let _ = (1, 2) in
  match perform IO::read_byte () {
    case None -> perform IO::write_string "E"
    case Some b -> perform IO::write_byte b
  }"#;
    let text = compile(read_source);
    let (mut store, instance) = instantiate_core(
        &engine,
        &text,
        CoreState {
            fail_read: true,
            ..CoreState::default()
        },
    )
    .unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 1);
    assert!(store.data().output.is_empty());
    store.data_mut().fail_read = false;
    store.data_mut().input = b"Z".to_vec();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"Z");
    store.data_mut().output.clear();
    store.data_mut().input.clear();
    store.data_mut().input_pos = 0;
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"E");

    let mut source =
        String::from("let main () =\n  let acc = List::fold (func acc x ->\n    let next = [");
    for i in 0..64 {
        if i > 0 {
            source.push_str(", ");
        }
        source.push_str(&format!("x + {i}"));
    }
    source.push_str("] in\n    let _ = perform IO::write_string \"r\" in\n    next) [0] [");
    for x in 1..=64 {
        if x > 1 {
            source.push_str(", ");
        }
        source.push_str(&x.to_string());
    }
    source.push_str("] in\n  let total = List::fold (func acc x -> acc + x) 0 acc in\n");
    source.push_str("  if total == 6112 then perform IO::write_string \"Y\" else perform IO::write_string \"N\"\n");
    let text = list_wat(&source);
    let (mut store, instance) = instantiate_core(
        &engine,
        &text,
        CoreState {
            force_gc: true,
            ..CoreState::default()
        },
    )
    .unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    let mut expected = vec![b'r'; 64];
    expected.push(b'Y');
    assert_eq!(store.data().output, expected);
    assert_eq!(store.data().gc_calls, 65);
    store.gc(None).unwrap();
    let capacity = store.gc_heap_capacity();
    assert!(
        capacity <= 131_072,
        "sustained replacement grew GC heap to {capacity} bytes"
    );
    eprintln!(
        "managed sustained_replacement writes={} gc_calls={} capacity={capacity}",
        store.data().write_calls,
        store.data().gc_calls
    );
    drop(store);
}

struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    ready: Arc<Notify>,
}

impl AsyncWrite for Capture {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.bytes.lock().unwrap().extend_from_slice(buf);
        self.ready.notify_one();
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

async fn wait_for_output(bytes: &Arc<Mutex<Vec<u8>>>, ready: &Notify, len: usize) {
    loop {
        if bytes.lock().unwrap().len() >= len {
            return;
        }
        ready.notified().await;
    }
}

async fn component_suspension(
    p: &Pipeline<'_>,
    component: &[u8],
    prefix: &[u8],
    input: &[u8],
    expected: &[u8],
) {
    let engine = p.pool.runtime_engine();
    let image = Arc::new(cell::engine::compile_component(&engine.engine(), component).unwrap());
    let make = || {
        let (tx, rx) = duplex(64);
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let ready = Arc::new(Notify::new());
        let capture = Capture {
            bytes: Arc::clone(&bytes),
            ready: Arc::clone(&ready),
        };
        let (builder, handles) = Builder::ordinary(
            Program::Precompiled(image.clone()),
            rx,
            capture,
            tokio::io::sink(),
            crate::support::filesystem_ownership(),
        );
        let cleanup = builder.filesystem_completion();
        (
            tx,
            bytes,
            ready,
            builder.with_runtime_engine(engine.clone()),
            cleanup,
            handles,
        )
    };
    // Resume after a real P3 read suspension while managed roots are live.
    let (mut tx, bytes, ready, builder, cleanup, _handles) = make();
    let mut proc = builder.build().await.unwrap();
    let mut run = Box::pin(proc.run_status_borrowed(|| {}));
    {
        let written = wait_for_output(&bytes, &ready, prefix.len());
        tokio::pin!(written);
        tokio::select! {
            result = &mut run => panic!("guest completed before prefix: {result:?}"),
            () = &mut written => {},
        }
    }
    assert_eq!(&bytes.lock().unwrap()[..], prefix);
    assert!(
        timeout(Duration::from_millis(50), &mut run).await.is_err(),
        "guest did not suspend on read"
    );
    tx.write_all(input).await.unwrap();
    tx.shutdown().await.unwrap();
    assert_eq!(
        timeout(Duration::from_secs(5), &mut run)
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(&bytes.lock().unwrap()[..], expected);
    drop(run);
    drop(proc);
    cleanup.wait().await.unwrap();

    // Cancellation drops the single Store while the guest is suspended.
    let (_tx, bytes, ready, builder, cleanup, _handles) = make();
    let mut proc = builder.build().await.unwrap();
    let mut run = Box::pin(proc.run_status_borrowed(|| {}));
    {
        let written = wait_for_output(&bytes, &ready, prefix.len());
        tokio::pin!(written);
        tokio::select! {
            result = &mut run => panic!("guest completed before prefix: {result:?}"),
            () = &mut written => {},
        }
    }
    assert_eq!(&bytes.lock().unwrap()[..], prefix);
    assert!(
        timeout(Duration::from_millis(50), &mut run).await.is_err(),
        "guest did not suspend before cancellation"
    );
    drop(run);
    drop(proc);
    cleanup.wait().await.unwrap();
    assert_eq!(&bytes.lock().unwrap()[..], prefix);
}

struct SuspendState {
    memory: Option<Memory>,
    output: Vec<u8>,
    gc_calls: usize,
    force_gc: bool,
    release: Arc<Notify>,
    immediate: bool,
}

async fn instantiate_suspend(
    engine: &Engine,
    wat: &str,
) -> wasmtime::Result<(Store<SuspendState>, Instance)> {
    let module = Module::new(engine, wat)?;
    let mut store = Store::new(
        engine,
        SuspendState {
            memory: None,
            output: Vec::new(),
            gc_calls: 0,
            force_gc: true,
            release: Arc::new(Notify::new()),
            immediate: false,
        },
    );
    store.set_epoch_deadline(u64::MAX);
    store.set_fuel(100_000_000)?;
    let memory = Memory::new(&mut store, MemoryType::new(2, Some(128)))?;
    store.data_mut().memory = Some(memory);
    let mut linker = Linker::new(engine);
    linker.define(&mut store, "glia.data.v2", "memory", memory)?;
    linker.func_wrap(
        "glia.command.v2",
        "write",
        |mut caller: Caller<'_, SuspendState>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
            if ptr < 0 || len < 0 {
                return Ok(1);
            }
            let Some(end) = (ptr as usize).checked_add(len as usize) else {
                return Ok(1);
            };
            let memory = caller.data().memory.unwrap();
            let data = memory.data(&caller);
            if end > data.len() {
                return Ok(1);
            }
            let bytes = data[ptr as usize..end].to_vec();
            caller.data_mut().output.extend_from_slice(&bytes);
            Ok(0)
        },
    )?;
    linker.func_wrap_async(
        "glia.command.v2",
        "read",
        |mut caller: Caller<'_, SuspendState>, (ptr, len): (i32, i32)| {
            let gc = caller.data().force_gc;
            let immediate = caller.data().immediate;
            if gc {
                for _ in 0..3 {
                    caller.as_context_mut().gc(None).unwrap();
                    caller.data_mut().gc_calls += 1;
                }
            }
            let memory = caller.data().memory.unwrap();
            if ptr < 0 || len < 0 {
                return Box::new(async { wasmtime::Result::<i32>::Ok(-1) });
            }
            let Some(end) = (ptr as usize).checked_add(len as usize) else {
                return Box::new(async { wasmtime::Result::<i32>::Ok(-1) });
            };
            if end > memory.data_size(&caller) {
                return Box::new(async { wasmtime::Result::<i32>::Ok(-1) });
            }
            let byte = b"Z";
            let n = (len as usize).min(byte.len());
            if memory.write(&mut caller, ptr as usize, &byte[..n]).is_err() {
                return Box::new(async { wasmtime::Result::<i32>::Ok(-1) });
            }
            let release = Arc::clone(&caller.data().release);
            Box::new(async move {
                if !immediate {
                    release.notified().await;
                }
                wasmtime::Result::<i32>::Ok(n as i32)
            })
        },
    )?;
    let instance = linker.instantiate_async(&mut store, &module).await?;
    Ok((store, instance))
}

async fn async_suspension_and_cancellation() {
    let engine = wasm_engine().unwrap();
    let source = r#"let main () =
  let xs = List::map (func n ->
    let _ = perform IO::write_string "P" in
    match perform IO::read_byte () {
      case None -> n
      case Some b -> n + 1
    }) [1] in
  let total = List::fold (func acc n -> acc + n) 0 xs in
  if total == 2 then perform IO::write_string "Z" else perform IO::write_string "N""#;
    let text = list_wat(source);
    let (mut store, instance) = instantiate_suspend(&engine, &text).await.unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    let release = Arc::clone(&store.data().release);
    let mut call = Box::pin(main.call_async(&mut store, ()));
    let first = timeout(Duration::from_millis(30), &mut call).await;
    assert!(first.is_err(), "host read did not suspend");
    release.notify_one();
    assert_eq!(
        timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap(),
        0
    );
    assert_eq!(store.data().output, b"PZ");
    assert_eq!(store.data().gc_calls, 3);

    // Dropping a raw core call future cancels that activation; Store teardown
    // remains valid. This differs from P3 run_concurrent, which requires Store
    // drop to terminate the guest task.
    let (mut store, instance) = instantiate_suspend(&engine, &text).await.unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    let mut call = Box::pin(main.call_async(&mut store, ()));
    assert!(timeout(Duration::from_millis(30), &mut call).await.is_err());
    drop(call);
    store.gc_async(None).await.unwrap();
    assert_eq!(store.data().gc_calls, 3);
    store.data_mut().immediate = true;
    store.data_mut().force_gc = false;
    store.data_mut().output.clear();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    assert_eq!(main.call_async(&mut store, ()).await.unwrap(), 0);
    assert_eq!(store.data().output, b"PZ");
}

async fn exhaustion_and_limits() {
    let engine = wasm_engine().unwrap();
    let source = r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2, 3] in
  let _ = List::fold (func acc x -> acc + x) 0 xs in ()"#;
    let text = list_wat(source);
    let (mut store, instance) = instantiate_core(&engine, &text, CoreState::default()).unwrap();
    store.set_fuel(100).unwrap();
    let error = call_main(&mut store, &instance).unwrap_err();
    assert_eq!(
        error.downcast_ref::<Trap>(),
        Some(&Trap::OutOfFuel),
        "{error:#}"
    );
    store.set_fuel(1_000_000).unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);

    // Allocation failure under a Store limiter remains a trap and the Store
    // can still be used after resetting limits/fuel for a fresh call.
    let mut big = String::from("let main () = let xs = [");
    for i in 0..2048 {
        if i > 0 {
            big.push_str(", ");
        }
        big.push('1');
    }
    big.push_str("] in let _ = List::map (func x -> x + 1) xs in ()");
    let big_text = list_wat(&big);
    let limits = StoreLimitsBuilder::new()
        .memory_size(64 * 1024)
        .instances(1)
        .build();
    let (mut store, instance) = instantiate_core(
        &engine,
        &big_text,
        CoreState {
            limits: Some(limits),
            ..CoreState::default()
        },
    )
    .unwrap();
    let error = call_main(&mut store, &instance).unwrap_err();
    let chain = format!("{error:#}");
    assert!(
        chain.contains("GC heap out of memory") || chain.contains("allocation size too large"),
        "unexpected allocation failure: {chain}"
    );
    drop(store);
}

async fn run_concurrent_cancellation_reproducer() {
    // Pinned Wasmtime 48: dropping a `run_concurrent` future only drops the
    // host-side call handle. It does not cancel the suspended guest task or
    // release that task's GC roots; only dropping the Store tears it down.
    let wat = r#"(component
      (core func $yield (canon thread.yield))
      (core module $m
        (import "" "yield" (func $yield (result i32)))
        (type $s (struct (field i32)))
        (func (export "run")
          (local $s (ref null $s))
          (local.set $s (struct.new $s (i32.const 4660)))
          (loop $l
            (drop (call $yield))
            (br $l))))
      (core instance $i (instantiate $m (with "" (instance
        (export "yield" (func $yield))))))
      (func (export "run") async (canon lift (core func $i "run"))))"#;
    let engine = wasm_engine().unwrap();
    let component = Component::new(&engine, wat).unwrap();
    let linker = ComponentLinker::<()>::new(&engine);
    let mut store = Store::new(&engine, ());
    store.set_epoch_deadline(u64::MAX);
    store.set_fuel(100_000_000).unwrap();
    let instance = linker
        .instantiate_async(&mut store, &component)
        .await
        .unwrap();
    let run = instance
        .get_typed_func::<(), ()>(&mut store, "run")
        .unwrap();
    let baseline = store.concurrent_state_table_size();
    let call = run.start_call_concurrent(&mut store, ()).unwrap();
    let mut concurrent = Box::pin(
        store.run_concurrent(async move |access| run.finish_call_concurrent(access, call).await),
    );
    assert!(
        timeout(Duration::from_millis(50), &mut concurrent)
            .await
            .is_err(),
        "guest worker loop unexpectedly completed"
    );
    drop(concurrent);
    let retained = store.concurrent_state_table_size();
    assert!(
        retained > baseline,
        "dropping run_concurrent cancelled guest work: baseline {baseline}, retained {retained}"
    );
    store.gc(None).unwrap();
    assert!(store.concurrent_state_table_size() > baseline);
    // Store drop is the supported teardown path and must not panic or hang.
    drop(store);
}

pub(super) async fn test(p: &Pipeline<'_>) {
    run_concurrent_cancellation_reproducer().await;
    component_matrix(p).await;
    callback_failures(p).await;
    callback_failure_prefix().await;
    forced_gc_and_replacement().await;
    let (text, component) = build_source(
        p,
        r#"let main () =
  let xs = [1, 2, 3] in
  let _ = perform IO::write_string "wait" in
  match perform IO::read_byte () {
    case None -> let _ = perform IO::write_string "N" in ()
    case Some b ->
      let sum = match xs { case [a, c, d] -> a + c + d case _ -> 0 } in
      if sum == 6 then perform IO::write_byte b else let _ = perform IO::write_string "X" in ()
  }"#,
    )
    .await;
    verify(p, &text, &component).await;
    component_suspension(p, &component, b"wait", b"Z", b"waitZ").await;

    let recursive_suspend = r#"let rec hold n =
      let xs = [n, 1] in
      let v = if n == 0 then
        let _ = perform IO::write_string "ready" in
        match perform IO::read_byte () { case None -> 0 case Some b -> 1 }
      else hold (n - 1) in
      match xs { case [a, b] -> a + b + v case _ -> 0 }
    let main () = if hold 31 == 529 then perform IO::write_string "Y" else ()"#;
    let (text, component) = build_source(p, recursive_suspend).await;
    verify(p, &text, &component).await;
    component_suspension(p, &component, b"ready", b"Z", b"readyY").await;

    let callback_suspend = r#"let main () =
  let xs = List::map (func n ->
    let _ = perform IO::write_string "c" in
    match perform IO::read_byte () {
      case None -> n
      case Some b -> n + 1
    }) [1] in
  let total = List::fold (func acc n -> acc + n) 0 xs in
  if total == 2 then perform IO::write_string "Y" else perform IO::write_string "N""#;
    let (text, component) = build_list(p, callback_suspend).await;
    verify(p, &text, &component).await;
    component_suspension(p, &component, b"c", b"Z", b"cY").await;

    let fold_suspend = r#"let main () =
  let total = List::fold (func acc n ->
    let _ = perform IO::write_string "f" in
    let inc = match perform IO::read_byte () {
      case None -> 0
      case Some b -> 1
    } in
    acc + n + inc) 0 [1] in
  if total == 2 then perform IO::write_string "Y" else perform IO::write_string "N""#;
    let (text, component) = build_list(p, fold_suspend).await;
    verify(p, &text, &component).await;
    component_suspension(p, &component, b"f", b"Z", b"fY").await;
    async_suspension_and_cancellation().await;
    exhaustion_and_limits().await;
}

#[test]
fn algebraic_commands_preserve_field_order_and_first_match() {
    let engine = wasm_engine().unwrap();
    let source = r#"type tree<'a> { Empty Leaf 'a Branch (tree<'a>, tree<'a>) }
        let choose t = match t {
            case Branch (Leaf (x,_,_,_), Empty) -> x
            case Branch (_,_) -> 0
            case _ -> 1
        }
        let mark text = perform IO::write_string text
        let main () =
          let t = Branch (Leaf (42, mark "a", mark "b", true), Empty) in
          if choose t == 42 then mark "Y" else mark "N""#;
    let text = ordinary_wat(source);
    let (mut store, instance) = instantiate_core(
        &engine,
        &text,
        CoreState {
            force_gc: true,
            ..CoreState::default()
        },
    )
    .unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"abY");
    store.data_mut().fail_write = true;
    store.data_mut().write_calls = 0;
    assert_eq!(call_main(&mut store, &instance).unwrap(), 1);
    assert_eq!(store.data().write_calls, 1);
    store.data_mut().fail_write = false;
    store.data_mut().output.clear();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"abY");
}

#[test]
fn algebraic_commands_project_wide_fields_and_skip_inactive_payloads() {
    let engine = wasm_engine().unwrap();
    let values = "0,".repeat(1023);
    let binders = "_,".repeat(1023);
    let source = format!(
        r#"type flag {{ Off On i32 }}
        let select v = match v {{ case On n -> n case Off -> 42 }}
        let main () =
          let ({binders}last) = ({values}"ok") in
          if select Off == 42 then perform IO::write_string last else ()"#
    );
    let text = ordinary_wat(&source);
    let (mut store, instance) = instantiate_core(&engine, &text, CoreState::default()).unwrap();
    assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
    assert_eq!(store.data().output, b"ok");
}

#[test]
fn algebraic_commands_share_each_ground_fork() {
    let engine = wasm_engine().unwrap();
    for local in [false, true] {
        let measure = |depth: usize| {
            let mut source =
                String::from("type tree<'a> { Empty Leaf 'a Fork (tree<'a>, tree<'a>) } ");
            if local {
                source.push_str("let main () = ");
            }
            let sep = if local { " in " } else { " " };
            source.push_str("let t0 = Empty");
            source.push_str(sep);
            for n in 1..=depth {
                let prev = n - 1;
                source.push_str(&format!("let t{n} = Fork (t{prev}, t{prev}){sep}"));
            }
            if !local {
                source.push_str("let main () = ");
            }
            source.push_str(&format!("let _ = Fork (Leaf 1, t{depth}) in ()"));
            let text = ordinary_wat(&source);
            let (mut store, instance) =
                instantiate_core(&engine, &text, CoreState::default()).unwrap();
            let initial = store.get_fuel().unwrap();
            assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
            let fuel = initial - store.get_fuel().unwrap();
            eprintln!("depth={depth} local={local} fuel={fuel}");
            fuel
        };
        assert!(measure(24) < 3 * measure(12));
    }
}

#[test]
fn algebraic_commands_share_pairs_of_forks() {
    let engine = wasm_engine().unwrap();
    let measure = |depth: usize| {
        let mut source = String::from(
            "type tree<'a> { Empty Leaf 'a Fork (tree<'a>, tree<'a>) } let p0 = (Empty, Empty) ",
        );
        for n in 1..=depth {
            let prev = n - 1;
            source.push_str(&format!("let p{n} = (Fork p{prev}, Fork p{prev}) "));
        }
        source.push_str(&format!(
            "let main () = let _ = Fork (Leaf 1, Fork p{depth}) in ()"
        ));
        let text = ordinary_wat(&source);
        let (mut store, instance) = instantiate_core(&engine, &text, CoreState::default()).unwrap();
        let initial = store.get_fuel().unwrap();
        assert_eq!(call_main(&mut store, &instance).unwrap(), 0);
        let fuel = initial - store.get_fuel().unwrap();
        eprintln!("pair depth={depth} fuel={fuel}");
        fuel
    };
    assert!(measure(24) < 3 * measure(12));
}
