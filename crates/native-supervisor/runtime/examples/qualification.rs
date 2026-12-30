//! Disposable Linux qualification client for the prepared Process profile.
use anyhow::{ensure, Result};
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
use native_runtime::{native_capnp, system_capnp};
use std::os::unix::net::UnixDatagram;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
async fn drain(s: system_capnp::byte_stream::Client) -> Result<Vec<u8>> {
    let mut data = vec![];
    loop {
        let mut r = s.read_request();
        r.get().set_max_bytes(65536);
        let reply = r.send().promise.await?;
        let bytes = reply.get()?.get_data()?;
        if bytes.is_empty() {
            return Ok(data);
        }
        data.extend_from_slice(bytes);
        ensure!(data.len() < 1024 * 1024);
    }
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let a: Vec<_> = std::env::args().collect();
            ensure!(a.len() == 10 || a.len() == 11);
            let authority = a.len() == 11;
            let (events, sink) = UnixDatagram::pair()?;
            events.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
            let d: serde_json::Value = serde_json::from_slice(&std::fs::read(&a[2])?)?;
            let mut supervisor = {
                use native_protocol::launcher::{launch_prepared_observed, Config};
                let cfg = Config {
                    supervisor: a[5].clone().into(),
                    cell_binary: a[6].clone().into(),
                    store: a[7].clone().into(),
                    state_dir: a[8].clone().into(),
                    image: d["reference"].as_str().unwrap().into(),
                    cgroup_base: a[9].clone(),
                };
                launch_prepared_observed(&cfg, &a[1], sink)?
            };
            let stream = supervisor.take_stream()?;

            stream.set_nonblocking(true)?;
            let (r, w) = tokio::net::UnixStream::from_std(stream)?.into_split();
            let mut rpc = RpcSystem::new(
                Box::new(VatNetwork::new(
                    r.compat(),
                    w.compat_write(),
                    Side::Client,
                    Default::default(),
                )),
                None,
            );
            let executor: native_capnp::native_executor::Client = rpc.bootstrap(Side::Server);
            let disconnect = rpc.get_disconnector();
            let driver = tokio::task::spawn_local(rpc);
            let image = executor.image_request().send().promise.await?;
            let i = image.get()?;
            ensure!(
                i.get_digest()?.to_str()? == d["index_digest"]
                    && i.get_manifest_digest()?.to_str()? == d["manifest_digest"]
                    && i.get_config_digest()?.to_str()? == d["config_digest"]
                    && i.get_platform()?.to_str()? == "linux/arm64"
                    && i.get_cell_sha256()?.to_str()? == a[3]
                    && i.get_supports_wall_limit()
            );
            println!("READY");
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            ensure!(line.trim() == "GO");
            let script = std::fs::read_to_string(&a[4])?;
            let mut req = executor.spawn_request();
            let mut p = req.get();
            let mut argv = p.reborrow().init_args(3);
            argv.set(0, "/bin/sh");
            argv.set(1, "-ec");
            argv.set(2, &script);
            p.set_cwd("/");
            p.set_pipe_stderr(true);
            p.set_accept_clean_refusal(true);
            let mut limits = p.init_limits();
            limits.set_cpu_period_micros(100000);
            limits.set_cpu_quota_micros(180000);
            limits.set_pids_max(128);
            limits.set_memory_bytes((if authority { 2304 } else { 1536 }) << 20);
            limits.set_nofile(1024);
            limits.set_wall_millis(90000);
            let reply = req.send().promise.await?;
            let r = reply.get()?;
            if r.has_clean_refusal() {
                anyhow::bail!(
                    "refused: {}",
                    r.get_clean_refusal()?.get_reason()?.to_str()?
                );
            }
            ensure!(r.has_process() && r.get_instance_id()?.get_bytes()?.len() == 32);
            let proc = r.get_process()?;
            let id = r.get_instance_id()?.get_bytes()?;
            let id = id.iter().map(|b| format!("{b:02x}")).collect::<String>();
            eprintln!("instance={id}");
            let send = async {
                if !authority {
                    return Ok(());
                }
                let input = proc
                    .stdin_request()
                    .send()
                    .promise
                    .await?
                    .get()?
                    .get_stream()?;
                use std::io::Read;
                let start = std::time::Instant::now();
                let mut file = std::fs::File::open(&a[10])?;
                let mut buf = vec![0; 128 * 1024];
                let mut total = 0;
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    let mut req = input.write_request();
                    req.get().set_data(&buf[..n]);
                    req.send().promise.await?;
                    total += n;
                }
                input.close_request().send().promise.await?;
                eprintln!(
                    "transfer_bytes={total} transfer_ms={}",
                    start.elapsed().as_millis()
                );
                Ok::<_, anyhow::Error>(())
            };
            let out = proc
                .stdout_request()
                .send()
                .promise
                .await?
                .get()?
                .get_stream()?;
            let err = proc
                .stderr_request()
                .send()
                .promise
                .await?
                .get()?
                .get_stream()?;
            let (status, out, err, sent) = tokio::join!(
                proc.wait_request().send().promise,
                drain(out),
                drain(err),
                send
            );
            eprintln!(
                "{}{}",
                String::from_utf8_lossy(&out?),
                String::from_utf8_lossy(&err?)
            );
            let status = status?.get()?.get_exit_code();
            println!("EXIT {status}");
            let mut buf = [0; 4097];
            let n = events.recv(&mut buf)?;
            let report: serde_json::Value = serde_json::from_slice(&buf[..n])?;
            ensure!(report["version"] == 1 && report["instance"] == id);
            ensure!(report["pid"].as_i64().is_some_and(|p| p > 0));
            std::fs::write("termination.json", &buf[..n])?;
            sent?;
            {
                disconnect.await?;
                ensure!(supervisor.shutdown()?.success());
            }
            driver.await??;
            Ok(())
        })
        .await
}
