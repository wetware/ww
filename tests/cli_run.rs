//! Native clients call a running Host executor using an explicitly delegated
//! Membrane. The test process holds Runtime and models the trusted provisioner.
#![cfg(unix)]

mod support;

#[path = "support/booted_command.rs"]
mod booted_command;

#[path = "support/ticked_executor.rs"]
mod ticked_executor;

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::time::timeout;
use tokio_util::compat::TokioAsyncReadCompatExt;
use ww::system_capnp::{executor, membrane, runtime};

const DEADLINE: Duration = Duration::from_secs(45);

fn fixture_peer() -> libp2p::PeerId {
    // Public test identity used only by the trusted socketpair provisioner.
    libp2p::identity::Keypair::ed25519_from_bytes([7; 32])
        .unwrap()
        .public()
        .to_peer_id()
}

struct Grant {
    named: Option<executor::Client>,
    executor: Option<executor::Client>,
    peer: libp2p::PeerId,
}

impl authority::GraftBuilder for Grant {
    fn build(
        &self,
        _: &authority::EpochGuard,
        mut graft: membrane::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        graft.set_peer_id(&self.peer.to_bytes());
        if let Some(executor) = &self.executor {
            let mut extras = graft.init_extras(1 + u32::from(self.named.is_some()));
            if let Some(named) = &self.named {
                let mut alias = extras.reborrow().get(1);
                alias.set_name("command:/bin/spin.wasm");
                alias
                    .init_cap()
                    .set_as_capability(named.client.clone().hook);
            }
            let mut extra = extras.get(0);
            extra.set_name("command.executor");
            extra
                .init_cap()
                .set_as_capability(executor.client.clone().hook);
        }
        Ok(())
    }
}

fn launch_grant(
    dir: &Path,
    source: &str,
    args: &[&str],
    grant: membrane::Client,
) -> (Child, tokio::task::JoinHandle<()>) {
    let (server, client) = UnixStream::pair().unwrap();
    let fd = client.as_raw_fd();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .current_dir(dir)
        .arg("run")
        .arg(source)
        .args(args)
        .env("WW_EXECUTOR_FD", fd.to_string())
        // Delegated grants must not look up a recipient key.
        .env("WW_COMMAND_IDENTITY", "nonexistent-recipient")
        .env(
            "WW_COMMAND_HOST",
            format!("/ip4/127.0.0.1/tcp/1/p2p/{}", fixture_peer()),
        )
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Only this child inherits the connected socket. Both ends remain CLOEXEC
    // in the test runner and any other concurrently executing child.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    drop(client);
    server.set_nonblocking(true).unwrap();
    let stream = tokio::net::UnixStream::from_std(server).unwrap();
    let peer = tokio::task::spawn_local(async move {
        ww::rpc::vat_listener::handle_vat_connection_serve(
            grant.client,
            stream.compat(),
            "command-test",
        )
        .await
        .unwrap();
    });
    (child, peer)
}

fn provision(executor: Option<executor::Client>) -> membrane::Client {
    let (_, epoch) = watch::channel(authority::Epoch::zero());
    capnp_rpc::new_client(authority::MembraneServer::new(
        epoch,
        Grant {
            named: None,
            executor,
            peer: fixture_peer(),
        },
    ))
}

async fn invoke_grant(
    dir: &Path,
    source: &str,
    args: &[&str],
    grant: membrane::Client,
    input: &[u8],
) -> Output {
    let (mut child, peer) = launch_grant(dir, source, args, grant);
    let mut stdin = child.stdin.take().unwrap();
    timeout(DEADLINE, async {
        let (written, output) = tokio::join!(
            async move {
                stdin.write_all(input).await?;
                stdin.shutdown().await
            },
            child.wait_with_output()
        );
        written.unwrap();
        peer.await.unwrap();
        output.unwrap()
    })
    .await
    .expect("CLI I/O and disconnect deadline")
}

async fn invoke(
    dir: &Path,
    source: &str,
    args: &[&str],
    executor: Option<executor::Client>,
    input: &[u8],
) -> Output {
    invoke_grant(dir, source, args, provision(executor), input).await
}

fn host_runtime(
    pool: &ticked_executor::TickedExecutor,
    resources: Arc<cache::HostResources>,
) -> runtime::Client {
    ww::launcher::create_runtime_client(
        false,
        authority::EpochGuard::fixed(authority::Epoch::zero()),
        pool.runtime_engine(),
        None,
        ww::rpc::CachePolicy::Shared,
        resources,
    )
}

// Runtime.load compiles the component. Executor.spawn must still reject
// a matching component whose imports the Host cannot satisfy.
fn unlinkable_component() -> Vec<u8> {
    wat::parse_str(r#"(component (import "absent" (func)))"#).unwrap()
}

async fn load(runtime: &runtime::Client, bytes: &[u8]) -> executor::Client {
    let mut request = runtime.load_request();
    request.get().init_executable().set_bytecode(bytes);
    cell::executable::loaded_bytecode(bytes, request.send().promise.await.unwrap().get().unwrap())
        .unwrap()
}

async fn process_stdout(process: &ww::system_capnp::process::Client) -> Vec<u8> {
    let response = process.stdout_request().send().promise.await.unwrap();
    let stream = response.get().unwrap().get_stream().unwrap();
    let mut output = Vec::new();
    loop {
        let mut request = stream.read_request();
        request.get().set_max_bytes(64 * 1024);
        let response = request.send().promise.await.unwrap();
        let bytes = response.get().unwrap().get_data().unwrap();
        if bytes.is_empty() {
            return output;
        }
        output.extend_from_slice(bytes);
    }
}

async fn process_exit_code(process: &ww::system_capnp::process::Client) -> i32 {
    process
        .wait_request()
        .send()
        .promise
        .await
        .unwrap()
        .get()
        .unwrap()
        .get_exit_code()
}

fn assert_refused(output: Output, diagnostic: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(diagnostic), "{stderr}");
}

async fn delegated_config_error(
    home: &Path,
    cwd: &Path,
    source: &str,
    env_host: Option<&str>,
) -> Output {
    let (client, server) = UnixStream::pair().unwrap();
    let fd = client.as_raw_fd();
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .current_dir(cwd)
        .args(["run", source])
        .env("HOME", home)
        .env("WW_EXECUTOR_FD", fd.to_string())
        .env_remove("WW_COMMAND_HOST")
        .env_remove("WW_COMMAND_IDENTITY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(host) = env_host {
        command.env("WW_COMMAND_HOST", host);
    }
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    drop(client);
    let output = timeout(DEADLINE, child.wait_with_output())
        .await
        .expect("delegated config check deadline")
        .unwrap();
    drop(server);
    output
}

#[tokio::test]
async fn delegated_grants_require_a_pinned_host_address() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let config = home.path().join(".ww");
    std::fs::create_dir(&config).unwrap();
    let host = format!("/ip4/127.0.0.1/tcp/1/p2p/{}", fixture_peer());

    let output = delegated_config_error(home.path(), cwd.path(), "./program.wasm", None).await;
    assert_refused(output, "~/.ww/command-host");
    let output = delegated_config_error(home.path(), cwd.path(), "./program.wasm", Some("")).await;
    assert_refused(output, "WW_COMMAND_HOST");
    let output = delegated_config_error(
        home.path(),
        cwd.path(),
        "./program.wasm",
        Some("not-a-multiaddr"),
    )
    .await;
    assert_refused(output, "invalid multiaddr in WW_COMMAND_HOST");
    std::fs::write(config.join("command-host"), format!("{host}\n{host}")).unwrap();
    let output = delegated_config_error(home.path(), cwd.path(), "./program.wasm", None).await;
    assert_refused(output, "one line");
    std::fs::write(config.join("command-host"), "/ip4/127.0.0.1/tcp/1").unwrap();
    let output = delegated_config_error(home.path(), cwd.path(), "./program.wasm", None).await;
    assert_refused(output, "/p2p/<PeerID>");
    std::fs::write(
        config.join("command-host"),
        format!("/p2p/{}\n", fixture_peer()),
    )
    .unwrap();
    let output = delegated_config_error(home.path(), cwd.path(), "./program.wasm", None).await;
    assert_refused(output, "lacks a transport address");
}

#[tokio::test]
async fn ordinary_commands_do_not_fall_back_to_legacy_command_configuration() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".ww");
    std::fs::create_dir(&config).unwrap();
    ww::keys::save(&ww::keys::generate().unwrap(), &config.join("identity")).unwrap();
    let legacy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let legacy_port = legacy.local_addr().unwrap().port();
    let peer = libp2p::identity::Keypair::generate_ed25519()
        .public()
        .to_peer_id();
    std::fs::write(
        config.join("command-host"),
        format!("/ip4/127.0.0.1/tcp/{legacy_port}/p2p/{peer}\n"),
    )
    .unwrap();
    let recipient = home.path().join("recipient");
    ww::keys::save(&ww::keys::generate().unwrap(), &recipient).unwrap();
    std::fs::write(
        config.join("command-identity"),
        format!("{}\n", recipient.display()),
    )
    .unwrap();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let ipfs = format!("/ipfs/{}", cell::routing_key::derive(b"program"));
    for source in ["welcome", "./program.wasm", ipfs.as_str()] {
        let output = Command::new(env!("CARGO_BIN_EXE_ww"))
            .args(["run", "--port", &port.to_string(), source])
            .env("HOME", home.path())
            .env_remove("WW_EXECUTOR_FD")
            .env_remove("WW_COMMAND_HOST")
            .env_remove("WW_COMMAND_IDENTITY")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(!output.status.success(), "{source}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Host unavailable") || stderr.contains("local Host"),
            "{source}: {stderr}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(100), legacy.accept())
                .await
                .is_err(),
            "{source} contacted the legacy command host"
        );
    }
}

#[tokio::test]
async fn run_requires_a_matching_live_grant() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let dir = tempfile::tempdir().unwrap();
            let pool = ticked_executor::TickedExecutor::new();
            let runtime = host_runtime(&pool, support::filesystem_resources());
            let bytes = wat::parse_str(include_str!("fixtures/spinning-component.wat")).unwrap();
            std::fs::write(dir.path().join("spin.wasm"), &bytes).unwrap();
            let other = unlinkable_component();
            std::fs::write(dir.path().join("other.wasm"), &other).unwrap();
            let executor = load(&runtime, &bytes).await;
            // A matching CID must still use the exact capability that was granted.
            let mut request = executor.with_limits_request();
            request.get().init_lifetime().set_restrict_to(0);
            let view = request
                .send()
                .promise
                .await
                .unwrap()
                .get()
                .unwrap()
                .get_executor()
                .unwrap();
            let output = invoke(dir.path(), "./spin.wasm", &[], Some(view), b"").await;
            assert_refused(output, "spawn");
            let invalid = load(&runtime, &other).await;
            // An inconsistent name binding must not retarget the grant.
            let (_, epoch) = watch::channel(authority::Epoch::zero());
            let mismatched = capnp_rpc::new_client(authority::MembraneServer::new(
                epoch,
                Grant {
                    named: Some(invalid.clone()),
                    executor: Some(executor.clone()),
                    peer: fixture_peer(),
                },
            ));
            assert_refused(
                invoke_grant(dir.path(), "spin", &[], mismatched, b"").await,
                "does not match",
            );
            let (_, epoch) = watch::channel(authority::Epoch::zero());
            let wrong_host = capnp_rpc::new_client(authority::MembraneServer::new(
                epoch,
                Grant {
                    named: None,
                    executor: Some(executor.clone()),
                    peer: libp2p::PeerId::random(),
                },
            ));
            assert_refused(
                invoke_grant(dir.path(), "./spin.wasm", &[], wrong_host, b"").await,
                "Host peer ID",
            );
            for (path, grant, diagnostic) in [
                ("./spin.wasm", None, "launch denied"),
                ("spin", Some(executor.clone()), "not found in Host grant"),
                ("./other.wasm", Some(executor.clone()), "does not match"),
                ("./other.wasm", Some(invalid), "spawn"),
                ("./missing", Some(executor), "resolve command source"),
            ] {
                assert_refused(invoke(dir.path(), path, &[], grant, b"").await, diagnostic);
            }
        })
        .await;
}

/// Run through tests/test_cli_run.py with WASI SDK 34 and an isolated Kubo.
#[tokio::test]
#[ignore = "uses a disposable Kubo and a WASI SDK command component"]
async fn command_streams_and_lifecycle() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let dir = tempfile::tempdir().unwrap();
            let wasm = std::fs::read(std::env::var_os("WW_COMMAND_FIXTURE").unwrap()).unwrap();
            let path = dir.path().join("program.wasm");
            std::fs::write(&path, &wasm).unwrap();
            let other = unlinkable_component();
            std::fs::write(dir.path().join("other.wasm"), &other).unwrap();
            std::fs::create_dir_all(dir.path().join("apps/demo")).unwrap();
            std::fs::write(dir.path().join("apps/demo/main.wasm"), &wasm).unwrap();
            std::fs::create_dir(dir.path().join("invalid")).unwrap();
            std::fs::write(dir.path().join("invalid/main.wasm"), &other).unwrap();
            let kubo = ww::ipfs::HttpClient::new(std::env::var("IPFS_API").unwrap());
            let cid = kubo.add_bytes(&wasm).await.unwrap();
            let root = kubo.add_dir(dir.path()).await.unwrap();
            let input = vec![0xab; 300_000];
            let stderr: Vec<_> = (0u8..=255).cycle().take(262_144).collect();
            let mut stdout = stderr.clone();
            stdout.extend_from_slice(&input);

            let pool = ticked_executor::TickedExecutor::new();
            // A single cleanup root makes leaked children observable: a second
            // process cannot start while the first owns its filesystem scope.
            let (owner, resources) = cache::HostFsOwner::start(
                tokio::runtime::Handle::current(),
                cache::HostLimits::new(64, 8, 1).unwrap(),
            )
            .unwrap();
            let runtime = host_runtime(&pool, resources.clone());
            let executor = load(&runtime, &wasm).await;

            let directory = format!("/ipfs/{root}/apps/demo");
            let entry = format!("{directory}/main.wasm");
            for source in [
                "./program.wasm".to_string(),
                path.to_str().unwrap().to_string(),
                cid,
                format!("/ipfs/{root}/program.wasm"),
                directory.clone(),
                entry.clone(),
            ] {
                let argv0 = if source == directory { &entry } else { &source };
                let output = invoke(
                    dir.path(),
                    &source,
                    &["--flag", "two words", argv0],
                    Some(executor.clone()),
                    &input,
                )
                .await;
                assert_eq!(
                    output.status.code(),
                    Some(37),
                    "{source}: {}",
                    String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(240)])
                );
                assert_eq!(output.stdout.len(), stdout.len());
                assert!(output.stdout == stdout, "{source}: corrupted stdout");
                assert_eq!(output.stderr.len(), stderr.len());
                assert!(output.stderr == stderr, "{source}: corrupted stderr");
            }
            let mismatched = load(&runtime, &other).await;
            for source in [&directory, &entry] {
                assert_refused(
                    invoke(dir.path(), source, &[], None, b"").await,
                    "lacks command.executor",
                );
                assert_refused(
                    invoke(dir.path(), source, &[], Some(mismatched.clone()), b"").await,
                    "does not match the selected component",
                );
            }
            for suffix in ["invalid", "invalid/main.wasm"] {
                let source = format!("/ipfs/{root}/{suffix}");
                assert_refused(
                    invoke(dir.path(), &source, &[], Some(mismatched.clone()), b"").await,
                    "Host refused to spawn command Cell",
                );
            }
            let absent = cell::routing_key::derive(b"absent from the offline Kubo fixture");
            assert_refused(
                invoke(
                    dir.path(),
                    &format!("/ipfs/{absent}"),
                    &[],
                    Some(executor.clone()),
                    b"",
                )
                .await,
                "inspect UnixFS source",
            );
            assert_refused(
                invoke(dir.path(), &root, &[], Some(executor.clone()), b"").await,
                "directory",
            );
            for interruption in [Some(libc::SIGINT), Some(libc::SIGKILL), None] {
                let (mut child, peer) = launch_grant(
                    dir.path(),
                    "./program.wasm",
                    &["wait"],
                    provision(Some(executor.clone())),
                );
                // Keep stdin open while waiting for process termination.
                let _stdin = child.stdin.take().unwrap();
                let mut ready = [0u8; 5];
                timeout(
                    DEADLINE,
                    child.stdout.as_mut().unwrap().read_exact(&mut ready),
                )
                .await
                .expect("child readiness deadline")
                .unwrap();
                assert_eq!(&ready, b"ready");
                assert!(
                    resources.try_filesystem_scope().is_err(),
                    "live process owns the only cleanup root"
                );
                if let Some(signal) = interruption {
                    // SAFETY: the child is waiting on stdin and has not been reaped.
                    assert_eq!(unsafe { libc::kill(child.id().unwrap() as _, signal) }, 0);
                } else {
                    peer.abort();
                }
                assert!(!timeout(DEADLINE, child.wait())
                    .await
                    .unwrap()
                    .unwrap()
                    .success());
                let result = timeout(DEADLINE, peer).await.unwrap();
                if interruption.is_some() {
                    result.unwrap();
                } else {
                    assert!(result.unwrap_err().is_cancelled());
                }
                timeout(DEADLINE, async {
                    loop {
                        if let Ok((scope, owner, finalizer, _)) = resources.try_filesystem_scope() {
                            drop((scope, owner));
                            finalizer.run().await.unwrap();
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("command disconnect leaked its filesystem scope");
            }
            // Inspect the bootstrap from inside a command that uses Wetware RPC.
            let probe = std::fs::read(std::env::var_os("WW_COMMAND_PROBE").unwrap()).unwrap();
            std::fs::write(dir.path().join("probe.wasm"), &probe).unwrap();
            let probe = load(&runtime, &probe).await;

            let control =
                wat::parse_str(include_str!("fixtures/counted-start-component.wat")).unwrap();
            let control = load(&runtime, &control).await;
            for explicit_empty in [false, true] {
                let mut spawn = control.spawn_request();
                spawn.get().set_membrane(provision(None));
                if explicit_empty {
                    spawn.get().init_args(0);
                    spawn.get().init_env(0);
                }
                let response = spawn.send().promise.await.unwrap();
                let process = response.get().unwrap().get_process().unwrap();
                assert_eq!(process_exit_code(&process).await, 0);
            }

            let mut ordered = probe.spawn_request();
            ordered.get().set_membrane(provision(None));
            {
                let mut args = ordered.get().init_args(3);
                args.set(0, "authority-probe");
                args.set(1, "substrate");
                args.set(2, "last argument");
            }
            {
                let mut env = ordered.get().init_env(3);
                env.set(0, "FIRST=one");
                env.set(1, "SECOND=two words");
                env.set(2, "THIRD=three");
            }
            let response = ordered.send().promise.await.unwrap();
            let process = response.get().unwrap().get_process().unwrap();
            let report: serde_json::Value =
                serde_json::from_slice(&process_stdout(&process).await).unwrap();
            assert_eq!(process_exit_code(&process).await, 0);
            assert_eq!(
                report["args"],
                serde_json::json!(["authority-probe", "substrate", "last argument"])
            );
            assert_eq!(
                report["env"],
                serde_json::json!([
                    ["FIRST", "one"],
                    ["SECOND", "two words"],
                    ["THIRD", "three"]
                ])
            );

            for mode in ["inspect-authority", "enumerate"] {
                let output = invoke(
                    dir.path(),
                    "./probe.wasm",
                    &[mode],
                    Some(probe.clone()),
                    b"",
                )
                .await;
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                if mode == "enumerate" {
                    assert_eq!(report["first"], serde_json::json!([]));
                    assert_eq!(report["second"], serde_json::json!([]));
                } else {
                    assert_eq!(report["ok"], true);
                    assert_eq!(
                        report["detail"],
                        serde_json::json!({
                            "stat": false, "runtime": false, "authority": false, "identity": false,
                            "network": {
                                "stream": {"listener": false, "dialer": false},
                                "vat": {"listener": false, "dialer": false},
                                "http": {"listener": false, "dialer": false}
                            },
                            "routing": {"finder": false, "announcer": false}
                        })
                    );
                }
            }
            owner.shutdown().await.unwrap();
        })
        .await;
}
