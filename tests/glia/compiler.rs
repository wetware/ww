use cell::engine::wasm_engine;
use glia_frontend::{
    analysis::{
        analyze_with_ordinary, analyze_with_pinned, analyze_with_planning, OperationDeclaration,
        OperationKind, OrdinaryDeclaration, OrdinaryKind, PinnedDeclaration, PinnedKind, Prelude,
        Retention,
    },
    command::{core_wat, Limits, SpecializationLimits, STAGE_LIMIT},
    types::{Origin, Planning},
};
use std::sync::OnceLock;
use wasmtime::{AsContextMut, Caller, Engine, Linker, Memory, MemoryType, Module, Store};

const PLAN: SpecializationLimits = SpecializationLimits {
    bodies: 4096,
    pending: 16384,
    operations: 65536,
    calls: 32768,
    bytes: 8 << 20,
};
const EMIT: Limits = Limits {
    functions: 4097,
    operations: 65536,
    locals: 8192,
    scratch_bytes: 1 << 20,
    output_bytes: STAGE_LIMIT,
};

const IO: &str = "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\noperation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\noperation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}";
const ORD: &str = "Byte::of_i32\nByte::to_i32\nOption::fold";
const LIST_PRELUDE: &str = concat!(
    include_str!("../../glia/frontend/tests/fixtures/collections/preludes/collections.prelude"),
    "operation IO::read_byte : unit -> Option Byte !{input,suspend,fail(ReadError)}\n",
    "operation IO::write_byte : Byte -> unit !{output,suspend,fail(WriteError)}\n",
    "operation IO::write_string : string -> unit !{output,suspend,fail(WriteError)}\n"
);
const SCHEMES: &str =
    include_str!("../../glia/frontend/tests/fixtures/collections/preludes/collections.schemes.tsv");

fn list_contracts() -> &'static [OperationDeclaration] {
    static CONTRACTS: OnceLock<Vec<OperationDeclaration>> = OnceLock::new();
    CONTRACTS.get_or_init(|| {
        [
            ("IO::read_byte", OperationKind::ReadByte),
            ("IO::write_byte", OperationKind::WriteByte),
            ("IO::write_string", OperationKind::WriteString),
        ]
        .into_iter()
        .map(|(name, kind)| {
            let start = LIST_PRELUDE.find(name).unwrap();
            OperationDeclaration {
                kind,
                origin: Origin {
                    source: 9,
                    span: start..start + name.len(),
                },
            }
        })
        .collect()
    })
}

fn byte_profile() -> (Prelude<'static>, Vec<OrdinaryDeclaration>) {
    static CONTRACTS: [OperationDeclaration; 3] = [
        OperationDeclaration {
            kind: OperationKind::ReadByte,
            origin: Origin {
                source: 4,
                span: 10..23,
            },
        },
        OperationDeclaration {
            kind: OperationKind::WriteByte,
            origin: Origin {
                source: 4,
                span: 89..103,
            },
        },
        OperationDeclaration {
            kind: OperationKind::WriteString,
            origin: Origin {
                source: 4,
                span: 164..180,
            },
        },
    ];
    let declarations = [
        ("Byte::of_i32", OrdinaryKind::ByteOfI32),
        ("Byte::to_i32", OrdinaryKind::ByteToI32),
        ("Option::fold", OrdinaryKind::OptionFold),
    ]
    .into_iter()
    .map(|(name, kind)| {
        let start = ORD.find(name).unwrap();
        OrdinaryDeclaration {
            kind,
            origin: Origin {
                source: 3,
                span: start..start + name.len(),
            },
        }
    })
    .collect();
    (
        Prelude {
            source: IO,
            revision: 4,
            contracts: &CONTRACTS,
        },
        declarations,
    )
}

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

fn compile(source: &str, profile: &str) -> String {
    let mut work = 10_000_000;
    let analysis = match profile {
        "plain" => analyze_with_planning(source, 1, &mut work, Planning::Guarded).unwrap(),
        "byte" => {
            let (prelude, ordinary) = byte_profile();
            analyze_with_ordinary(
                source,
                1,
                Some(prelude),
                &ordinary,
                &mut work,
                Planning::Guarded,
                Retention::Conservative,
            )
            .unwrap()
        }
        "list" => {
            let declarations = list_declarations();
            analyze_with_pinned(
                source,
                1,
                Some(Prelude {
                    source: LIST_PRELUDE,
                    revision: 9,
                    contracts: list_contracts(),
                }),
                &declarations,
                &mut work,
                Planning::Guarded,
                Retention::Conservative,
            )
            .unwrap()
        }
        _ => unreachable!(),
    };
    let mut lower = 10_000_000;
    core_wat(&analysis, &mut lower, PLAN, EMIT).unwrap()
}

#[derive(Default)]
struct State {
    memory: Option<Memory>,
    input: Vec<u8>,
    input_pos: usize,
    output: Vec<u8>,
    fail_write: bool,
    fail_read: bool,
    force_gc: bool,
    gc_calls: usize,
}

fn instantiate(
    engine: &Engine,
    wat: &str,
    state: State,
) -> (
    Store<State>,
    wasmtime::Instance,
    wasmtime::TypedFunc<(), i32>,
) {
    let module = Module::new(engine, wat).unwrap();
    let mut store = Store::new(engine, state);
    store.set_fuel(100_000_000).unwrap();
    store.set_epoch_deadline(u64::MAX);
    let memory = Memory::new(&mut store, MemoryType::new(2, Some(128))).unwrap();
    store.data_mut().memory = Some(memory);
    let mut linker = Linker::new(engine);
    linker
        .define(&mut store, "glia.data.v2", "memory", memory)
        .unwrap();
    linker
        .func_wrap(
            "glia.command.v2",
            "write",
            |mut caller: Caller<'_, State>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
                if caller.data().force_gc {
                    caller.as_context_mut().gc(None)?;
                    caller.data_mut().gc_calls += 1;
                }
                if caller.data().fail_write || ptr < 0 || len < 0 {
                    return Ok(1);
                }
                let memory = caller.data().memory.unwrap();
                let data = memory.data(&caller);
                let Some(end) = (ptr as usize).checked_add(len as usize) else {
                    return Ok(1);
                };
                if end > data.len() {
                    return Ok(1);
                }
                let bytes = data[ptr as usize..end].to_vec();
                caller.data_mut().output.extend_from_slice(&bytes);
                Ok(0)
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "glia.command.v2",
            "read",
            |mut caller: Caller<'_, State>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
                if caller.data().fail_read || ptr < 0 || len < 0 {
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
        )
        .unwrap();
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    (store, instance, main)
}

fn run(
    engine: &Engine,
    wat: &str,
    input: &[u8],
    fail_write: bool,
    fail_read: bool,
    force_gc: bool,
) -> (i32, Vec<u8>, usize, usize) {
    let (mut store, _, main) = instantiate(
        engine,
        wat,
        State {
            input: input.to_vec(),
            fail_write,
            fail_read,
            force_gc,
            ..State::default()
        },
    );
    let status = main.call(&mut store, ()).unwrap();
    let gc_calls = store.data().gc_calls;
    let output = store.data().output.clone();
    store.gc(None).unwrap();
    let capacity = store.gc_heap_capacity();
    (status, output, gc_calls, capacity)
}

#[test]
fn executes_scalar_byte_string_and_managed_programs() {
    let engine = wasm_engine().unwrap();
    type Case<'a> = (&'a str, &'a str, &'a str, &'a [u8], &'a [u8]);
    let cases: &[Case<'_>] = &[
        ("unit", "let main () = ()", "plain", b"", b""),
        (
            "scalar_call",
            "let inc x = x + 1 let main () = if inc 41 == 42 then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "scalar_capture",
            "let x = 41 let main () = if x + 1 == 42 then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "multi_param",
            "let add x y = x + y let main () = if add 1 2 == 3 then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "pipe",
            "let inc x = x + 1 let main () = if (1 | inc) == 2 then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "if_short",
            "let main () = if 1 == 1 && (2 < 3 || false) then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "string_io",
            "let main () = perform IO::write_string \"hi\"",
            "byte",
            b"",
            b"hi",
        ),
        (
            "byte_fold",
            "let main () = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65)",
            "byte",
            b"",
            b"A",
        ),
        (
            "byte_read_fold",
            "let main () = Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())",
            "byte",
            b"AB",
            b"A",
        ),
        (
            "effectful_helper",
            "let write x = let _ = x in perform IO::write_string \"x\" let main () = let _ = write 0 in ()",
            "byte",
            b"",
            b"x",
        ),
        (
            "pair_destructure",
            "let main () = let p = (1, ()) in let (a, _) = p in if a == 1 then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "option_match",
            "let main () = match Some 1 { case Some n -> if n == 1 then () else perform IO::write_string \"bad\" case None -> perform IO::write_string \"none\" }",
            "byte",
            b"",
            b"",
        ),
        (
            "list_map_fold",
            "let main () = let xs = List::map (func x -> x + 1) [1, 2] in let s = List::fold (func acc x -> acc + x) 0 xs in if s == 5 then perform IO::write_string \"ok\" else perform IO::write_string \"bad\"",
            "list",
            b"",
            b"ok",
        ),
        (
            "option_fold_capture",
            "let main () = let k = 1 in let r = Option::fold 0 (func x -> x + k) (Some 2) in if r == 3 then () else perform IO::write_string \"bad\"",
            "byte",
            b"",
            b"",
        ),
        (
            "list_sharing",
            r#"let main () =
  let tail = [2, 3] in
  let xs = [1, ..tail] in
  let r = match xs {
    case [x, ..rest] -> match rest { case [y, z] -> x * 100 + y * 10 + z case _ -> 0 }
    case [] -> 0
  } in
  if r == 123 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "list",
            b"",
            b"Y",
        ),
        (
            "empty_poly",
            r#"let empty = []
let none = None
let main () =
  let xs = List::map (func x -> x + 1) empty in
  let n = List::fold (func acc x -> acc + x) 0 xs in
  let s = match none { case Some v -> v case None -> "" } in
  if n == 0 && s == "" then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "list",
            b"",
            b"Y",
        ),
        (
            "nested_lists_pairs",
            r#"let main () =
  let ps = [(1, 2), (3, 4)] in
  let total = List::fold (func acc p ->
    match p { case (a, b) -> acc + a + b }) 0 ps in
  let rows = [[1, 2], [3]] in
  let sums = List::map (func row -> List::fold (func acc x -> acc + x) 0 row) rows in
  let nested = List::fold (func acc x -> acc + x) 0 sums in
  if total == 10 && nested == 6 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "list",
            b"",
            b"Y",
        ),
        (
            "callback_construction",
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
            "list",
            b"",
            b"bdslffY",
        ),
        (
            "poly_helper",
            r#"let same xs = List::map (func x -> x) xs
let main () =
  let ints = same [1, 2] in
  let words = same ["a", "b"] in
  let total = List::fold (func acc n -> acc + n) 0 ints in
  let _ = List::fold (func acc s ->
    let _ = perform IO::write_string s in acc) () words in
  if total == 3 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "list",
            b"",
            b"abY",
        ),
        (
            "ordinary_alias_calls",
            r#"let fold = Option::fold
let of = Byte::of_i32
let to = Byte::to_i32
let main () =
  let n = fold 0 (func b -> to b) (of 65) in
  if n == 65 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "byte",
            b"",
            b"Y",
        ),
        (
            "option_fold_text",
            r#"let main () =
  let r = Option::fold "none" (func n -> "some") (Some 1) in
  let q = Option::fold "none" (func n -> "some") (if false then Some 1 else None) in
  if r == "some" && q == "none" then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "byte",
            b"",
            b"Y",
        ),
        (
            "option_fold_capture_text",
            r#"let main () =
  let k = "k" in
  let r = Option::fold "none" (func n -> let _ = perform IO::write_string k in if n == 1 then "a" else "b") (Some 1) in
  let q = Option::fold "none" (func n -> "x") (if false then Some 1 else None) in
  if r == "a" && q == "none" then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "byte",
            b"",
            b"kY",
        ),
        (
            "managed_pipe",
            r#"let keep x = let _ = perform IO::write_string "p" in x
let main () =
  let p = (7, "z") | keep in
  let (a, b) = p in
  if a == 7 then perform IO::write_string b else ()"#,
            "byte",
            b"",
            b"pz",
        ),
        (
            "match_text_nested",
            r#"let main () =
  let s = match (true, Some (3, "q")) {
    case (true, Some (n, t)) ->
      let q = match false { case true -> "bad" case false -> t } in
      if n == 3 then q else "x"
    case _ -> "y"
  } in
  if s == "q" then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "byte",
            b"",
            b"Y",
        ),
        (
            "literal_function_binding",
            r#"let id = (func x -> x)
let main () = if id 42 == 42 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "byte",
            b"",
            b"Y",
        ),
        (
            "control_effect_order",
            r#"let mark n = let _ = perform IO::write_string n in n
let main () =
  let a = if 1 + 2 * 3 == 7 && (mark "a" == "a" || mark "b" == "b") then mark "t" else mark "f" in
  let _ = a in
  let r =
    (let _ = perform IO::write_string "I" in 10)
      | (let _ = perform IO::write_string "A" in
         func x -> let _ = perform IO::write_string "a" in x + 1)
      | (let _ = perform IO::write_string "B" in
         func x -> let _ = perform IO::write_string "b" in x * 2) in
  let _ = r in ()"#,
            "byte",
            b"",
            b"atIAaBb",
        ),
        (
            "byte_to_i32",
            r#"let main () =
  let yes = Option::fold 0 (func b -> Byte::to_i32 b) (Byte::of_i32 255) in
  let no = Option::fold 0 (func b -> Byte::to_i32 b) (Byte::of_i32 256) in
  let neg = Option::fold 0 (func b -> Byte::to_i32 b) (Byte::of_i32 (-1)) in
  if yes == 255 && no == 0 && neg == 0 then perform IO::write_string "Y" else perform IO::write_string "N""#,
            "byte",
            b"",
            b"Y",
        ),
    ];
    for (name, src, profile, input, expected) in cases {
        let wat = compile(src, profile);
        let (status, output, _, _) = run(&engine, &wat, input, false, false, false);
        assert_eq!(status, 0, "{name}");
        assert_eq!(output, *expected, "{name}");
    }
}

#[test]
fn propagates_failures_retries_cleanly_and_preserves_gc_roots() {
    let engine = wasm_engine().unwrap();
    let byte = compile(
        "let main () = Option::fold () (func b -> perform IO::write_byte b) (Byte::of_i32 65)",
        "byte",
    );
    let (status, output, _, _) = run(&engine, &byte, b"", true, false, false);
    assert_eq!((status, output.as_slice()), (1, b"".as_slice()));
    let read = compile(
        "let main () = Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())",
        "byte",
    );
    let (status, output, _, _) = run(&engine, &read, b"AB", false, true, false);
    assert_eq!((status, output.as_slice()), (1, b"".as_slice()));

    let order = compile(
        r#"let main () =
  let _ = (1, 2) in
  let r = Option::fold
    (let _ = perform IO::write_string "d" in 5)
    (let _ = perform IO::write_string "c" in
     func n -> let _ = perform IO::write_string "s" in n + 1)
    (let _ = perform IO::write_string "o" in
     if false then Some 1 else None) in
  if r == 5 then perform IO::write_string "Y" else perform IO::write_string "N""#,
        "byte",
    );
    let (status, output, _, _) = run(&engine, &order, b"", false, false, false);
    assert_eq!((status, output.as_slice()), (0, b"dcoY".as_slice()));

    let callback = compile(
        r#"let visit n =
  let _ = perform IO::write_string "v" in
  if n == 2 then
    let _ = perform IO::read_byte () in n
  else n
let main () =
  let _ = List::map visit [1, 2, 3] in ()"#,
        "list",
    );
    let (status, output, _, _) = run(&engine, &callback, b"", false, true, false);
    assert_eq!((status, output.as_slice()), (1, b"vv".as_slice()));
    let (status, output, _, _) = run(&engine, &callback, b"", false, false, false);
    assert_eq!((status, output.as_slice()), (0, b"vvv".as_slice()));

    let managed = compile(
        r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2, 3, 4, 5, 6, 7, 8] in
  let sum = List::fold (func acc x ->
    let _ = perform IO::write_string "g" in acc + x) 0 xs in
  let again = List::fold (func acc x -> acc + x) 0 xs in
  if sum == 44 && again == 44 then perform IO::write_string "Y" else perform IO::write_string "N""#,
        "list",
    );
    let (status, output, gc_calls, capacity) = run(&engine, &managed, b"", false, false, true);
    assert_eq!((status, output.as_slice()), (0, b"ggggggggY".as_slice()));
    assert_eq!(gc_calls, 9);
    assert!(capacity > 0);

    let mixed = compile(
        r#"let pair = (1,"z")
let say s = let _ = perform IO::write_string s in 1
let main () =
 let visit n =
    let (a,t) = pair in
    let x = say t in
    let q = perform IO::read_byte () in
    Option::fold (n+a) (func b -> let _ = perform IO::write_byte b in x + n + a) q
 in
 let n = (say "a") | visit in
 if n == 3 && true then perform IO::write_string "Y" else perform IO::write_string "N""#,
        "byte",
    );
    let (status, output, gc_calls, _) = run(&engine, &mixed, b"M", false, false, true);
    assert_eq!((status, output.as_slice()), (0, b"azMY".as_slice()));
    assert!(gc_calls > 0);
    let (status, output, _, _) = run(&engine, &mixed, b"", false, true, true);
    assert_eq!((status, output.as_slice()), (1, b"az".as_slice()));

    let failure_source = r#"let main () =
  let xs = List::map (func x -> x + 1) [1, 2, 3] in
  let sum = List::fold (func acc x ->
    let _ = perform IO::write_string "f" in acc + x) 0 xs in
  if sum == 9 then perform IO::write_string "Y" else perform IO::write_string "N""#;
    let text = compile(failure_source, "list");
    let (mut store, _, main) = instantiate(
        &engine,
        &text,
        State {
            force_gc: true,
            fail_write: true,
            ..State::default()
        },
    );
    assert_eq!(main.call(&mut store, ()).unwrap(), 1);
    assert!(store.data().output.is_empty());
    assert!(store.data().gc_calls > 0);
    store.data_mut().fail_write = false;
    store.data_mut().output.clear();
    store.data_mut().gc_calls = 0;
    assert_eq!(main.call(&mut store, ()).unwrap(), 0);
    assert_eq!(store.data().output.as_slice(), b"fffY");
    assert_eq!(store.data().gc_calls, 4);
}

#[test]
fn read_cursor_resets_between_invocations_and_is_shared_within_one() {
    let engine = wasm_engine().unwrap();
    let main_source = "let main () = Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())";
    let wat = compile(main_source, "byte");
    for fail_first in [false, true] {
        let (mut store, _, main) = instantiate(
            &engine,
            &wat,
            State {
                input: b"AB".to_vec(),
                fail_write: fail_first,
                ..State::default()
            },
        );
        let status = main.call(&mut store, ()).unwrap();
        if fail_first {
            assert_eq!(status, 1);
            assert!(store.data().output.is_empty());
        } else {
            assert_eq!(status, 0);
            assert_eq!(store.data().output.as_slice(), b"A");
        }
        assert_eq!(store.data().input_pos, 2);
        store.data_mut().fail_write = false;
        store.data_mut().input = b"Z".to_vec();
        store.data_mut().input_pos = 0;
        store.data_mut().output.clear();
        assert_eq!(main.call(&mut store, ()).unwrap(), 0);
        assert_eq!(store.data().output.as_slice(), b"Z");
        assert_eq!(store.data().input_pos, 1);
    }

    let init_source = "let _ = Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ()) \
        let main () = Option::fold () (func b -> perform IO::write_byte b) (perform IO::read_byte ())";
    let wat = compile(init_source, "byte");
    for fail_first in [false, true] {
        let (mut store, _, main) = instantiate(
            &engine,
            &wat,
            State {
                input: b"AB".to_vec(),
                fail_write: fail_first,
                ..State::default()
            },
        );
        let status = main.call(&mut store, ()).unwrap();
        let expected_status = i32::from(fail_first);
        assert_eq!(status, expected_status);
        if fail_first {
            assert!(store.data().output.is_empty());
        } else {
            assert_eq!(store.data().output.as_slice(), b"AB");
        }
        assert_eq!(store.data().input_pos, 2);
        store.data_mut().fail_write = false;
        store.data_mut().input = b"CD".to_vec();
        store.data_mut().input_pos = 0;
        store.data_mut().output.clear();
        assert_eq!(main.call(&mut store, ()).unwrap(), 0);
        assert_eq!(store.data().output.as_slice(), b"CD");
        assert_eq!(store.data().input_pos, 2);
    }
}

#[test]
fn closed_collection_callback_failed_read_stops_helpers() {
    let engine = wasm_engine().unwrap();
    let mut failures = Vec::new();
    for (name, source) in [
        (
            "map",
            r#"let visit n = let _ = perform IO::read_byte () in n
let helper () = let _ = List::map visit [1] in ()
let main () = let _ = helper () in perform IO::write_string "after""#,
        ),
        (
            "fold",
            r#"let helper () = let _ = List::fold (func a n -> let _ = perform IO::read_byte () in a + n) 0 [1] in ()
let main () = let _ = helper () in perform IO::write_string "after""#,
        ),
    ] {
        let wat = compile(source, "list");
        let (status, output, _, _) = run(&engine, &wat, b"M", false, true, false);
        if status != 1 || !output.is_empty() {
            failures.push(format!("{name}: status {status} output {output:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "failed-read closed callback helper regressions: {failures:?}"
    );
}

#[test]
fn closed_collection_callback_success_empty_write_and_nested_helpers() {
    let engine = wasm_engine().unwrap();
    let check = |name: &str,
                 source: &str,
                 input: &[u8],
                 fail_write: bool,
                 fail_read: bool,
                 expected_status: i32,
                 expected_output: &[u8]| {
        let wat = compile(source, "list");
        let (status, output, _, _) = run(&engine, &wat, input, fail_write, fail_read, false);
        assert_eq!(status, expected_status, "{name}");
        assert_eq!(output.as_slice(), expected_output, "{name}");
    };

    let read_map = r#"let visit n = let _ = perform IO::read_byte () in n
let helper () = let _ = List::map visit [1] in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    let read_fold = r#"let helper () = let _ = List::fold (func a n -> let _ = perform IO::read_byte () in a + n) 0 [1] in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    check(
        "read map success",
        read_map,
        b"M",
        false,
        false,
        0,
        b"after",
    );
    check(
        "read fold success",
        read_fold,
        b"M",
        false,
        false,
        0,
        b"after",
    );

    let write_map = r#"let visit n = let _ = perform IO::write_string "cb" in n
let helper () = let _ = List::map visit [1] in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    let write_fold = r#"let helper () = let _ = List::fold (func a n -> let _ = perform IO::write_string "cb" in a + n) 0 [1] in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    check(
        "write map success",
        write_map,
        b"",
        false,
        false,
        0,
        b"cbafter",
    );
    check(
        "write fold success",
        write_fold,
        b"",
        false,
        false,
        0,
        b"cbafter",
    );
    check("write map failure", write_map, b"", true, false, 1, b"");
    check("write fold failure", write_fold, b"", true, false, 1, b"");

    let empty_map = r#"let helper () = let _ = List::map (func n -> let _ = perform IO::read_byte () in n + 1) [] in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    let empty_fold = r#"let helper () = let _ = List::fold (func a n -> let _ = perform IO::read_byte () in a + n) 0 [] in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    check("empty map", empty_map, b"", false, true, 0, b"after");
    check("empty fold", empty_fold, b"", false, true, 0, b"after");

    let nested_map = r#"let visit n = let _ = perform IO::read_byte () in n
let leaf () = let _ = List::map visit [1] in ()
let middle () = let _ = leaf () in ()
let main () = let _ = middle () in perform IO::write_string "after""#;
    let nested_fold = r#"let leaf () = let _ = List::fold (func a n -> let _ = perform IO::read_byte () in a + n) 0 [1] in ()
let middle () = let _ = leaf () in ()
let main () = let _ = middle () in perform IO::write_string "after""#;
    check(
        "nested map success",
        nested_map,
        b"M",
        false,
        false,
        0,
        b"after",
    );
    check(
        "nested fold success",
        nested_fold,
        b"M",
        false,
        false,
        0,
        b"after",
    );
    check("nested map failure", nested_map, b"M", false, true, 1, b"");
    check(
        "nested fold failure",
        nested_fold,
        b"M",
        false,
        true,
        1,
        b"",
    );

    let option_fold = r#"let visit n = let _ = perform IO::read_byte () in n
let helper () = let _ = Option::fold 0 visit (Some 1) in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    let pipe = r#"let visit n = let _ = perform IO::read_byte () in n
let helper () = let _ = 1 | visit in ()
let main () = let _ = helper () in perform IO::write_string "after""#;
    for (name, source) in [("option fold", option_fold), ("pipe", pipe)] {
        let wat = compile(source, "byte");
        let (status, output, _, _) = run(&engine, &wat, b"M", false, true, false);
        assert_eq!((status, output.as_slice()), (1, b"".as_slice()), "{name}");
        let (status, output, _, _) = run(&engine, &wat, b"M", false, false, false);
        assert_eq!(
            (status, output.as_slice()),
            (0, b"after".as_slice()),
            "{name}"
        );
    }
}

#[test]
fn recursion_preserves_results_and_bounds_tail_stack_use() {
    let engine = wasm_engine().unwrap();
    let sum = compile(
        r#"let rec sum n = if n == 0 then 0 else n + sum (n - 1)
        let main () = if sum 100 == 5050 then perform IO::write_string "sum" else ()"#,
        "byte",
    );
    assert_eq!(run(&engine, &sum, b"", false, false, false).1, b"sum");
    let mutual = compile(
        r#"let main () =
          let answer = "even" in
          let rec even n = if n == 0 then answer else odd (n - 1)
          and odd n = if n == 0 then "odd" else even (n - 1) in
          let answer = "wrong" in perform IO::write_string (even 100000)"#,
        "byte",
    );
    assert_eq!(mutual.matches("return_call ").count(), 2);
    assert_eq!(run(&engine, &mutual, b"", false, false, false).1, b"even");
    let (mut store, _, main) = instantiate(&engine, &mutual, State::default());
    store.set_fuel(1000).unwrap();
    let err = main.call(&mut store, ()).unwrap_err();
    assert_eq!(
        err.downcast_ref::<wasmtime::Trap>(),
        Some(&wasmtime::Trap::OutOfFuel)
    );
    assert!(store.data().output.is_empty());
}

#[test]
fn recursive_read_to_eof_and_failure_stop_at_the_call() {
    let engine = wasm_engine().unwrap();
    let text = compile(
        r#"let rec consume () =
          match perform IO::read_byte () {
            case None -> ()
            case Some b -> consume ()
          }
        let main () = let _ = consume () in perform IO::write_string "done""#,
        "byte",
    );
    assert!(text.contains("return_call "));
    let input = vec![42; 100000];
    for fail_read in [false, true] {
        let (mut store, _, main) = instantiate(
            &engine,
            &text,
            State {
                input: input.clone(),
                fail_read,
                ..State::default()
            },
        );
        assert_eq!(main.call(&mut store, ()).unwrap(), i32::from(fail_read));
        assert_eq!(
            store.data().input_pos,
            if fail_read { 0 } else { input.len() }
        );
        assert_eq!(
            store.data().output,
            if fail_read { b"".as_slice() } else { b"done" }
        );
    }
}

#[test]
fn recursive_traversal_specializes_each_callback_and_retains_managed_values() {
    let engine = wasm_engine().unwrap();
    let text = compile(
        r#"let rec walk f xs =
          match xs {
            case [] -> ()
            case [n, ..rest] -> let _ = f n in walk f rest
          }
        let quiet n = let _ = n + 1 in ()
        let loud n = perform IO::write_string (if n == 1 then "a" else "b")
        let main () =
          let _ = walk quiet [1, 2, 3] in
          let _ = walk loud [1, 2] in
          perform IO::write_string "end""#,
        "byte",
    );
    let (status, out, gc, _) = run(&engine, &text, b"", false, false, true);
    assert_eq!((status, out.as_slice(), gc), (0, b"abend".as_slice(), 3));
    let (status, out, gc, _) = run(&engine, &text, b"", true, false, true);
    assert_eq!((status, out.len(), gc), (1, 0, 1));
}
