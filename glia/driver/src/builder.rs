use crate::{DIAGNOSTIC_LIMIT, STAGE_LIMIT};
use wasmparser::{types::EntityType, MemoryType, ValType, Validator, WasmFeatures};
use wast::{
    core::{ModuleField, ModuleKind},
    parser::{self, ParseBuffer},
    Wat,
};

const ENTRY: &str = "glia_main_v2";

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
        return Err("Glia ABI v2 forbids a core start section".into());
    }
    let bytes = module.encode().map_err(|mut error| {
        error.set_text(source);
        error.to_string()
    })?;
    let app = if let Some(memory) = check_abi(&bytes)? {
        let pages = match memory.maximum {
            Some(max) => format!("{} {max}", memory.initial),
            None => memory.initial.to_string(),
        };
        format!(include_str!("stdout.wat.in"), pages = pages)
    } else {
        "  (core instance $app (instantiate 0))".to_owned()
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

/// Return the limits for the private provider when the app needs stdout.
fn check_abi(bytes: &[u8]) -> Result<Option<MemoryType>, String> {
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

    let mut memory = None;
    let mut stdout = false;
    for (module, name, ty) in types.core_imports().unwrap() {
        match (module, name) {
            ("glia.command.v2", "write") => {
                if !returns_i32(ty, &[ValType::I32, ValType::I32]) {
                    return Err(
                        "Glia ABI v2: expected glia.command.v2.write (i32, i32) -> i32".into(),
                    );
                }
                if stdout {
                    return Err("Glia ABI v2: duplicate glia.command.v2.write".into());
                }
                stdout = true;
            }
            ("glia.data.v2", "memory") => {
                let EntityType::Memory(mem) = ty else {
                    return Err("Glia ABI v2: expected memory import glia.data.v2.memory".into());
                };
                if mem.memory64 || mem.shared || mem.page_size_log2.is_some() || mem.initial == 0 {
                    return Err("Glia ABI v2: glia.data.v2.memory requires unshared memory32 with at least one standard page".into());
                }
                memory = Some(mem);
            }
            _ if (module.starts_with("glia.command.v") && module != "glia.command.v2")
                || (module.starts_with("glia.data.v") && module != "glia.data.v2") =>
            {
                return Err(format!(
                    "unsupported ABI {module}.{name}, expected Glia ABI v2"
                ));
            }
            _ => return Err(format!("Glia ABI v2: disallowed import {module}.{name}")),
        }
    }

    let mut found = false;
    for (name, ty) in types.core_exports().unwrap() {
        if name == ENTRY {
            if !returns_i32(ty, &[]) {
                return Err(format!("Glia ABI v2: expected function {ENTRY} () -> i32"));
            }
            found = true;
        } else if name.starts_with("glia_main_v") {
            return Err(format!(
                "unsupported ABI {name}, expected {ENTRY} () -> i32"
            ));
        }
    }
    if !found {
        return Err(format!("Glia ABI v2: missing {ENTRY} () -> i32"));
    }
    if stdout && (memory.is_none() || types.memory_count() != 1) {
        return Err(
            "Glia ABI v2: write requires exactly one memory, imported as glia.data.v2.memory"
                .into(),
        );
    }
    if !stdout && memory.is_some() {
        return Err("Glia ABI v2: glia.data.v2.memory requires glia.command.v2.write".into());
    }
    Ok(memory)
}
