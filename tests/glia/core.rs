use super::{
    executor, fs, invoke, load, runtime, ticked_executor::TickedExecutor, timeout, Duration,
};
use cell::{engine::RuntimeEngine, Builder, Program};

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Unit,
    Failure,
    Fault,
}

// A second call traps. The first call must propagate err, so skipping the
// call and returning success also fails the test.
const ONCE: &str = r#";; (module (start 0))
( (; nested (; module ;) ;) module $command
    (type $signature (func (result i32)))
    (global $called (export "private") (mut i32) (i32.const 0))
    (func (export "glia_main_v2") unreachable)
    (func $main (type $signature)
      global.get $called if unreachable end
      i32.const 1 global.set $called
      i32.const 1)
    (export "glia_main_v1" (func $main))) ;; end"#;

async fn build(
    driver: &executor::Client,
    assembler: &executor::Client,
    mode: &str,
    source: &str,
) -> Result<Vec<u8>, String> {
    let (status, bytes, stderr) = timeout(
        Duration::from_secs(120),
        invoke(driver, Some((assembler, mode)), source.as_bytes(), false),
    )
    .await
    .unwrap()
    .unwrap();
    let message = String::from_utf8(stderr).unwrap();
    if status != 0 {
        assert!(bytes.is_empty(), "failed build published bytes: {message}");
        return Err(message);
    }
    assert!(message.is_empty(), "{message}");
    Ok(bytes)
}

pub async fn test(
    pool: &TickedExecutor,
    runtime: &runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    for (name, source, expected) in [
        ("unit", include_str!("abi/unit.wat"), Outcome::Unit),
        ("once", ONCE, Outcome::Failure),
        (
            "bad-tag",
            r#"(module (func (export "glia_main_v1") (result i32) i32.const 2))"#,
            Outcome::Fault,
        ),
        (
            "negative-tag",
            r#"(func (export "glia_main_v1") (result i32) i32.const -1)"#,
            Outcome::Fault,
        ),
    ] {
        let path = format!("target/glia/{name}");
        fs::write(format!("{path}.core.wat"), source).unwrap();
        let wat = build(driver, assembler, "wrap", source).await.unwrap();
        fs::write(format!("{path}.wat"), &wat).unwrap();
        let component = build(driver, assembler, "core", source).await.unwrap();
        fs::write(format!("{path}.wasm"), &component).unwrap();
        assert_eq!(wat::parse_bytes(&wat).unwrap(), component);
        for payload in wasmparser::Parser::new(0).parse_all(&component) {
            if let wasmparser::Payload::ComponentExportSection(exports) = payload.unwrap() {
                for export in exports {
                    assert_eq!(export.unwrap().name.name, "wasi:cli/run@0.3.0");
                }
            }
        }
        let command = load(runtime, name).await.unwrap();
        let (status, out, err) =
            timeout(Duration::from_secs(30), invoke(&command, None, &[], false))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(status, i32::from(expected != Outcome::Unit), "{name}");
        assert!(out.is_empty() && err.is_empty(), "{name}");
        check(pool.runtime_engine(), &component, expected).await;
    }

    for (name, source, diagnostic) in [
        (
            "invalid-core",
            r#"(module (func (export "glia_main_v1") (result i32) i64.const 0))"#,
            "core validation",
        ),
        (
            "missing",
            include_str!("abi/missing-entry.wat"),
            "missing glia_main_v1",
        ),
        (
            "wrong-entry",
            include_str!("abi/wrong-entry-type.wat"),
            "glia_main_v1 () -> i32",
        ),
        (
            "non-function",
            r#"(module (memory (export "glia_main_v1") 1))"#,
            "function glia_main_v1",
        ),
        (
            "version",
            r#"(module (func (export "glia_main_v2") (result i32) i32.const 0))"#,
            "unsupported ABI glia_main_v2",
        ),
        (
            "import-version",
            r#"(module (import "glia.command.v2" "read_byte" (func (result i32)))
            (func (export "glia_main_v1") (result i32) i32.const 0))"#,
            "unsupported ABI glia.command.v2.read_byte",
        ),
        (
            "unknown",
            include_str!("abi/unknown-import.wat"),
            "disallowed import glia.command.v1.print",
        ),
        (
            "wrong-import",
            include_str!("abi/wrong-import-type.wat"),
            "read_byte () -> i32",
        ),
        (
            "io",
            include_str!("abi/copy-byte.wat"),
            "requires a byte I/O adapter",
        ),
        (
            "start",
            r#"(module (func $init) (start $init) (func (export "glia_main_v1") (result i32) i32.const 0))"#,
            "start section",
        ),
    ] {
        let message = build(driver, assembler, "core", source).await.unwrap_err();
        fs::write(format!("target/glia/{name}.stderr"), &message).unwrap();
        assert!(
            message.contains("builder:") && message.contains(diagnostic),
            "{name}: {message}"
        );
    }
}

// Process.wait reports status 1 for both a WIT error and a trap. Replay the
// assembled bytes in a fresh Cell to check the cause before launcher mapping.
async fn check(engine: RuntimeEngine, bytes: &[u8], expected: Outcome) {
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(bytes.to_vec()),
        tokio::io::empty(),
        tokio::io::sink(),
        tokio::io::sink(),
        crate::support::filesystem_ownership(),
    );
    let completion = builder.filesystem_completion();
    let result = timeout(Duration::from_secs(30), async {
        let proc = builder.with_runtime_engine(engine).build().await.unwrap();
        let result = proc.run().await;
        completion.wait().await.unwrap();
        result
    })
    .await
    .expect("generated command or cleanup timed out");

    match expected {
        Outcome::Unit => result.unwrap(),
        Outcome::Failure => assert_eq!(
            result.unwrap_err().to_string(),
            "guest returned non-zero exit status"
        ),
        Outcome::Fault => assert_eq!(
            result.unwrap_err().downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        ),
    }
}
