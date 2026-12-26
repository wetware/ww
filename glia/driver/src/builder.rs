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
    build(text(input)?).map_err(bounded)
}

/// Prepare an opaque --from-wat request for one assembler invocation.
/// Component text retains its original buffer, including comments and spans.
pub fn prepare_wat(input: Vec<u8>) -> Result<Vec<u8>, String> {
    if input.len() > STAGE_LIMIT {
        return Err(format!("WAT exceeds {STAGE_LIMIT} bytes"));
    }
    let source = text(&input)?;
    if component_header(source).map_err(|e| bounded(e.to_string()))? {
        Ok(input)
    } else {
        build(source).map_err(bounded)
    }
}

fn text(input: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(input).map_err(|e| e.to_string())
}

fn bounded(mut message: String) -> String {
    // Parser diagnostics and item names can contain source text.
    message.truncate(message.floor_char_boundary(DIAGNOSTIC_LIMIT));
    message
}

// Match the first two significant tokens only. The lexer handles strings,
// nested comments and annotation names. Skip annotation groups iteratively
// so deep annotation payloads require no recursion or token collection.
fn component_header(source: &str) -> Result<bool, wast::Error> {
    use wast::lexer::{Lexer, TokenKind::*};
    let lexer = Lexer::new(source);
    let mut tokens = lexer.iter(0);
    let mut open = false;
    while let Some(token) = tokens.next() {
        let token = token?;
        match token.kind {
            Whitespace | LineComment | BlockComment => continue,
            LParen if lexer.annotation(token.offset + 1)?.is_some() => {
                let mut depth = 1usize;
                for child in tokens.by_ref() {
                    match child?.kind {
                        LParen => depth += 1,
                        RParen => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                // An unfinished annotation falls through to the parser
                // for its normal source diagnostic.
            }
            LParen if !open => open = true,
            Keyword if open => return Ok(token.keyword(source) == "component"),
            _ => return Ok(false),
        }
    }
    Ok(false)
}

fn build(source: &str) -> Result<Vec<u8>, String> {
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
    let io = check_abi(&bytes)?;
    let app = io.application();
    let stdin = |part| if io.stdin { part } else { "" };
    let command = format_args!(
        include_str!("command.wat.in"),
        app = app,
        finish_import = stdin("    (import \"\" \"finish\" (func $finish))\n"),
        finish_call = stdin("      call $finish\n"),
        finish_export = stdin("    (export \"finish\" (func $io \"finish\"))\n"),
    );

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

struct Io {
    memory: Option<MemoryType>,
    stdin: bool,
    stdout: bool,
}

impl Io {
    /// Wire only the requested directions into one adapter. The provider,
    /// range check, waitable set operations and future functions are shared.
    fn application(&self) -> String {
        let stdin = |part| if self.stdin { part } else { "" };
        let stdout = |part| if self.stdout { part } else { "" };
        let Some(memory) = self.memory else {
            return "  (core instance $app (instantiate 0))".to_owned();
        };
        let pages = match memory.maximum {
            Some(max) => format!("{} {max}", memory.initial),
            None => memory.initial.to_string(),
        };
        format!(
            include_str!("io.wat.in"),
            pages = pages,
            stdin_interface = stdin(
                r#"  (import "wasi:cli/stdin@0.3.0" (instance $stdin
    (export "error-code" (type $err (eq $error)))
    (export "read-via-stream" (func
      (result (tuple (stream u8) (future (result (error $err)))))))))
"#
            ),
            stdin_canon = stdin(
                r#"  (core func $input (canon lower (func $stdin "read-via-stream") (memory $mem)))
  (core func $take (canon stream.read $bytes async (memory $mem)))
  (core func $stop (canon stream.drop-readable $bytes))
"#
            ),
            stdin_imports = stdin(
                r#"    (import "" "input" (func $input (param i32)))
    (import "" "take" (func $take (param i32 i32 i32) (result i32)))
    (import "" "stop" (func $stop (param i32)))
"#
            ),
            stdin_exports = stdin(
                r#"    (export "input" (func $input)) (export "take" (func $take)) (export "stop" (func $stop))
"#
            ),
            stdout_interface = stdout(
                r#"  (import "wasi:cli/stdout@0.3.0" (instance $stdout
    (export "error-code" (type $err (eq $error)))
    (export "write-via-stream" (func
      (param "data" (stream u8)) (result (future (result (error $err))))))))
"#
            ),
            stdout_canon = stdout(
                r#"  (core func $new (canon stream.new $bytes))
  (core func $open (canon lower (func $stdout "write-via-stream")))
  (core func $write (canon stream.write $bytes async (memory $mem)))
  (core func $close (canon stream.drop-writable $bytes))
"#
            ),
            stdout_imports = stdout(
                r#"    (import "" "new" (func $new (result i64)))
    (import "" "open" (func $open (param i32) (result i32)))
    (import "" "write" (func $write (param i32 i32 i32) (result i32)))
    (import "" "close" (func $close (param i32)))
"#
            ),
            stdout_exports = stdout(
                r#"    (export "new" (func $new)) (export "open" (func $open))
    (export "write" (func $write)) (export "close" (func $close))
"#
            ),
            read_body = stdin(include_str!("stdin.wat")),
            write_body = stdout(include_str!("stdout.wat")),
        )
    }
}

fn check_abi(bytes: &[u8]) -> Result<Io, String> {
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
    let mut stdin = false;
    let mut stdout = false;
    for (module, name, ty) in types.core_imports().unwrap() {
        match (module, name) {
            ("glia.command.v2", "read" | "write") => {
                if !returns_i32(ty, &[ValType::I32, ValType::I32]) {
                    return Err(format!(
                        "Glia ABI v2: expected glia.command.v2.{name} (i32, i32) -> i32"
                    ));
                }
                let used = if name == "read" {
                    &mut stdin
                } else {
                    &mut stdout
                };
                if *used {
                    return Err(format!("Glia ABI v2: duplicate glia.command.v2.{name}"));
                }
                *used = true;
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
    if (stdin || stdout) && (memory.is_none() || types.memory_count() != 1) {
        return Err(
            "Glia ABI v2: I/O requires exactly one memory, imported as glia.data.v2.memory".into(),
        );
    }
    if !stdin && !stdout && memory.is_some() {
        return Err("Glia ABI v2: glia.data.v2.memory requires glia.command.v2.read or glia.command.v2.write".into());
    }
    Ok(Io {
        memory,
        stdin,
        stdout,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_lookahead_is_iterative_and_preserves_input() {
        let n = 32_768;
        let prefix = format!(
            "(@ignored {} \"(;\" {}) ;; (module)\n",
            "(".repeat(n),
            ")".repeat(n)
        );
        let input = format!("{prefix}( (; nested (; ) ;) ;) component)").into_bytes();
        let ptr = input.as_ptr();
        let expected = input.clone();
        let forwarded = prepare_wat(input).unwrap();
        assert_eq!(forwarded.as_ptr(), ptr);
        assert_eq!(forwarded, expected);
        // Text supplied by the frontend must still pass the core ABI checks.
        assert!(build_command(&forwarded).is_err());
    }

    #[test]
    fn limits_apply_before_forwarding_and_to_lexer_errors() {
        let mut input = b"(component)".to_vec();
        input.resize(STAGE_LIMIT, b' ');
        let mut input = prepare_wat(input).unwrap();
        input.push(b' ');
        assert!(prepare_wat(input).unwrap_err().contains("exceeds"));

        let malformed = format!("(; {}", "é".repeat(DIAGNOSTIC_LIMIT));
        let message = prepare_wat(malformed.into_bytes()).unwrap_err();
        assert!(message.contains("unterminated block comment"));
        assert!(message.len() <= DIAGNOSTIC_LIMIT);
    }
}
