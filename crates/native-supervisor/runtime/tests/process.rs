//! Run only on a disposable arm64 Linux machine with a delegated cgroup.
//! WW_TEST_STORE names the prepared Alpine store. WW_TEST_CGROUP is the
//! absolute path inside cgroup2. Use a static native-cell in the Alpine image.
#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use anyhow::{ensure, Context, Result};
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
use native_protocol::launcher::{launch_prepared_observed, Config};
use native_runtime::{
    native_capnp::native_executor::Client as Executor,
    system_capnp::{byte_stream::Client as Stream, membrane, process::Client as Process},
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use std::{env, fs};
use tokio::time::{sleep, timeout};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

const IMAGE: &str = "docker.io/library/alpine@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f";
const STORE_PIN: &str = "c2fd2d92094a5bae298f9420c88b873a9318064faaa58948b1fa7517d703bc1c";
const TREE: &str = "sleep 30 & printf R; wait";
const NORMAL_MS: u64 = 10_000;

struct Withheld(Rc<Cell<bool>>);

impl membrane::Server for Withheld {
    fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        _: membrane::GraftResults,
    ) -> impl std::future::Future<Output = capnp::Result<()>> + 'static {
        self.0.set(true);
        capnp::capability::Promise::err(capnp::Error::failed("withheld".into()))
    }
}

struct Host {
    admitted: RefCell<VecDeque<String>>,
    executor: Executor,
    membrane: membrane::Client,
    groups: PathBuf,
    state: PathBuf,
}

impl Host {
    async fn spawn(&self, script: &str, wall: u64, bind: bool) -> Result<Process> {
        self.command("/bin/sh", script, wall, bind).await
    }

    async fn command(
        &self,
        executable: &str,
        script: &str,
        wall: u64,
        bind: bool,
    ) -> Result<Process> {
        self.dispatch(executable, script, wall, bind, false)
            .await?
            .map_err(anyhow::Error::msg)
    }

    async fn trial(&self, script: &str) -> Result<Result<Process, String>> {
        self.dispatch("/bin/sh", script, NORMAL_MS, false, true)
            .await
    }

    async fn refusal(&self, script: &str, expected: &str) -> Result<()> {
        let reason = self
            .trial(script)
            .await?
            .err()
            .context("unexpected Process")?;
        ensure!(reason.contains(expected), "wrong refusal {reason}");
        eprintln!("verified refusal {reason}");
        Ok(())
    }

    async fn dispatch(
        &self,
        executable: &str,
        script: &str,
        wall: u64,
        bind: bool,
        opt_in: bool,
    ) -> Result<Result<Process, String>> {
        let mut req = self.executor.spawn_request();
        let mut p = req.get();
        let mut args = p.reborrow().init_args(3);
        for (i, arg) in [executable, "-c", script].into_iter().enumerate() {
            args.set(i as u32, arg);
        }
        p.reborrow().init_env(1).set(0, "PATH=/usr/bin:/bin");
        p.set_cwd("/");
        p.set_accept_clean_refusal(opt_in);
        p.set_pipe_stderr(true);
        if bind {
            let mut item = p.reborrow().init_binds(1).get(0);
            item.set_source(self.state.to_str().context("non-UTF8 state")?);
            item.set_target("/work");
            item.set_readonly(true);
        }
        let mut limits = p.init_limits();
        limits.set_memory_bytes(32 << 20);
        limits.set_pids_max(5);
        limits.set_cpu_quota_micros(50_000);
        limits.set_cpu_period_micros(100_000);
        limits.set_nofile(64);
        limits.set_wall_millis(wall);
        let response = req.send().promise.await?;
        let r = response.get()?;
        if r.has_clean_refusal() {
            ensure!(
                opt_in && !r.has_instance_id() && !r.has_process(),
                "mixed refusal"
            );
            return Ok(Err(r.get_clean_refusal()?.get_reason()?.to_str()?.into()));
        }
        ensure!(r.has_process() && r.get_instance_id()?.get_bytes()?.len() == 32);
        // This fixture has one backend slot and consumes records in spawn order.
        self.admitted
            .borrow_mut()
            .push_back(hex::encode(r.get_instance_id()?.get_bytes()?));
        Ok(Ok(r.get_process()?))
    }

    // Inspect the delegated hierarchy from the caller's namespaces. Tests use
    // one live Cell per supervisor so the bundle names the exact cgroup.
    fn observe(&self) -> Result<Observation> {
        let mut dirs = fs::read_dir(self.state.join("bundles"))?;
        let id = dirs.next().context("no live bundle")??.file_name();
        ensure!(dirs.next().is_none());
        let group = self.groups.join(&id);
        for (file, value) in [
            ("memory.max", "33554432"),
            ("memory.swap.max", "0"),
            ("pids.max", "5"),
            ("cpu.max", "50000 100000"),
        ] {
            ensure!(
                fs::read_to_string(group.join(file))?.trim() == value,
                "{file}"
            );
        }
        for kind in ["containers", "overlays"] {
            ensure!(
                self.state.join(kind).join(&id).is_dir(),
                "missing live {kind}"
            );
        }
        let pids = fs::read_to_string(group.join("cgroup.procs"))?
            .lines()
            .map(str::parse)
            .collect::<Result<Vec<u32>, _>>()?;
        ensure!(!pids.is_empty());
        eprintln!("live group={} pids={pids:?}", group.display());
        Ok(Observation { group, pids })
    }

    fn clean(&self) -> Result<()> {
        for kind in ["containers", "bundles", "overlays"] {
            let path = self.state.join(kind);
            if path.try_exists()? {
                ensure!(fs::read_dir(path)?.next().is_none(), "leaked {kind}");
            }
        }
        Ok(())
    }
}

struct Observation {
    group: PathBuf,
    pids: Vec<u32>,
}

impl Observation {
    fn gone(&self, host: &Host) -> Result<()> {
        ensure!(!self.group.try_exists()?, "leaked cgroup {:?}", self.group);
        for pid in &self.pids {
            ensure!(
                !Path::new(&format!("/proc/{pid}")).try_exists()?,
                "live pid {pid}"
            );
        }
        host.clean()
    }

    async fn event(&self, file: &str, key: &str) -> Result<()> {
        timeout(Duration::from_secs(3), async {
            loop {
                for line in fs::read_to_string(self.group.join(file))?.lines() {
                    if let Some((name, value)) = line.split_once(' ') {
                        if name == key && value.parse::<u64>()? > 0 {
                            eprintln!("{file}: {line}");
                            return Ok::<_, anyhow::Error>(());
                        }
                    }
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .with_context(|| format!("no {key} in {file}"))?
    }
}

async fn read(stream: &Stream) -> Result<Vec<u8>> {
    let mut req = stream.read_request();
    req.get().set_max_bytes(64);
    Ok(req.send().promise.await?.get()?.get_data()?.to_vec())
}

async fn ready(process: &Process) -> Result<Stream> {
    let stdout = process
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    ensure!(read(&stdout).await? == b"R", "missing readiness byte");
    Ok(stdout)
}

async fn wait(process: &Process) -> Result<i32> {
    Ok(process
        .wait_request()
        .send()
        .promise
        .await?
        .get()?
        .get_exit_code())
}

async fn stdio(host: &Host) -> Result<()> {
    ensure!(host
        .dispatch("/missing", "exit 0", NORMAL_MS, false, true)
        .await?
        .is_err());
    let one = host.spawn("exit 1", NORMAL_MS, false).await?;
    ensure!(wait(&one).await? == 1);
    host.clean()?;
    for invalid in ["/missing", "/etc/passwd", "sh", "/bin"] {
        ensure!(host
            .command(invalid, "exit 0", NORMAL_MS, false)
            .await
            .is_err());
        host.clean()?;
    }
    for (wall, bind) in [(0, false), (NORMAL_MS, true)] {
        ensure!(
            host.spawn("exit 0", wall, bind).await.is_err(),
            "accepted invalid request"
        );
        host.clean()?;
    }
    let start = Instant::now();
    let script = r#"
        test ! -e /proc/self/fd/3 && test "$(ulimit -n)" = 64 || exit 90
        test ! -e /sys/devices && test ! -e /dev/mem || exit 91
        grep -q '^Seccomp:[[:space:]]*2$' /proc/self/status || exit 92
        grep -q '^CapEff:[[:space:]]*0*$' /proc/self/status || exit 93
        test -d /work && test -w /work && touch /work/ephemeral || exit 94
        test "$(stat -c %u:%g:%a /etc/shadow)" = 0:42:640 || exit 95
        printf R; cat; printf '\000\377' >&2; exit 23
    "#;
    let process = host.spawn(script, NORMAL_MS, false).await?;
    let out = ready(&process).await?;
    eprintln!("spawn to first output {:?}", start.elapsed());
    let live = host.observe()?;
    ensure!(process.bootstrap_request().send().promise.await.is_err());
    let err = process
        .stderr_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let input = process
        .stdin_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    // The blocked cat keeps these waits pending until stdin closes.
    ensure!(timeout(Duration::from_millis(25), wait(&process))
        .await
        .is_err());
    let first = process.wait_request().send().promise;
    let second = process.wait_request().send().promise;
    let mut write = input.write_request();
    write.get().set_data(b"\0\xff");
    write.send().promise.await?;
    input.close_request().send().promise.await?;
    ensure!(first.await?.get()?.get_exit_code() == 23);
    live.gone(host)?;
    ensure!(second.await?.get()?.get_exit_code() == 23 && wait(&process).await? == 23);
    for stream in [out, err] {
        let mut bytes = vec![];
        loop {
            let chunk = read(&stream).await?;
            if chunk.is_empty() {
                break;
            }
            bytes.extend(chunk);
            ensure!(bytes.len() <= 2);
        }
        ensure!(bytes == b"\0\xff");
    }
    Ok(())
}

async fn limits(host: &Host) -> Result<()> {
    // All probes use bounded workloads. The outer shell holds the cgroup
    // open while the caller inspects kernel counters.
    let fresh = host
        .spawn("test ! -e /work/ephemeral", NORMAL_MS, false)
        .await?;
    ensure!(wait(&fresh).await? == 0, "overlay persisted across spawns");
    for (script, file, key) in [
        ("printf R; while :; do :; done", "cpu.stat", "nr_throttled"),
        (
            "printf R; sh -c 'sleep 10 & sleep 10 & sleep 10 & sleep 10 & wait'; read x",
            "pids.events",
            "max",
        ),
        (
            r#"printf R; awk 'BEGIN { x="a"; for(i=0;i<26;i++) x=x x; print length(x) }'; read x"#,
            "memory.events",
            "oom_kill",
        ),
    ] {
        let p = host.spawn(script, NORMAL_MS, false).await?;
        ready(&p).await?;
        let live = host.observe()?;
        live.event(file, key).await?;
        p.kill_request().send().promise.await?;
        ensure!(wait(&p).await? == 137);
        live.gone(host)?;
    }
    Ok(())
}

async fn trees(host: &Host) -> Result<()> {
    for mode in ["kill", "last owner", "timeout"] {
        let ms = if mode == "timeout" { 1000 } else { NORMAL_MS };
        let start = Instant::now();
        let process = host.spawn(TREE, ms, false).await?;
        let _stream = ready(&process).await?;
        let live = host.observe()?;
        ensure!(live.pids.len() >= 2, "missing sleeping descendant");
        let done = process.wait_request().send().promise;
        let stop = Instant::now();
        if mode == "kill" {
            process.kill_request().send().promise.await?;
        }
        if mode == "last owner" {
            drop(process);
        }
        ensure!(
            timeout(Duration::from_secs(4), done)
                .await??
                .get()?
                .get_exit_code()
                == 137
        );
        live.gone(host)?;
        if mode == "timeout" {
            ensure!(start.elapsed() >= Duration::from_millis(ms));
        }
        eprintln!("{mode} through cleanup {:?}", stop.elapsed());
    }
    Ok(())
}

fn correlate(report: &serde_json::Value, expected: &str) -> Result<()> {
    ensure!(
        report["instance"].as_str() == Some(expected),
        "wrong termination instance"
    );
    Ok(())
}

#[test]
fn rejects_substituted_instance() {
    let report = serde_json::json!({"instance": "ab".repeat(32)});
    correlate(&report, &"ab".repeat(32)).unwrap();
    assert!(correlate(&report, &"ac".repeat(32)).is_err());
}

fn event(
    events: &std::os::unix::net::UnixDatagram,
    verified: bool,
    accepted: Option<&Host>,
) -> Result<serde_json::Value> {
    let mut bytes = [0; 4097];
    let len = events.recv(&mut bytes)?;
    ensure!(len <= 4096);
    let value: serde_json::Value = serde_json::from_slice(&bytes[..len])?;
    eprintln!("termination {value}");
    ensure!(value["version"] == 1 && value["cleanup_verified"] == verified);
    ensure!(value["trace"]["exit"]["raw"].is_i64());
    if let Some(host) = accepted {
        let next = host
            .admitted
            .borrow_mut()
            .pop_front()
            .context("unexpected termination")?;
        correlate(&value, &next)?;
    }
    Ok(value)
}

// A backend-only stress test. Ordinary Host transactions always disconnect.
// A stream and its outstanding operations must not keep the Process alive.
async fn release_without_wait(
    host: &Host,
    events: &std::os::unix::net::UnixDatagram,
    pid: u32,
) -> Result<()> {
    let count = || -> Result<usize> {
        Ok(fs::read_dir(format!("/proc/{pid}/fd"))?
            .collect::<std::io::Result<Vec<_>>>()?
            .len())
    };
    host.executor.image_request().send().promise.await?;
    let baseline = count()?;
    let mut ids = std::collections::BTreeSet::new();
    for round in 0..6 {
        let p = host.spawn(TREE, NORMAL_MS, false).await?;
        let out = ready(&p).await?;
        let live = host.observe()?;
        ensure!(live.pids.len() >= 2);
        let err = p
            .stderr_request()
            .send()
            .promise
            .await?
            .get()?
            .get_stream()?;
        let input = p
            .stdin_request()
            .send()
            .promise
            .await?
            .get()?
            .get_stream()?;
        let mut write = input.write_request();
        write.get().set_data(&vec![1; 512 * 1024]);
        // Dispatch all three requests before the image barrier. Constructing
        // an async block alone would defer send() until after the barrier.
        let request = |stream: &Stream| {
            let mut req = stream.read_request();
            req.get().set_max_bytes(64);
            req.send().promise
        };
        let stdout = request(&out);
        let stderr = request(&err);
        let stdin = write.send().promise;
        let mut pending_wait = Box::pin(p.wait_request().send().promise);
        let mut pending = Box::pin(async move {
            tokio::select! {
                _ = stdout => (),
                _ = stderr => (),
                _ = stdin => (),
            }
        });
        tokio::select! {
            biased;
            _ = &mut pending => anyhow::bail!("unexpected I/O completion"),
            _ = &mut pending_wait => anyhow::bail!("unexpected wait completion"),
            result = host.executor.image_request().send().promise => { result?; }
        }
        if round % 2 == 0 {
            drop(pending);
            drop(pending_wait);
            drop(p);
        } else {
            drop(p);
            drop(pending);
            drop(pending_wait);
        }
        timeout(Duration::from_secs(3), async {
            while live.group.exists() || host.clean().is_err() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        live.gone(host)?;
        host.executor.image_request().send().promise.await?;
        let report = event(events, true, Some(host))?;
        ensure!(report["trace"]["first_kill"]["trigger"] == "last_owner");
        ensure!(report["trace"]["exit"]["signal"] == 9);
        ensure!(ids.insert(
            report["instance"]
                .as_str()
                .context("missing instance")?
                .to_owned()
        ));
        drop((out, err, input));
        timeout(Duration::from_secs(2), async {
            loop {
                host.executor.image_request().send().promise.await?;
                if count()? == baseline {
                    return Ok::<_, anyhow::Error>(());
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await??;
        eprintln!("released without wait round={round} supervisor_fds={baseline}");
    }
    Ok(())
}

/// Runs only with the instrumented binary from tests/startup.patch.
async fn startup_faults(
    host: &Host,
    supervisor: &mut native_protocol::launcher::Supervisor,
    disconnect: std::os::unix::net::UnixStream,
    scenario: &str,
) -> Result<()> {
    let group = |n| host.groups.join(format!("wwc-{}-{n}", supervisor.id()));
    let idle = |n| -> Result<()> {
        ensure!(!group(n).try_exists()?, "residual cgroup");
        let snapshot = host.state.join("startup-pids");
        if n == 2 || n == 4 {
            let pids = fs::read_to_string(&snapshot)?;
            ensure!(pids.lines().count() >= 2);
            for pid in pids.lines() {
                let pid: u32 = pid.parse()?;
                ensure!(!Path::new(&format!("/proc/{pid}")).try_exists()?);
            }
            eprintln!("startup tree gone {pids:?}");
            fs::remove_file(snapshot)?;
        }
        host.clean()
    };
    match scenario {
        "failed-delete" => {
            host.refusal("exit 0 #exec", "adapter exec").await?;
            idle(0)?;
            ensure!(wait(&host.spawn("exit 1", NORMAL_MS, false).await?).await? == 1);
            idle(1)?;
            host.refusal("sleep 2 & wait #save", "post-notification")
                .await?;
            idle(2)?;
            host.refusal("exit 0 #verify", "RLIMIT_NOFILE").await?;
            idle(3)?;
            // Even when all directories have vanished, a failed delete
            // cannot be turned into an idle-slot attestation.
            let error = host
                .trial("sleep 2 & wait #delete")
                .await
                .err()
                .context("missing delete failure")?;
            ensure!(
                error.to_string().contains("post-notification")
                    && error.to_string().contains("delete failure")
            );
            idle(4)?;
        }
        "partial" => {
            ensure!(host.trial("exit 0 #partial").await.is_err());
            idle(0)?;
        }
        "cancel" | "disconnect" => {
            let mut pending =
                Box::pin(host.dispatch("/bin/sh", "sleep 30 & wait #pending", 1500, false, true));
            let live = tokio::select! {
                _ = &mut pending => anyhow::bail!("published before adapter acknowledgement"),
                observation = async {
                    loop {
                        if let Ok(live) = host.observe() {
                            if live.pids.len() >= 2 { break live; }
                        }
                        sleep(Duration::from_millis(5)).await;
                    }
                } => observation,
            };
            ensure!(
                host.trial("exit 0").await.is_err(),
                "admitted during pending startup"
            );
            if scenario == "cancel" {
                drop(pending);
                // Even if the RPC implementation only drops the response,
                // the independent wall limit must still terminate the tree.
                timeout(Duration::from_secs(4), async {
                    while live.group.exists() {
                        sleep(Duration::from_millis(5)).await;
                    }
                })
                .await?;
                live.gone(host)?;
                ensure!(wait(&host.spawn("exit 1", NORMAL_MS, false).await?).await? == 1);
            }
            disconnect.shutdown(std::net::Shutdown::Both)?;
            while supervisor.try_wait()?.is_none() {
                sleep(Duration::from_millis(5)).await;
            }
            ensure!(supervisor.try_wait()?.unwrap().success());
            live.gone(host)?;
            fs::remove_dir(&host.state)?;
            eprintln!("startup {scenario} verified");
            return Ok(());
        }
        _ => anyhow::bail!("unknown scenario"),
    }
    ensure!(
        host.trial("exit 0").await.is_err(),
        "reused quarantined slot"
    );
    disconnect.shutdown(std::net::Shutdown::Both)?;
    while supervisor.try_wait()?.is_none() {
        sleep(Duration::from_millis(5)).await;
    }
    ensure!(
        !supervisor.try_wait()?.unwrap().success(),
        "uncertain shutdown succeeded"
    );
    host.clean()?;
    // The test patches inject no persistent state. Remove only the known
    // session files after independently checking every per-job directory.
    fs::remove_file(host.state.join("adapter/cell"))?;
    for name in ["adapter", "containers", "bundles", "overlays"] {
        fs::remove_dir(host.state.join(name))?;
    }
    fs::remove_dir(&host.state)?;
    eprintln!("{scenario} refused reuse and failed shutdown");
    Ok(())
}

async fn run(fault: Option<&str>, interrupt: bool) -> Result<()> {
    let state = env::temp_dir().join(format!("ww-native-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&state)?;
    let config = Config {
        supervisor: env::var_os("WW_TEST_SUPERVISOR")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_ww-native-supervisor").into())
            .into(),
        cell_binary: env::var_os("WW_TEST_ADAPTER")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_native-cell").into())
            .into(),
        store: env::var("WW_TEST_STORE")?.into(),
        state_dir: state.clone(),
        image: IMAGE.into(),
        cgroup_base: env::var("WW_TEST_CGROUP")?,
    };
    let start = Instant::now();
    let (events, writer) = std::os::unix::net::UnixDatagram::pair()?;
    events.set_nonblocking(true)?;
    let mut supervisor = launch_prepared_observed(&config, STORE_PIN, writer)?;
    let socket = supervisor.take_stream()?;
    let disconnect = socket.try_clone()?;
    socket.set_nonblocking(true)?;
    let (reader, writer) = tokio::net::UnixStream::from_std(socket)?.into_split();
    let network = VatNetwork::new(
        reader.compat(),
        writer.compat_write(),
        Side::Client,
        Default::default(),
    );
    let mut rpc = RpcSystem::new(Box::new(network), None);
    let graft = Rc::new(Cell::new(false));
    let host = Host {
        admitted: RefCell::default(),
        executor: rpc.bootstrap(Side::Server),
        membrane: capnp_rpc::new_client(Withheld(graft.clone())),
        groups: Path::new("/sys/fs/cgroup").join(config.cgroup_base.trim_start_matches('/')),
        state,
    };
    let driver = tokio::task::spawn_local(rpc);
    let response = host.executor.image_request().send().promise.await?;
    let image = response.get()?;
    ensure!(image.get_digest()?.to_str()? == IMAGE.split_once('@').unwrap().1);
    ensure!(image.get_platform()?.to_str()? == "linux/arm64" && image.get_supports_wall_limit());
    ensure!(
        image.get_manifest_digest()?.to_str()?
            == "sha256:e233f2058b0628266762f745a2c17e623b418e0090f47d223909d1f9a7d4367e"
    );
    ensure!(
        image.get_config_digest()?.to_str()?
            == "sha256:062964a69725bb96611dae2ac911a5a1ab3f8d32fe6f096f267d77f09e55a99c"
    );
    use sha2::{Digest, Sha256};
    ensure!(
        image.get_cell_sha256()?.to_str()?
            == hex::encode(Sha256::digest(fs::read(&config.cell_binary)?))
    );
    eprintln!("setup {:?}", start.elapsed());
    if let Some(scenario) = fault {
        startup_faults(&host, &mut supervisor, disconnect, scenario).await?;
        let _disconnected = timeout(Duration::from_secs(2), driver).await??;
        let count = match scenario {
            "failed-delete" => 5,
            "cancel" => 2,
            "disconnect" => 1,
            "partial" => 0, // No tracked init, hence no fabricated wait status.
            _ => unreachable!(),
        };
        for index in 0..count {
            // Only these two control jobs returned a Process. A refusal
            // or an abandoned startup does not publish an instance ID.
            let accepted = matches!(scenario, "failed-delete" | "cancel") && index == 1;
            let report = event(
                &events,
                scenario != "failed-delete" || index != 4,
                accepted.then_some(&host),
            )?;
            eprintln!(
                "startup {scenario} record={index} verified={}",
                report["cleanup_verified"]
            );
        }
        ensure!(host.admitted.borrow().is_empty());
        ensure!(events.recv(&mut [0]).unwrap_err().kind() == std::io::ErrorKind::WouldBlock);
        return Ok(());
    }
    if !interrupt {
        let mut forbidden = host.executor.spawn_request();
        forbidden.get().set_membrane(host.membrane.clone());
        ensure!(forbidden
            .send()
            .promise
            .await
            .err()
            .context("unexpected acceptance")?
            .to_string()
            .contains("Membrane"));
        let normal = host.spawn("exit 137", NORMAL_MS, false).await?;
        ensure!(wait(&normal).await? == 137);
        let event_137 = event(&events, true, Some(&host))?;
        ensure!(event_137["trace"]["exit"]["raw"] == 137 << 8);
        ensure!(event_137["trace"]["exit"]["code"] == 137);
        ensure!(event_137["trace"]["exit"]["signal"].is_null());
        ensure!(event_137["trace"]["first_kill"].is_null());
        drop(normal);
        // A separate workload exhausts its own cgroup without a kill RPC.
        let pressure = host
            .spawn(
                r#"exec awk 'BEGIN { x="a"; for(i=0;i<26;i++) x=x x }'"#,
                NORMAL_MS,
                false,
            )
            .await?;
        ensure!(wait(&pressure).await? == 137);
        let oom = event(&events, true, Some(&host))?;
        ensure!(oom["trace"]["exit"]["signal"] == 9);
        ensure!(oom["trace"]["first_kill"].is_null());
        ensure!(oom["before_delete"]["events_local"]
            .as_str()
            .is_some_and(|s| s.lines().any(|l| l == "oom_kill 1")));
        drop(pressure);
        stdio(&host).await.context("stdio")?;
        limits(&host).await.context("limits")?;
        trees(&host).await.context("trees")?;
        let mut triggers = std::collections::BTreeSet::new();
        let mut oom_seen = false;
        // Two tracked stdio jobs, four limit probes and three trees.
        // Preflight refusals have no tracked init or termination record.
        let mut ids = std::collections::BTreeSet::new();
        for _ in 0..9 {
            let event = event(&events, true, Some(&host))?;
            ensure!(ids.insert(
                event["instance"]
                    .as_str()
                    .context("missing instance")?
                    .to_owned()
            ));
            let trace = &event["trace"];
            ensure!(event["instance"].as_str().is_some_and(|id| id.len() == 64));
            ensure!(trace["cleanup_kill"][1]["ok"] == true);
            ensure!(trace["admission"]["max"] == "33554432");
            if let Some(trigger) = trace["first_kill"]["trigger"].as_str() {
                ensure!(trace["first_kill"]["result"]["ok"] == true);
                ensure!(trace["exit"]["signal"] == 9 && trace["exit"]["raw"] == 9);
                if trigger == "deadline" {
                    ensure!(trace["selected"] == "deadline");
                    ensure!(trace["deadline_fired_us"].as_u64().unwrap() >= 1_000_000);
                }
                triggers.insert(trigger.to_owned());
            }
            oom_seen |= event["before_delete"]["events"]
                .as_str()
                .is_some_and(|s| s.lines().any(|l| l == "oom_kill 1"));
        }
        ensure!(oom_seen, "missing OOM evidence");
        for t in ["explicit", "last_owner", "deadline"] {
            ensure!(triggers.contains(t), "missing {t}");
        }
        release_without_wait(&host, &events, supervisor.id()).await?;
    }
    ensure!(!graft.get(), "wrong Membrane delivery");
    let p = host.spawn(TREE, NORMAL_MS, false).await?;
    let out = ready(&p).await?;
    let err = p
        .stderr_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let input = p
        .stdin_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let live = host.observe()?;
    ensure!(live.pids.len() >= 2);
    let mut pending_wait = Box::pin(p.wait_request().send().promise);
    let mut pending_stdout = Box::pin({
        let mut req = out.read_request();
        req.get().set_max_bytes(1);
        req.send().promise
    });
    let mut pending_stderr = Box::pin({
        let mut req = err.read_request();
        req.get().set_max_bytes(1);
        req.send().promise
    });
    let mut pending_stdin = Box::pin({
        let mut req = input.write_request();
        req.get().set_data(&vec![9; 512 * 1024]);
        req.send().promise
    });
    tokio::select! {
        biased;
        _ = &mut pending_wait => anyhow::bail!("wait completed before stop"),
        _ = &mut pending_stdout => anyhow::bail!("stdout completed before stop"),
        _ = &mut pending_stderr => anyhow::bail!("stderr completed before stop"),
        _ = &mut pending_stdin => anyhow::bail!("stdin completed before stop"),
        _ = sleep(Duration::from_millis(150)) => {}
    }
    if interrupt {
        // SAFETY: this test owns the unreaped supervisor.
        ensure!(unsafe { libc::kill(supervisor.id() as i32, libc::SIGTERM) } == 0);
    } else {
        disconnect.shutdown(std::net::Shutdown::Both)?;
    }
    let status = loop {
        if let Some(status) = supervisor.try_wait()? {
            break status;
        }
        sleep(Duration::from_millis(10)).await;
    };
    ensure!(status.success(), "supervisor {status}");
    let _disconnected = timeout(Duration::from_secs(2), driver).await??;
    live.gone(&host)?;
    let (wait_result, out_result, err_result, in_result) = timeout(Duration::from_secs(3), async {
        tokio::join!(pending_wait, pending_stdout, pending_stderr, pending_stdin)
    })
    .await
    .context("pending RPCs survived supervisor stop")?;
    if let Ok(response) = &wait_result {
        ensure!(
            response.get()?.get_exit_code() == 137,
            "unexpected pending wait result"
        );
    }
    eprintln!(
        "pending RPCs retired wait={} stdout={} stderr={} stdin={}",
        if wait_result.is_ok() { "137" } else { "error" },
        out_result.is_ok(),
        err_result.is_ok(),
        in_result.is_ok()
    );
    {
        let event = event(&events, true, Some(&host))?;
        eprintln!("after stop interrupt={interrupt}");
        ensure!(event["trace"]["exit"]["signal"] == 9);
        // Transport teardown may drop the exported Process first.
        let trigger = event["trace"]["first_kill"]["trigger"].as_str();
        let reason = if interrupt { "shutdown" } else { "disconnect" };
        ensure!(trigger == Some(reason) || trigger == Some("last_owner"));
    }
    ensure!(host.admitted.borrow().is_empty());
    ensure!(events.recv(&mut [0]).unwrap_err().kind() == std::io::ErrorKind::WouldBlock);
    fs::remove_dir(&host.state)?;
    Ok(())
}

#[test]
#[ignore = "requires Linux cgroup delegation, static adapter and pinned Alpine store"]
fn process_contract() -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(tokio::task::LocalSet::new().run_until(async {
        if env::var_os("WW_TEST_STARTUP_FAULTS").is_some() {
            for scenario in ["failed-delete", "partial", "cancel", "disconnect"] {
                timeout(Duration::from_secs(20), run(Some(scenario), false)).await??;
            }
        } else {
            timeout(Duration::from_secs(45), run(None, false)).await??;
            timeout(Duration::from_secs(15), run(None, true)).await??;
        }
        Ok(())
    }))
}
