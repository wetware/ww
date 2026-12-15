//! Run with `make test-glia-stage`. The two P3 components use the production
//! launcher and 64 KiB child pipes. Only the harness can load images.
mod support;
#[path = "support/ticked_executor.rs"]
mod ticked_executor;

use std::time::Duration;
use tokio::time::timeout;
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
    let bytes =
        std::fs::read(format!("target/glia/{name}.wasm")).expect("make glia-stage-fixtures");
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
    driver: &executor::Client,
    tool: &executor::Client,
    mode: &str,
    input: &[u8],
) -> capnp::Result<(i32, Vec<u8>, Vec<u8>)> {
    let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
    let mut spawn = driver.spawn_request();
    spawn
        .get()
        .set_membrane(capnp_rpc::new_client(authority::MembraneServer::new(
            epoch,
            Tool(tool.clone()),
        )));
    spawn.get().set_pipe_stderr(true);
    let mut args = spawn.get().init_args(2);
    args.set(0, "driver");
    args.set(1, mode);
    let process = spawn.send().promise.await?.get()?.get_process()?;
    let stdin = process.stdin_request().send().pipeline.get_stream();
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
        collect(process.stdout_request().send().pipeline.get_stream()),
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
            let runtime = ww::launcher::create_runtime_client(
                false,
                authority::EpochGuard::fixed(authority::Epoch::zero()),
                pool.runtime_engine(),
                None,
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
                let (code, stdout, stderr) =
                    timeout(Duration::from_secs(30), invoke(&driver, &tool, mode, input))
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
        })
        .await;
}
