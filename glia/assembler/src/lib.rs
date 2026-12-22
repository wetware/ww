//! Complete component WAT in, validated command bytes out. No RPC imports.
use glia_stdio::{read_input, write, STAGE_LIMIT};
use wasmparser::{component_types::ComponentEntityType, Parser, Payload, Validator, WasmFeatures};

#[cfg(all(feature = "measure", target_arch = "wasm32"))]
use glia_stdio::meter;

wit_bindgen::generate!({
    inline: r#"
        package wasi:cli@0.3.0;
        interface run { run: async func() -> result; }
        world assembler { export run; }
    "#,
    generate_all,
});

const RUN: &str = "wasi:cli/run@0.3.0";

fn assemble(input: &[u8]) -> Result<Vec<u8>, String> {
    let source = std::str::from_utf8(input).map_err(|e| format!("WAT: {e}"))?;
    let bytes = wat::parse_str(source).map_err(|e| format!("WAT: {e}"))?;
    if bytes.len() > STAGE_LIMIT {
        return Err(format!("encoded component exceeds {STAGE_LIMIT} bytes"));
    }
    if !Parser::is_component(&bytes) {
        return Err("expected complete component WAT".into());
    }

    // Wasmtime 48 defaults plus crates/cell/src/engine.rs async and threading.
    let mut validator = Validator::new_with_features(
        WasmFeatures::WASM3
            | WasmFeatures::COMPONENT_MODEL
            | WasmFeatures::CM_ASYNC
            | WasmFeatures::CM_ASYNC_STACKFUL
            | WasmFeatures::CM_THREADING,
    );
    // Subtyping requires both sets of types to share one validator.
    let profile = wat::parse_str(include_str!("profile.wat")).unwrap();
    let host = validator.validate_all(&profile).unwrap();
    validator.reset();
    let command = validator
        .validate_all(&bytes)
        .map_err(|e| format!("validation: {e}"))?;

    // Only the outer component requests host imports. Private nested imports
    // are resolved by wiring already checked during validation.
    let mut depth = 0;
    for payload in Parser::new(0).parse_all(&bytes) {
        match payload.map_err(|e| e.to_string())? {
            Payload::Version { .. } => depth += 1,
            Payload::End(_) => depth -= 1,
            Payload::ComponentImportSection(imports) if depth == 1 => {
                for import in imports {
                    let name = import.map_err(|e| e.to_string())?.name.name;
                    let provided = host
                        .component_item_for_import(name)
                        .filter(|_| name != RUN)
                        .ok_or_else(|| format!("disallowed import {name}"))?;
                    let required = command.component_item_for_import(name).unwrap();
                    if !ComponentEntityType::is_subtype_of(
                        &provided.ty,
                        host.as_ref(),
                        &required.ty,
                        command.as_ref(),
                    ) {
                        return Err(format!(
                            "incompatible import {name}: expected the WASI P3 interface"
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    let expected = host.component_item_for_import(RUN).unwrap();
    if !command.component_item_for_export(RUN).is_some_and(|item| {
        ComponentEntityType::is_subtype_of(&item.ty, command.as_ref(), &expected.ty, host.as_ref())
    }) {
        return Err(format!(
            "expected {RUN} instance exporting run: async func() -> result"
        ));
    }
    Ok(bytes)
}

struct Assembler;
impl exports::wasi::cli::run::Guest for Assembler {
    async fn run() -> Result<(), ()> {
        let result = read_input()
            .await
            .map_err(|e| e.to_string())
            .and_then(|input| assemble(&input));
        match result {
            Ok(bytes) => {
                write(bytes, false).await.map_err(|_| ())?;
                #[cfg(all(feature = "measure", target_arch = "wasm32"))]
                write(meter::report("assembler"), true)
                    .await
                    .map_err(|_| ())?;
                Ok(())
            }
            Err(error) => {
                let _ = write(format!("assembler: {error}\n").into_bytes(), true).await;
                Err(())
            }
        }
    }
}
export!(Assembler);
