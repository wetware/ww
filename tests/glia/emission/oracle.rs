//! Test-only observation of a separate copy of the emitted text. Expectations
//! come from the source fixtures. The checker knows nothing about the plan.
use std::fmt::Write;
use wasmparser::{ExternalKind, Operator, Parser, Payload, ValType, Validator};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Enter(usize, Option<i32>),
    Leave(usize, Option<i32>),
}
use Event::*;

pub type Signature = (bool, bool);
pub const UNIT: Signature = (false, false);
pub const ID: Signature = (true, true);
pub const ONE: Signature = (false, true);
pub const CONSUME: Signature = (true, false);

// A counter at fallthrough is sufficient only after ruling out all early
// exits, branches and other instructions outside the emitted subset.
pub fn inspect(text: &str, signatures: &[Signature]) -> Vec<u32> {
    let binary = wat::parse_str(text).unwrap();
    Validator::new().validate_all(&binary).unwrap();
    let mut types = Vec::new();
    let mut functions = Vec::new();
    let mut calls = Vec::new();
    let mut exports = Vec::new();
    let mut bodies = 0;
    for payload in Parser::new(0).parse_all(&binary) {
        match payload.unwrap() {
            Payload::Version { .. } | Payload::CodeSectionStart { .. } | Payload::End(_) => {}
            Payload::TypeSection(s) => {
                for t in s.into_iter_err_on_gc_types() {
                    let t = t.unwrap();
                    let scalar = |a: &[ValType]| match a {
                        [] => false,
                        [ValType::I32] => true,
                        _ => panic!("invalid signature"),
                    };
                    types.push((scalar(t.params()), scalar(t.results())));
                }
            }
            Payload::FunctionSection(s) => {
                for f in s {
                    functions.push(types[f.unwrap() as usize]);
                }
            }
            Payload::ExportSection(s) => {
                for e in s {
                    let e = e.unwrap();
                    exports.push((e.name, e.kind, e.index as usize));
                }
            }
            Payload::CodeSectionEntry(b) => {
                bodies += 1;
                for l in b.get_locals_reader().unwrap() {
                    assert_eq!(l.unwrap().1, ValType::I32);
                }
                for op in b.get_operators_reader().unwrap() {
                    match op.unwrap() {
                        Operator::Call { function_index } => calls.push(function_index),
                        Operator::LocalGet { .. }
                        | Operator::LocalSet { .. }
                        | Operator::Drop
                        | Operator::I32Const { .. }
                        | Operator::End => {}
                        other => panic!("unexpected command instruction {other:?}"),
                    }
                }
            }
            other => panic!("unexpected section {other:?}"),
        }
    }
    assert_eq!(bodies, signatures.len() + 1, "missing function boundary");
    assert_eq!(
        exports,
        [("glia_main_v2", ExternalKind::Func, signatures.len())]
    );
    assert_eq!(functions.pop(), Some(ONE));
    assert_eq!(functions, signatures);
    calls
}

// Match one event at the current position. In particular two identical calls
// must advance the cursor twice. Preserve the actual i32 result on the stack.
fn probe(out: &mut String, events: &[Event], body: usize, returning: bool, scalar: bool) {
    if returning && scalar {
        out.push_str("local.tee $observed\n");
    }
    out.push_str("i32.const 0\n");
    for (pos, &event) in events.iter().enumerate() {
        let value = match event {
            Enter(n, v) if !returning && n == body => v,
            Leave(n, v) if returning && n == body => v,
            _ => continue,
        };
        assert_eq!(value.is_some(), scalar);
        writeln!(out, "global.get $event i32.const {pos} i32.eq").unwrap();
        if let Some(v) = value {
            let local = if returning { "$observed" } else { "0" };
            writeln!(out, "local.get {local} i32.const {v} i32.eq i32.and").unwrap();
        }
        out.push_str("i32.or\n");
    }
    out.push_str(
        "i32.eqz if unreachable end\nglobal.get $event i32.const 1 i32.add global.set $event\n",
    );
}

pub fn instrument(text: &str, signatures: &[Signature], events: &[Event]) -> String {
    inspect(text, signatures);
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("(module"));
    let mut out = String::from("(module\n(global $event (mut i32) (i32.const 0))\n");
    for (body, &(input, result)) in signatures.iter().enumerate() {
        let header = lines.next().unwrap();
        assert!(header.starts_with("  (func"));
        writeln!(out, "{header}").unwrap();
        if result {
            out.push_str("(local $observed i32)\n");
        }
        probe(&mut out, events, body, false, input);
        for instruction in lines.by_ref().take_while(|s| *s != "  )") {
            writeln!(out, "{instruction}").unwrap();
        }
        probe(&mut out, events, body, true, result);
        out.push_str("  )\n");
    }
    for line in lines.by_ref().take_while(|s| *s != "  )") {
        writeln!(out, "{line}").unwrap();
    }
    assert_eq!(lines.collect::<Vec<_>>(), [")"]);
    writeln!(
        out,
        "global.get $event i32.const {} i32.ne if unreachable end\n  )\n)",
        events.len()
    )
    .unwrap();
    out
}

// Bound total core execution independently of Cell scheduling and wall time.
pub fn metered(engine: &wasmtime::Engine, bytes: &[u8], success: bool) {
    use wasmtime::{Instance, Module, Store, Trap};
    let module = Module::from_binary(engine, bytes).unwrap();
    let mut store = Store::new(engine, ());
    store.set_fuel(10_000_000).unwrap();
    let instance = Instance::new(&mut store, &module, &[]).unwrap();
    let main = instance
        .get_typed_func::<(), i32>(&mut store, "glia_main_v2")
        .unwrap();
    let result = main.call(&mut store, ());
    if success {
        assert_eq!(result.unwrap(), 0);
    } else {
        assert_eq!(
            result.unwrap_err().downcast_ref::<Trap>(),
            Some(&Trap::UnreachableCodeReached)
        );
    }
}
