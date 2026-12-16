#[path = "bulk/mod.rs"]
mod bulk;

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
    let output = |body: &str| {
        format!(
            r#"(module $io
        (import "glia.command.v1" "write_byte" (func $write (param i32) (result i32)))
        (func (export "glia_main_v1") (result i32) {body}))"#
        )
    };
    let binary = output(
        "i32.const 255 call $write if i32.const 1 return end
         i32.const 0 call $write if i32.const 1 return end
         i32.const 128 call $write",
    );
    let negative = output("i32.const -1 call $write");
    let overflow = output("i32.const 256 call $write");
    let propagate = output("i32.const 255 call $write");
    // This control succeeds only when the adapter returns exactly WriteError.
    let handle = output("i32.const 255 call $write i32.const 1 i32.ne");
    for (name, source, expected, stdout) in [
        (
            "alembic",
            include_str!("abi/alembic.wat"),
            Outcome::Unit,
            &[0xe2, 0x9a, 0x97, 0xef, 0xb8, 0x8f][..],
        ),
        ("propagate", &propagate, Outcome::Unit, &[255]),
        ("handle", &handle, Outcome::Failure, &[255]),
        ("binary", &binary, Outcome::Unit, &[255, 0, 128]),
        ("negative-byte", &negative, Outcome::Fault, &[]),
        ("overflow-byte", &overflow, Outcome::Fault, &[]),
        ("unit", include_str!("abi/unit.wat"), Outcome::Unit, &[]),
        ("once", ONCE, Outcome::Failure, &[]),
        (
            "bad-tag",
            r#"(module (func (export "glia_main_v1") (result i32) i32.const 2))"#,
            Outcome::Fault,
            &[],
        ),
        (
            "negative-tag",
            r#"(func (export "glia_main_v1") (result i32) i32.const -1)"#,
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
        let mut imports = Vec::new();
        for payload in wasmparser::Parser::new(0).parse_all(&component) {
            let payload = payload.unwrap();
            if let wasmparser::Payload::ComponentImportSection(section) = payload {
                imports.extend(section.into_iter().map(|item| item.unwrap().name.name));
            } else if let wasmparser::Payload::ComponentExportSection(exports) = payload {
                for export in exports {
                    assert_eq!(export.unwrap().name.name, "wasi:cli/run@0.3.0");
                }
            }
        }
        if source.contains("write_byte") {
            assert_eq!(imports, ["wasi:cli/types@0.3.0", "wasi:cli/stdout@0.3.0"]);
        } else {
            assert!(imports.is_empty());
        }
        let command = load(runtime, name).await.unwrap();
        let (status, out, err) =
            timeout(Duration::from_secs(30), invoke(&command, None, &[], false))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(status, i32::from(expected != Outcome::Unit), "{name}");
        fs::write(format!("{path}.stdout"), &out).unwrap();
        assert_eq!(out, stdout, "{name}");
        assert!(err.is_empty(), "{name}");
        check(pool.runtime_engine(), &component, expected, None).await;

        if name == "propagate" || name == "handle" {
            let failure = if name == "handle" {
                Outcome::Unit
            } else {
                Outcome::Failure
            };
            for injection in [Inject::Write, Inject::Flush] {
                check(pool.runtime_engine(), &component, failure, Some(injection)).await;
            }
        }
        if name == "propagate" {
            check(
                pool.runtime_engine(),
                &component,
                Outcome::Cancelled,
                Some(Inject::Block),
            )
            .await;
            check_statuses(pool, driver, assembler, std::str::from_utf8(&wat).unwrap()).await;
        }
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
            "wrong-write",
            r#"(module (import "glia.command.v1" "write_byte" (func (result i32)))
            (func (export "glia_main_v1") (result i32) i32.const 0))"#,
            "write_byte (i32) -> i32",
        ),
        (
            "io",
            include_str!("abi/copy-byte.wat"),
            "read_byte requires a byte I/O adapter",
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

    if std::env::var_os("GLIA_BULK_PROBE").is_some() {
        bulk::test(pool.runtime_engine(), driver, assembler).await;
    }
}

async fn check_statuses(
    pool: &TickedExecutor,
    driver: &executor::Client,
    assembler: &executor::Client,
    wat: &str,
) {
    // Wasmtime reports a flush error through both the stream and the
    // future. Override only the transfer status in two test components
    // so that omitting either check would turn a failure into success.
    let transfer = "local.get $writer call $complete";
    assert_eq!(wat.matches(transfer).count(), 1);
    for (case, status, injection) in [
        ("short-transfer", 0, Inject::Accept),
        ("completion-only", 16, Inject::Flush),
    ] {
        let control = wat.replace(transfer, &format!("{transfer} drop i32.const {status}"));
        let bytes = build(driver, assembler, "assemble", &control)
            .await
            .unwrap();
        fs::write(format!("target/glia/{case}.wat"), control).unwrap();
        fs::write(format!("target/glia/{case}.wasm"), &bytes).unwrap();
        check(
            pool.runtime_engine(),
            &bytes,
            Outcome::Failure,
            Some(injection),
        )
        .await;
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Inject {
    Write,
    Flush,
    Block,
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
        observed.attempts += 1;
        if self.injection == Inject::Write {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        observed.bytes.extend_from_slice(bytes);
        Poll::Ready(Ok(bytes.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.observed.lock().unwrap().flushes += 1;
        match self.injection {
            Inject::Flush => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            Inject::Block => {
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
async fn check(engine: RuntimeEngine, bytes: &[u8], expected: Outcome, injection: Option<Inject>) {
    let observed = Arc::new(Mutex::new(Observed::default()));
    let blocked = Arc::new(Notify::new());
    let stdout = Writer {
        injection: injection.unwrap_or(Inject::Accept),
        observed: observed.clone(),
        blocked: blocked.clone(),
    };
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(bytes.to_vec()),
        tokio::io::empty(),
        stdout,
        tokio::io::sink(),
        crate::support::filesystem_ownership(),
    );
    let completion = builder.filesystem_completion();
    let result = timeout(Duration::from_secs(30), async {
        let proc = builder.with_runtime_engine(engine).build().await.unwrap();
        let result = tokio::select! {
            result = proc.run() => Some(result),
            () = blocked.notified() => None, // Drop the Store during a pending flush.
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
    if let Some(injection) = injection {
        assert_eq!(observed.attempts, 1, "{injection:?}");
        if injection == Inject::Write {
            assert!(observed.bytes.is_empty());
            assert_eq!(observed.flushes, 0);
        } else {
            assert_eq!(observed.bytes, [255]);
            if injection == Inject::Block {
                // A pending flush can be polled repeatedly without another write.
                assert!(observed.flushes >= 1);
            } else {
                assert_eq!(observed.flushes, 1, "{injection:?}");
            }
        }
    }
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
}
