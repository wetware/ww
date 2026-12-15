//! Run with `make test-glia-stage`. The P3 components use the production
//! launcher and 64 KiB child pipes. Only the harness can load images.
#[path = "glia/core.rs"]
mod core_commands;
mod support;
#[path = "support/ticked_executor.rs"]
mod ticked_executor;

use cell::sched::MAX_COMPONENT_BYTES;
use std::fs;
use std::time::Duration;
use tokio::time::timeout;
use ww::services::{CompilationService, Service};
use ww::system_capnp::{byte_stream, executor, membrane, runtime};

struct Tool(executor::Client);

impl authority::GraftBuilder for Tool {
    fn build(
        &self,
        _: &authority::EpochGuard,
        mut graft: membrane::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        graft.set_peer_id(b"glia-test");
        let mut extra = graft.init_extras(1).get(0);
        extra.set_name("tool");
        extra
            .init_cap()
            .set_as_capability(self.0.client.clone().hook);
        Ok(())
    }
}

async fn load(runtime: &runtime::Client, name: &str) -> capnp::Result<executor::Client> {
    let bytes = fs::read(format!("target/glia/{name}.wasm")).expect("make glia-stage-fixtures");
    eprintln!("{name}: {} / {MAX_COMPONENT_BYTES} bytes", bytes.len());
    assert!(bytes.len() <= MAX_COMPONENT_BYTES, "{name}");
    let mut load = runtime.load_request();
    load.get().set_wasm(&bytes);
    load.send().promise.await?.get()?.get_executor()
}

async fn collect(stream: byte_stream::Client) -> capnp::Result<Vec<u8>> {
    let mut output = Vec::new();
    loop {
        let mut read = stream.read_request();
        read.get().set_max_bytes(64 * 1024);
        let reply = read.send().promise.await?;
        let data = reply.get()?.get_data()?;
        if data.is_empty() {
            return Ok(output);
        }
        output.extend_from_slice(data);
    }
}

async fn invoke(
    image: &executor::Client,
    tool: Option<(&executor::Client, &str)>,
    input: &[u8],
    close_stdout: bool,
) -> capnp::Result<(i32, Vec<u8>, Vec<u8>)> {
    let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
    let mut spawn = image.spawn_request();
    spawn.get().set_pipe_stderr(true);
    if let Some((tool, mode)) = tool {
        spawn
            .get()
            .set_membrane(capnp_rpc::new_client(authority::MembraneServer::new(
                epoch,
                Tool(tool.clone()),
            )));
        let mut args = spawn.get().init_args(2);
        args.set(0, "driver");
        args.set(1, mode);
    } else {
        spawn
            .get()
            .set_membrane(authority::membrane_client(epoch, b"command"));
    }
    let process = spawn.send().promise.await?.get()?.get_process()?;
    let stdin = process.stdin_request().send().pipeline.get_stream();
    let stdout = process.stdout_request().send().pipeline.get_stream();
    if close_stdout {
        stdout.close_request().send().promise.await?;
    }
    let send = async {
        for chunk in input.chunks(16 * 1024) {
            let mut write = stdin.write_request();
            write.get().set_data(chunk);
            write.send().promise.await?;
        }
        stdin.close_request().send().promise.await
    };
    let (_, out, err, waited) = tokio::try_join!(
        send,
        collect(stdout),
        collect(process.stderr_request().send().pipeline.get_stream()),
        process.wait_request().send().promise
    )?;
    Ok((waited.get()?.get_exit_code(), out, err))
}

#[tokio::test]
#[ignore = "requires make glia-stage-fixtures"]
async fn real_cell_stage() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let pool = ticked_executor::TickedExecutor::new();
            // Compile each image once at load, then spawn fresh instances.
            let (compile_tx, request_rx) = tokio::sync::mpsc::channel(1);
            let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(());
            let compiler = tokio::task::spawn_blocking(move || {
                CompilationService { request_rx }.run(shutdown_rx)
            });
            let runtime = ww::launcher::create_runtime_client(
                false,
                authority::EpochGuard::fixed(authority::Epoch::zero()),
                pool.runtime_engine(),
                Some(compile_tx),
                ww::rpc::CachePolicy::Shared,
                support::filesystem_resources(),
            );
            let driver = load(&runtime, "driver").await.unwrap();
            let tool = load(&runtime, "tool").await.unwrap();
            let large: Vec<_> = (0..=255u8).cycle().take(256 * 1024 + 3).collect();
            for (mode, input, failure) in [
                ("copy", &[][..], ""),
                ("copy", &[0, 0xff, 0x80, 0, 0xfe], ""),
                ("pressure", &large, ""),
                ("fail", &large, "Exit(1)"),
                ("early", &large, "Transport"),
                ("reject", &large, "Exit(1)"),
                ("cancel", &large, "CancelledAfterSpawn(137)"),
                ("overflow", &[], "OutputTooLarge"),
                ("stderr-overflow", &[], "DiagnosticsTooLarge"),
            ] {
                let (code, stdout, stderr) = timeout(
                    Duration::from_secs(30),
                    invoke(&driver, Some((&tool, mode)), input, false),
                )
                .await
                .unwrap_or_else(|_| panic!("timeout in {mode}"))
                .unwrap();
                let message = String::from_utf8_lossy(&stderr);
                assert!(stderr.len() < 17 * 1024);
                if failure.is_empty() {
                    assert_eq!(code, 0, "{mode}: {message}");
                    assert_eq!(stdout.len(), input.len());
                    assert_eq!(stdout, input);
                } else {
                    assert_ne!(code, 0, "{mode}");
                    assert!(stdout.is_empty(), "{mode} published bytes");
                    assert!(
                        message.contains(failure),
                        "{mode}: {}",
                        String::from_utf8_lossy(&stderr[stderr.len().saturating_sub(256)..])
                    );
                }
                if mode == "reject" {
                    assert!(
                        message.starts_with("rejected before reading stdin\n"),
                        "{message}"
                    );
                } else if matches!(mode, "pressure" | "fail") {
                    assert!(message.starts_with("fixture diagnostic\n"));
                    assert!(stderr[16 * 1024..].starts_with(b"[truncated]\n"));
                } else if mode == "copy" {
                    assert!(stderr.is_empty());
                }
            }

            let assembler = load(&runtime, "assembler").await.unwrap();
            commands(&runtime, &driver, &assembler).await;
            core_commands::test(&pool, &runtime, &driver, &assembler).await;
            drop(shutdown_tx);
            compiler.await.unwrap().unwrap();
        })
        .await;
}

async fn commands(
    runtime: &runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    const COMMAND: &str = include_str!("fixtures/counted-start-component.wat");
    const PURE: &str = include_str!("../doc/glia/evidence/commands/runtime-pure.wat");
    let with_item = |item: &str| COMMAND.replacen("(component", &format!("(component {item}"), 1);
    for (name, source, failure) in [
        ("simd", include_str!("glia/simd.wat").to_owned(), ""),
        ("command", COMMAND.to_owned(), ""),
        ("pure", PURE.to_owned(), ""),
        ("malformed", "(component".to_owned(), "WAT"),
        (
            "wrong-run",
            COMMAND.replace(r#""run" (func $run)"#, r#""other" (func $run)"#),
            "wasi:cli/run",
        ),
        (
            "sync-run",
            r#"(component
                (core module $m (func (export "run") (result i32) i32.const 0))
                (core instance $i (instantiate $m))
                (func $run (result (result)) (canon lift (core func $i "run")))
                (instance (export "wasi:cli/run@0.3.0") (export "run" (func $run))))"#
                .into(),
            "async func",
        ),
        (
            "forbidden",
            with_item(r#"(import "example:test/other" (instance))"#),
            "disallowed import example:test/other",
        ),
        (
            "wrong-type",
            with_item(
                r#"(import "wasi:cli/stdin@0.3.0" (instance (export "read-via-stream" (func (result u32)))))"#,
            ),
            "incompatible import wasi:cli/stdin@0.3.0",
        ),
        (
            "custom-pages",
            with_item("(core module (memory 1 (pagesize 1)))"),
            "validation",
        ),
    ] {
        let path = format!("target/glia/{name}");
        fs::write(format!("{path}.wat"), &source).unwrap();
        let (status, wasm, stderr) = timeout(
            Duration::from_secs(120),
            invoke(
                driver,
                Some((assembler, "assemble")),
                source.as_bytes(),
                false,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("timeout in {name}"))
        .unwrap();
        fs::write(format!("{path}.wasm"), &wasm).unwrap();
        fs::write(format!("{path}.stderr"), &stderr).unwrap();
        let message = String::from_utf8_lossy(&stderr);
        if !failure.is_empty() {
            assert_ne!(status, 0, "{name}");
            assert!(wasm.is_empty(), "{name} published bytes");
            assert!(
                message.contains("assembler") && message.contains(failure),
                "{name}: {message}"
            );
            continue;
        }
        assert_eq!(status, 0, "{name}: {message}");
        assert!(stderr.is_empty(), "{name}: {message}");
        // Independent encoding catches any extra component wrapper.
        assert_eq!(wasm, wat::parse_str(&source).unwrap());

        // Only the harness can load the result. The command gets no tool grant.
        let command = load(runtime, name).await.unwrap();
        let (input, expected): (&[u8], &[u8]) = if name == "pure" {
            (b"2", b"42")
        } else {
            (b"", b"")
        };
        let (status, out, err) = timeout(
            Duration::from_secs(30),
            invoke(&command, None, input, false),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(status, 0, "{name}: {}", String::from_utf8_lossy(&err));
        assert_eq!(out, expected);
        assert!(err.is_empty());
    }

    // Close the destination before sending valid WAT. Assembly succeeds but publication fails.
    let (status, _, stderr) = timeout(
        Duration::from_secs(120),
        invoke(
            driver,
            Some((assembler, "assemble")),
            COMMAND.as_bytes(),
            true,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let message = String::from_utf8_lossy(&stderr);
    assert_ne!(status, 0, "{message}");
    assert!(message.contains("final output transfer"), "{message}");
}
