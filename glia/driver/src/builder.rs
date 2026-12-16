use crate::{DIAGNOSTIC_LIMIT, STAGE_LIMIT};
use wasmparser::{types::EntityType, ValType, Validator, WasmFeatures};
use wast::{
    core::{ModuleField, ModuleKind},
    parser::{self, ParseBuffer},
    Wat,
};

const ENTRY: &str = "glia_main_v1";
const STDOUT: &str = include_str!("stdout.wat.in");

/// Build complete component WAT from core WAT. The assembler still validates
/// the final component, including the adapter and the external interface.
pub fn build_command(input: &[u8]) -> Result<Vec<u8>, String> {
    if input.len() > STAGE_LIMIT {
        return Err(format!("core WAT exceeds {STAGE_LIMIT} bytes"));
    }
    build(input).map_err(|mut message| {
        // Parser diagnostics and item names can contain source text.
        message.truncate(message.floor_char_boundary(DIAGNOSTIC_LIMIT));
        message
    })
}

fn build(input: &[u8]) -> Result<Vec<u8>, String> {
    let source = std::str::from_utf8(input).map_err(|e| e.to_string())?;
    let buffer = ParseBuffer::new(source).map_err(|e| e.to_string())?;
    let Wat::Module(mut module) = parser::parse(&buffer).map_err(|e| e.to_string())? else {
        return Err("expected core module WAT".into());
    };
    let ModuleKind::Text(fields) = &module.kind else {
        return Err("expected core module WAT, found binary".into());
    };
    if fields
        .iter()
        .any(|field| matches!(field, ModuleField::Start(_)))
    {
        return Err("Glia ABI v1 forbids a core start section".into());
    }
    let bytes = module.encode().map_err(|mut error| {
        error.set_text(source);
        error.to_string()
    })?;
    let app = if check_abi(&bytes)? {
        STDOUT
    } else {
        "  (core instance $app (instantiate 0))"
    };
    let command = format_args!(include_str!("command.wat.in"), app = app);

    // The parser points at the module keyword, or offset zero for a bare
    // sequence of fields. Keep source names private and terminate line comments.
    let offset = module.span.offset();
    let component = if offset == 0 {
        format!("(component\n(core module\n{source}\n)\n{command}")
    } else {
        let (prefix, body) = source.split_at(offset);
        format!("(component\n{prefix}core {body}\n{command}")
    };
    if component.len() > STAGE_LIMIT {
        return Err(format!("component WAT exceeds {STAGE_LIMIT} bytes"));
    }
    Ok(component.into_bytes())
}

/// Return whether the app needs stdout.
fn check_abi(bytes: &[u8]) -> Result<bool, String> {
    let validated = Validator::new_with_features(WasmFeatures::WASM3)
        .validate_all(bytes)
        .map_err(|e| format!("core validation: {e}"))?;
    let types = validated.as_ref();
    let returns_i32 = |ty, params: &[ValType]| {
        let EntityType::Func(id) = ty else {
            return false;
        };
        let func = types[id].unwrap_func();
        func.params() == params && func.results() == [ValType::I32]
    };

    let mut stdin = false;
    let mut stdout = false;
    for (module, name, ty) in types.core_imports().unwrap() {
        let (required, params, signature): (_, &[_], _) = match (module, name) {
            ("glia.command.v1", "read_byte") => (&mut stdin, &[], "() -> i32"),
            ("glia.command.v1", "write_byte") => (&mut stdout, &[ValType::I32], "(i32) -> i32"),
            _ if module.starts_with("glia.command.v") && module != "glia.command.v1" => {
                return Err(format!(
                    "unsupported ABI {module}.{name}, expected glia.command.v1"
                ));
            }
            _ => return Err(format!("Glia ABI v1: disallowed import {module}.{name}")),
        };
        if !returns_i32(ty, params) {
            return Err(format!("Glia ABI v1: expected {module}.{name} {signature}"));
        }
        *required = true;
    }

    let mut other_version = None;
    let mut found = false;
    for (name, ty) in types.core_exports().unwrap() {
        if name == ENTRY {
            if !returns_i32(ty, &[]) {
                return Err(format!("Glia ABI v1: expected function {ENTRY} () -> i32"));
            }
            found = true;
        } else if name.starts_with("glia_main_v") {
            other_version = Some(name);
        }
    }
    if !found {
        return Err(match other_version {
            Some(name) => format!("unsupported ABI {name}, expected {ENTRY} () -> i32"),
            None => format!("Glia ABI v1: missing {ENTRY} () -> i32"),
        });
    }
    if stdin {
        return Err(
            "Glia ABI v1: read_byte requires a byte I/O adapter (not yet supported)".into(),
        );
    }
    Ok(stdout)
}
