#[path = "bulk/mod.rs"]
mod bulk;
#[path = "emission/mod.rs"]
mod emission;
#[path = "stdin/mod.rs"]
mod stdin;

use super::{
    executor, fs, invoke, load, runtime, ticked_executor::TickedExecutor, timeout, Duration,
};
use cell::{engine::RuntimeEngine, Builder, Program};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::{io::AsyncWrite, sync::Notify};

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Unit,
    Failure,
    Fault,
    Cancelled,
}

// A second call traps. The first call must propagate err, so skipping the
// call and returning success also fails the test.
const ONCE: &str = r#";; (module (start 0))
( (; nested (; module ;) ;) module $command
    (type $signature (func (result i32)))
    (global $called (export "private") (mut i32) (i32.const 0))
    (func $main (type $signature)
      global.get $called if unreachable end
      i32.const 1 global.set $called
      i32.const 1)
    (export "glia_main_v2" (func $main))) ;; end"#;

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
    emission::test(pool, runtime, driver, assembler).await;
    stdin::test(pool.runtime_engine(), runtime, driver, assembler).await;
    // Replay the Banjul edit against the same ABI v2 source.
    let multiply = include_str!("abi/multiply.wat");
    let changed = multiply.replacen("i32.const 7", "i32.const 8", 1);
    let byte = bulk::fixture(1);
    let handle = byte.replace("call $send", "call $send i32.const 1 i32.ne");
    // The provider must honor the minimum, allow growth to the maximum
    // and expose the grown page to the adapter.
    let limits = bulk::control(
        "memory.size i32.const 2 i32.ne if unreachable end
         i32.const 1 memory.grow i32.const 2 i32.ne if unreachable end
         i32.const 1 memory.grow i32.const -1 i32.ne if unreachable end
         i32.const 196607 i32.const 128 i32.store8
         i32.const 196607 i32.const 1 call $send",
    )
    .replace("(memory 1)", "(memory 2 3)");
    for (name, source, expected, stdout) in [
        (
            "alembic",
            include_str!("abi/alembic.wat"),
            Outcome::Unit,
            &[0xe2, 0x9a, 0x97, 0xef, 0xb8, 0x8f][..],
        ),
        ("multiply", multiply, Outcome::Unit, b"42"),
        ("multiply-edited", &changed, Outcome::Unit, b"48"),
        ("propagate", &byte, Outcome::Unit, &[255]),
        ("handle", &handle, Outcome::Failure, &[255]),
        ("limits", &limits, Outcome::Unit, &[128]),
        ("unit", include_str!("abi/unit.wat"), Outcome::Unit, &[]),
        ("once", ONCE, Outcome::Failure, &[]),
        (
            "bad-tag",
            r#"(module (func (export "glia_main_v2") (result i32) i32.const 2))"#,
            Outcome::Fault,
            &[],
        ),
        (
            "negative-tag",
            r#"(func (export "glia_main_v2") (result i32) i32.const -1)"#,
            Outcome::Fault,
            &[],
        ),
    ] {
        let path = format!("target/glia/{name}");
        fs::write(format!("{path}.core.wat"), source).unwrap();
        let wat = build(driver, assembler, "wrap", source).await.unwrap();
        fs::write(format!("{path}.wat"), &wat).unwrap();
        let component = build(driver, assembler, "core", source).await.unwrap();
        fs::write(format!("{path}.wasm"), &component).unwrap();
        assert_eq!(wat::parse_bytes(&wat).unwrap(), component);
        // Module 0 is the application. Measure the encoded core separately
        // from the component framing, adapter and wiring.
        let core = wat::parse_str(source).unwrap();
        check_embedded(&component, &core);
        fs::write(format!("{path}.core.wasm"), &core).unwrap();
        eprintln!(
            "{name}: {} core + {} overhead = {} bytes",
            core.len(),
            component.len() - core.len(),
            component.len()
        );
        let expected_imports: &[&str] = if source.contains("glia.command.v2") {
            &["wasi:cli/types@0.3.0", "wasi:cli/stdout@0.3.0"]
        } else {
            &[]
        };
        check_interface(&component, expected_imports);
        let command = load(runtime, name).await.unwrap();
        let (status, out, err) =
            timeout(Duration::from_secs(30), invoke(&command, None, &[], false))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(status, i32::from(expected != Outcome::Unit), "{name}");
        fs::write(format!("{path}.stdout"), &out).unwrap();
        fs::write(format!("{path}.stderr"), &err).unwrap();
        fs::write(format!("{path}.exit"), status.to_string()).unwrap();
        assert_eq!(out, stdout, "{name}");
        assert!(err.is_empty(), "{name}");
        let observed = check(pool.runtime_engine(), &component, expected, Inject::Accept).await;
        if matches!(name, "multiply" | "multiply-edited") {
            assert_eq!(observed.bytes, stdout, "{name}");
            assert_eq!((observed.attempts, observed.flushes), (1, 1), "{name}");
        }

        if name == "propagate" || name == "handle" {
            let failure = if name == "handle" {
                Outcome::Unit
            } else {
                Outcome::Failure
            };
            for injection in [Inject::Write, Inject::Flush] {
                let observed = check(pool.runtime_engine(), &component, failure, injection).await;
                assert_eq!(observed.attempts, 1, "{injection:?}");
                if injection == Inject::Write {
                    assert!(observed.bytes.is_empty());
                    assert_eq!(observed.flushes, 0);
                } else {
                    assert_eq!(observed.bytes, [255]);
                    assert_eq!(observed.flushes, 1);
                }
            }
        }
        if name == "propagate" {
            let observed = check(
                pool.runtime_engine(),
                &component,
                Outcome::Cancelled,
                Inject::BlockFlush,
            )
            .await;
            assert_eq!(observed.attempts, 1);
            assert_eq!(observed.bytes, [255]);
            assert!(observed.flushes >= 1);
        }
    }

    for (name, source, diagnostic) in [
        (
            "malformed-core",
            include_str!("../../doc/glia/evidence/source/malformed.wat"),
            "unknown operator",
        ),
        (
            "invalid-core",
            r#"(module (func (export "glia_main_v2") (result i32) i64.const 0))"#,
            "core validation",
        ),
        (
            "missing",
            include_str!("abi/missing-entry.wat"),
            "missing glia_main_v2",
        ),
        (
            "wrong-entry",
            include_str!("abi/wrong-entry-type.wat"),
            "glia_main_v2 () -> i32",
        ),
        (
            "non-function",
            r#"(module (memory (export "glia_main_v2") 1))"#,
            "function glia_main_v2",
        ),
        (
            "version",
            r#"(module (func (export "glia_main_v1") (result i32) i32.const 0))"#,
            "unsupported ABI glia_main_v1",
        ),
        (
            "mixed-entry",
            r#"(module (func (export "glia_main_v1") (export "glia_main_v2") (result i32) i32.const 0))"#,
            "unsupported ABI glia_main_v1",
        ),
        (
            "import-version",
            r#"(module (import "glia.command.v1" "write_byte" (func (param i32) (result i32)))
            (func (export "glia_main_v2") (result i32) i32.const 0))"#,
            "unsupported ABI glia.command.v1.write_byte",
        ),
        (
            "unknown",
            include_str!("abi/unknown-import.wat"),
            "disallowed import glia.command.v2.print",
        ),
        (
            "wrong-import",
            include_str!("abi/wrong-import-type.wat"),
            "write (i32, i32) -> i32",
        ),
        (
            "memory-only",
            r#"(module (import "glia.data.v2" "memory" (memory 1))
            (func (export "glia_main_v2") (result i32) i32.const 0))"#,
            "requires glia.command.v2.read or glia.command.v2.write",
        ),
        (
            "copy-byte-v1",
            r#"(module (import "glia.command.v1" "read_byte" (func (result i32)))
            (func (export "glia_main_v1") (result i32) i32.const 0))"#,
            "unsupported ABI glia.command.v1",
        ),
        (
            "scalar-read",
            r#"(module (import "glia.command.v2" "read_byte" (func (result i32)))
            (func (export "glia_main_v2") (result i32) i32.const 0))"#,
            "disallowed import glia.command.v2.read_byte",
        ),
        (
            "wrong-read",
            r#"(module (import "glia.command.v2" "read" (func (param i32) (result i32)))
            (func (export "glia_main_v2") (result i32) i32.const 0))"#,
            "read (i32, i32) -> i32",
        ),
        (
            "start",
            r#"(module (func $init) (start $init) (func (export "glia_main_v2") (result i32) i32.const 0))"#,
            "start section",
        ),
    ] {
        reject(driver, assembler, name, source, diagnostic).await;
    }

    for (name, declaration, diagnostic) in [
        ("missing-memory", "", "requires exactly one memory"),
        (
            "duplicate-write",
            r#"(import "glia.command.v2" "write" (func (param i32 i32) (result i32))) (import "glia.data.v2" "memory" (memory 1))"#,
            "duplicate glia.command.v2.write",
        ),
        (
            "duplicate-memory",
            r#"(import "glia.data.v2" "memory" (memory 1)) (import "glia.data.v2" "memory" (memory 1))"#,
            "requires exactly one memory",
        ),
        (
            "defined-memory",
            "(memory 1)",
            "requires exactly one memory",
        ),
        (
            "extra-memory",
            r#"(import "glia.data.v2" "memory" (memory 1)) (memory 1)"#,
            "requires exactly one memory",
        ),
        (
            "zero-pages",
            r#"(import "glia.data.v2" "memory" (memory 0 1))"#,
            "at least one standard page",
        ),
        (
            "memory64",
            r#"(import "glia.data.v2" "memory" (memory i64 1))"#,
            "unshared memory32",
        ),
        (
            "shared",
            r#"(import "glia.data.v2" "memory" (memory 1 1 shared))"#,
            "unshared memory32",
        ),
        (
            "wrong-kind",
            r#"(import "glia.data.v2" "memory" (func))"#,
            "expected memory import",
        ),
        (
            "mixed-data",
            r#"(import "glia.data.v1" "memory" (memory 1))"#,
            "unsupported ABI glia.data.v1.memory",
        ),
    ] {
        let source = format!(
            r#"(module
            (import "glia.command.v2" "write" (func (param i32 i32) (result i32)))
            {declaration}
            (func (export "glia_main_v2") (result i32) i32.const 0))"#
        );
        reject(driver, assembler, name, &source, diagnostic).await;
        reject(
            driver,
            assembler,
            &format!("read-{name}"),
            &source.replace("write", "read"),
            &diagnostic.replace("write", "read"),
        )
        .await;
    }

    bulk::test(pool.runtime_engine(), driver, assembler).await;
}

async fn reject(
    driver: &executor::Client,
    assembler: &executor::Client,
    name: &str,
    source: &str,
    diagnostic: &str,
) {
    let message = build(driver, assembler, "core", source).await.unwrap_err();
    fs::write(format!("target/glia/{name}.stderr"), &message).unwrap();
    assert!(
        message.contains("builder:") && message.contains(diagnostic),
        "{name}: {message}"
    );
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Inject {
    Write,
    Flush,
    BlockFlush,
    FailTransfer(usize),
    ZeroTransfer(usize),
    FailCompletion(usize),
    BlockTransfer(usize),
    BlockCompletion(usize),
    Short,
    FailSuffix,
    BlockSuffix,
    Accept,
}

#[derive(Default)]
struct Observed {
    attempts: usize,
    bytes: Vec<u8>,
    flushes: usize,
}

struct Writer {
    injection: Inject,
    observed: Arc<Mutex<Observed>>,
    blocked: Arc<Notify>,
}

impl AsyncWrite for Writer {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut observed = self.observed.lock().unwrap();
        let bytes = match self.injection {
            Inject::Short | Inject::FailSuffix | Inject::BlockSuffix => {
                if observed.attempts == 1 {
                    assert_eq!(bytes, &"⚗️".as_bytes()[2..]);
                    if self.injection == Inject::FailSuffix {
                        observed.attempts += 1;
                        return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                    }
                    if self.injection == Inject::BlockSuffix {
                        self.blocked.notify_one();
                        return Poll::Pending;
                    }
                }
                &bytes[..bytes.len().min(2)]
            }
            _ => bytes,
        };
        if self.injection == Inject::BlockTransfer(observed.attempts + 1) {
            self.blocked.notify_one();
            return Poll::Pending;
        }
        observed.attempts += 1;
        if self.injection == Inject::ZeroTransfer(observed.attempts) {
            return Poll::Ready(Ok(0));
        }
        if self.injection == Inject::Write
            || self.injection == Inject::FailTransfer(observed.attempts)
        {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        observed.bytes.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut obs = self.observed.lock().unwrap();
        if self.injection == Inject::BlockCompletion(obs.flushes + 1) {
            self.blocked.notify_one();
            return Poll::Pending;
        }
        obs.flushes += 1;
        if self.injection == Inject::FailCompletion(obs.flushes) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        match self.injection {
            Inject::Flush => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            Inject::BlockFlush => {
                self.blocked.notify_one();
                Poll::Pending
            }
            _ => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

// Process.wait reports status 1 for both a WIT error and a trap. Replay the
// assembled bytes in a fresh Cell to check the cause before launcher mapping.
async fn check(
    engine: RuntimeEngine,
    bytes: &[u8],
    expected: Outcome,
    injection: Inject,
) -> Observed {
    check_input(engine, bytes, expected, injection, tokio::io::empty()).await
}

async fn check_input(
    engine: RuntimeEngine,
    bytes: &[u8],
    expected: Outcome,
    injection: Inject,
    input: impl tokio::io::AsyncRead + Send + Sync + Unpin + 'static,
) -> Observed {
    let observed = Arc::new(Mutex::new(Observed::default()));
    let blocked = Arc::new(Notify::new());
    let stdout = Writer {
        injection,
        observed: observed.clone(),
        blocked: blocked.clone(),
    };
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(bytes.to_vec()),
        input,
        stdout,
        tokio::io::sink(),
        crate::support::filesystem_ownership(),
    );
    let completion = builder.filesystem_completion();
    let result = timeout(Duration::from_secs(30), async {
        let proc = builder.with_runtime_engine(engine).build().await.unwrap();
        let result = tokio::select! {
            result = proc.run() => Some(result),
            () = blocked.notified() => None, // Drop the Store during a pending write or flush.
        };
        completion.wait().await.unwrap();
        result
    })
    .await
    .expect("generated command or cleanup timed out");

    let observed = Arc::into_inner(observed)
        .expect("Cell retained stdout")
        .into_inner()
        .unwrap();
    match expected {
        Outcome::Cancelled => assert!(result.is_none()),
        Outcome::Unit => result.unwrap().unwrap(),
        Outcome::Failure => assert_eq!(
            result.unwrap().unwrap_err().to_string(),
            "guest returned non-zero exit status"
        ),
        Outcome::Fault => assert_eq!(
            result
                .unwrap()
                .unwrap_err()
                .downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        ),
    }
    observed
}

fn check_embedded(component: &[u8], core: &[u8]) {
    let embedded = wasmparser::Parser::new(0)
        .parse_all(component)
        .find_map(|payload| match payload.unwrap() {
            wasmparser::Payload::ModuleSection {
                unchecked_range, ..
            } => Some(unchecked_range),
            _ => None,
        })
        .unwrap();
    assert_eq!(&component[embedded], core);
}

fn check_interface(component: &[u8], expected: &[&str]) {
    check_interface_memory(component, expected, !expected.is_empty());
}

fn check_interface_memory(component: &[u8], expected: &[&str], memory: bool) {
    let mut imports = Vec::new();
    let mut memories = 0;
    for payload in wasmparser::Parser::new(0).parse_all(component) {
        let payload = payload.unwrap();
        if let wasmparser::Payload::MemorySection(section) = payload {
            memories += section.count();
        } else if let wasmparser::Payload::ComponentImportSection(section) = payload {
            imports.extend(section.into_iter().map(|item| item.unwrap().name.name));
        } else if let wasmparser::Payload::ComponentExportSection(exports) = payload {
            for export in exports {
                assert_eq!(export.unwrap().name.name, "wasi:cli/run@0.3.0");
            }
        }
    }
    assert_eq!(memories, u32::from(memory));
    assert_eq!(imports, expected);
}

// Add counters only to a separate replay. Check them after the entry and
// any input cleanup, before task.return. Each site must be unambiguous.
fn counted(wat: &str, after: &str, sites: &[(&str, usize)]) -> String {
    let (prefix, adapter) = wat.split_once("(func $complete ").unwrap();
    let mut source = adapter.to_owned();
    let mut fields = String::new();
    let mut checks = String::new();
    for (index, &(site, count)) in sites.iter().enumerate() {
        assert_eq!(source.matches(site).count(), 1);
        let counter = format!("$count_{index}");
        fields.push_str(&format!("(global {counter} (mut i32) (i32.const 0))\n"));
        checks.push_str(&format!(
            "global.get {counter} i32.const {count} i32.ne if unreachable end\n"
        ));
        source = source.replace(
            site,
            &format!("global.get {counter} i32.const 1 i32.add global.set {counter} {site}"),
        );
    }
    assert_eq!(prefix.matches(after).count(), 1);
    format!(
        r#"{prefix}{fields}(func (export "check") {checks})
    (func $complete {source}"#
    )
    .replace(
        "(func (export \"run\")",
        r#"(import "" "check" (func $check))
        (func (export "run")"#,
    )
    .replace(after, &format!("{after} call $check"))
    .replace(
        r#"(export "done" (func $done))"#,
        r#"(export "check" (func $io "check")) (export "done" (func $done))"#,
    )
}
