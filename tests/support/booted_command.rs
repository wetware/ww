//! Packaged Host command acceptance. Only the Stem record transport and
//! application inputs are fixtures. PID0, the grant and CLI use production code.
use super::{assert_refused, DEADLINE};
use authority::auth_capnp;
use ed25519_dalek::SigningKey;
use libp2p::{identity::Keypair, Multiaddr, PeerId};
use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use ww::rpc::{NetworkState, SwarmCommand};
use ww::system_capnp::{executor, membrane};

#[path = "terminal.rs"]
mod terminal;

type Terminal = auth_capnp::terminal::Client<membrane::Owned>;

struct FixtureSigner(Keypair);

impl auth_capnp::signer::Server for FixtureSigner {
    async fn sign(
        self: capnp::capability::Rc<Self>,
        params: auth_capnp::signer::SignParams,
        mut results: auth_capnp::signer::SignResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let payload = [
            params.get_nonce().to_be_bytes(),
            params.get_epoch_seq().to_be_bytes(),
        ]
        .concat();
        let domain = auth::SigningDomain::terminal_membrane();
        let envelope = libp2p::core::SignedEnvelope::new(
            &self.0,
            domain.as_str().into(),
            domain.payload_type().to_vec(),
            payload,
        )
        .map_err(|e| capnp::Error::failed(e.to_string()))?;
        results.get().set_sig(&envelope.into_protobuf_encoding());
        Ok(())
    }
}

async fn authenticate(
    control: &mut libp2p_stream::Control,
    peer: PeerId,
    signer: &SigningKey,
) -> (rpc::vat_dial::VatDial<Terminal>, membrane::Client) {
    let stream = control
        .open_stream(peer, rpc::vat_protocol("command").unwrap())
        .await
        .unwrap();
    let connection = rpc::vat_dial::connect::<_, Terminal>(stream);
    let mut login = connection.bootstrap.login_request();
    login.get().set_signer(capnp_rpc::new_client(FixtureSigner(
        ww::keys::to_libp2p(signer).unwrap(),
    )));
    let response = login.send().promise.await.unwrap();
    let result = response.get().unwrap();
    assert_eq!(
        result.get_status().unwrap(),
        auth_capnp::LoginStatus::Granted
    );
    (connection, result.get_session().unwrap())
}

/// The Host follows real signed records. A read-only loopback routing endpoint
/// lets the test advance its private Stem deterministically.
async fn stem_endpoint(
    key: &Keypair,
    initial: Vec<u8>,
) -> (String, tokio::sync::watch::Sender<Vec<u8>>) {
    use axum::http::{header, StatusCode};
    use axum::routing::get;

    let (sender, record) = tokio::sync::watch::channel(initial);
    let name = ww::ipns::canonical_name(key.public().to_peer_id());
    let router = axum::Router::new()
        .route(
            "/routing/v1/ipns/not-an-ipns-name",
            get(|| async { StatusCode::BAD_REQUEST }),
        )
        .route(
            &format!("/routing/v1/ipns/{name}"),
            get(move || {
                let raw = record.borrow().clone();
                async move {
                    (
                        [(header::CONTENT_TYPE, ww::ipns::IPNS_RECORD_MEDIA_TYPE)],
                        raw,
                    )
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, sender)
}

fn binding(key: &Keypair, cid: &str, seq: u64) -> Vec<u8> {
    rust_ipns::Record::new(
        key,
        format!("/ipfs/{cid}"),
        chrono::Utc::now() + chrono::Duration::hours(1),
        seq,
        Duration::from_millis(200),
    )
    .unwrap()
    .encode()
    .unwrap()
}

async fn wait_epoch(client: &reqwest::Client, admin: &str, host: &mut Child, seq: u64) {
    tokio::time::timeout(DEADLINE, async {
        loop {
            assert!(host.try_wait().unwrap().is_none(), "Host exited");
            if client
                .get(format!("{admin}/readyz"))
                .send()
                .await
                .is_ok_and(|reply| reply.status().is_success())
            {
                let version: serde_json::Value = client
                    .get(format!("{admin}/version"))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if version["kernel_epoch_seq"] == seq {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("Host never became ready in the expected epoch");
}

async fn wait_for_cancelled_cell(log: &Path) {
    use rpc::observability::EventCode;

    tokio::time::timeout(DEADLINE, async {
        loop {
            let output = fs::read_to_string(log).unwrap();
            for line in output.lines() {
                let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else {
                    continue;
                };
                if event["target"] != "ww::launcher" {
                    continue;
                }
                let fields = &event["fields"];
                let code = fields["event_code"].as_u64();
                assert!(
                    code != Some(EventCode::CellCleanupFailed as u64)
                        && code != Some(EventCode::RpcCleanupFailed as u64),
                    "child cleanup failed: {fields}"
                );
                // The Host emits CellExited after it has joined the child's
                // filesystem, RPC, and outbound effects cleanup.
                if code == Some(EventCode::CellExited as u64) && fields["exit_code"] == 137 {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Host never completed cleanup of the cancelled Cell");
}

fn cli(dir: &Path, host: &str, identity: &Path, source: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .current_dir(dir)
        .args(["run", source])
        .env("WW_COMMAND_HOST", host)
        .env("WW_COMMAND_IDENTITY", identity)
        .env_remove("WW_EXECUTOR_FD")
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn invoke(command: &mut Command, input: &[u8]) -> Output {
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let (sent, output) = tokio::join!(
        async move {
            stdin.write_all(input).await?;
            stdin.shutdown().await
        },
        child.wait_with_output()
    );
    let output = output.unwrap();
    if let Err(error) = sent {
        panic!(
            "write command input: {error}; stderr: {}",
            String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(512)])
        );
    }
    output
}

async fn assert_launch(dir: &Path, host: &str, identity: &Path, source: &str) {
    let input = [0, 255, 0, 128].repeat(70000);
    let output = invoke(
        cli(dir, host, identity, source).args(["--flag", "two words", source]),
        &input,
    )
    .await;
    assert_eq!(
        output.status.code(),
        Some(37),
        "{}",
        String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(256)])
    );
    let pattern: Vec<_> = (0..=255).cycle().take(262144).collect();
    assert!(output.stderr == pattern, "corrupted stderr");
    assert!(
        output.stdout == [pattern, input].concat(),
        "corrupted stdout"
    );
}

async fn waiting_command(dir: &Path, host: &str, identity: &Path, source: &str) -> Child {
    let mut child = cli(dir, host, identity, source)
        .arg("wait")
        .spawn()
        .unwrap();
    let mut ready = [0; 5];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .await
        .unwrap();
    assert_eq!(&ready, b"ready");
    child
}

#[tokio::test]
#[ignore = "requires stock packaged FHS, WASI SDK and disposable Kubo; run tests/test_cli_run.py"]
async fn booted_host() {
    tokio::task::LocalSet::new()
        .run_until(async {
            tokio::time::timeout(Duration::from_secs(180), exercise_booted_host())
                .await
                .expect("booted Host test deadline")
        })
        .await;
}

fn assert_footer(banner: &str) {
    for link in [
        "https://wetware.run",
        "https://docs.wetware.run",
        "https://github.com/wetware/ww/issues",
    ] {
        assert!(banner.contains(link), "{banner}");
    }
}

async fn exercise_booted_host() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let packaged = std::path::PathBuf::from(std::env::var_os("WW_PACKAGED_FHS").unwrap());
    let layer = dir.join("commands");
    for path in ["boot/kernel.wasm", "bin/status.wasm", "bin/welcome.wasm"] {
        let destination = layer.join(path);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(packaged.join(path), destination).unwrap();
    }
    let image = "/bin/welcome.wasm";
    let source = "./commands/bin/welcome.wasm";
    let bytes = fs::read(std::env::var_os("WW_COMMAND_FIXTURE").unwrap()).unwrap();
    fs::write(layer.join("generation.txt"), "initial").unwrap();

    let kubo = ipfs::HttpClient::new(std::env::var("IPFS_API").unwrap());
    let file_cid = kubo.add_bytes(&bytes).await.unwrap();
    let stem_key = Keypair::generate_ed25519();
    let first = kubo.add_dir(&layer).await.unwrap();
    let (routing, records) = stem_endpoint(&stem_key, binding(&stem_key, &first, 0)).await;

    let host_key = ww::keys::generate().unwrap();
    let peer = ww::keys::to_libp2p(&host_key)
        .unwrap()
        .public()
        .to_peer_id();
    let host_identity = dir.join("host.key");
    ww::keys::save(&host_key, &host_identity).unwrap();
    let recipient = ww::keys::generate().unwrap();
    let identity = dir.join("recipient.key");
    ww::keys::save(&recipient, &identity).unwrap();
    let wrong_key = dir.join("other.key");
    ww::keys::save(&ww::keys::generate().unwrap(), &wrong_key).unwrap();
    let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let admin = local.local_addr().unwrap();
    drop(local);
    let log = dir.join("host.log");
    let mut host = Command::new(env!("CARGO_BIN_EXE_ww"))
        .args([
            "boot",
            "--listen",
            "/ip4/127.0.0.1/tcp/0",
            "--executor-threads",
            "1",
            "--with-http-admin",
        ])
        .arg(admin.to_string())
        .arg("--identity")
        .arg(&host_identity)
        .arg("--ipns-stem")
        .arg(stem_key.public().to_peer_id().to_string())
        .arg("--ipns-routing-url")
        .arg(routing)
        .env(
            "WW_COMMAND_RECIPIENT",
            hex::encode(recipient.verifying_key().to_bytes()),
        )
        .env("WW_COMMAND_IMAGE", image)
        .env("WW_LOG_FORMAT", "json")
        .env("RUST_LOG", "ww=info,ww::launcher=trace")
        .stderr(Stdio::from(fs::File::create(&log).unwrap()))
        .env("HOME", dir.canonicalize().unwrap())
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_TTY")
        .env("WW_CWASM_DIR", dir.join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let base = format!("http://{admin}");
    let http = reqwest::Client::new();
    wait_epoch(&http, &base, &mut host, 0).await;

    // Obtain just the ephemeral port from admin. The Host trust anchor comes
    // from the identity provisioned before boot.
    let addr: Multiaddr = http
        .get(format!("{base}/host/addrs"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let pinned = format!("{addr}/p2p/{peer}");
    // The packaged welcome Cell wins over a same-named local file.
    fs::write(dir.join("welcome"), b"local shadow").unwrap();
    // Only stdout is a terminal. Reuse the same Host across all three spawns.
    for no_color in [false, true] {
        let (master, slave) = terminal::open_pty();
        let mut command = cli(dir, &pinned, &identity, "welcome");
        command.stdout(slave).env_remove("NO_COLOR");
        if no_color {
            command.env("NO_COLOR", "1");
        }
        let reader = tokio::task::spawn_blocking(move || terminal::read_output(master));
        let child = command.spawn().unwrap();
        drop(command);
        let output = child.wait_with_output().await.unwrap();
        assert!(output.status.success(), "{output:?}");
        let banner = String::from_utf8(reader.await.unwrap()).unwrap();
        assert!(banner.contains("⚗️  Welcome to Wetware"), "{banner:?}");
        assert_eq!(banner.contains('\x1b'), !no_color);
        assert_footer(&banner);
    }
    let welcome = cli(dir, &pinned, &identity, "welcome")
        .env("WW_STDOUT_TTY", "1") // A shell variable cannot override the pipe.
        .output()
        .await
        .unwrap();
    assert!(welcome.status.success(), "{welcome:?}");
    let banner = String::from_utf8(welcome.stdout).unwrap();
    assert_eq!(
        banner.trim_start().lines().next(),
        Some("Welcome to Wetware")
    );
    assert!(!banner.contains(['\x1b', '⚗', '✓']));
    assert!(banner.contains(&peer.to_string()));
    assert_footer(&banner);
    assert_refused(
        cli(dir, &pinned, &identity, "missing")
            .output()
            .await
            .unwrap(),
        "/bin/missing.wasm not found in Host grant",
    );
    assert_refused(
        cli(dir, &pinned, &identity, "status")
            .output()
            .await
            .unwrap(),
        "launch denied",
    );
    assert_refused(
        cli(dir, &pinned, &wrong_key, "welcome")
            .output()
            .await
            .unwrap(),
        "Denied",
    );

    // The next effective FHS replaces welcome with the argv and I/O fixture.
    fs::write(layer.join("bin/welcome.wasm"), &bytes).unwrap();
    let replacement = kubo.add_dir(&layer).await.unwrap();
    records.send(binding(&stem_key, &replacement, 1)).unwrap();
    wait_epoch(&http, &base, &mut host, 1).await;
    for operand in ["welcome", source, &file_cid] {
        assert_launch(dir, &pinned, &identity, operand).await;
        wait_epoch(&http, &base, &mut host, 1).await;
    }
    // The guest reads a single byte and exits while more native input is queued.
    let mut early_exit = waiting_command(dir, &pinned, &identity, source).await;
    let mut input = early_exit.stdin.take().unwrap();
    let surplus = vec![0; 300_000];
    let (sent, output) = tokio::join!(input.write_all(&surplus), early_exit.wait_with_output());
    if let Err(error) = sent {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe);
    }
    let output = output.unwrap();
    assert_eq!(output.status.code(), Some(19), "{:?}", output.stderr);
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    assert_refused(
        cli(dir, &pinned, &wrong_key, source)
            .output()
            .await
            .unwrap(),
        "Denied",
    );
    let wrong_host = format!(
        "{addr}/p2p/{}",
        Keypair::generate_ed25519().public().to_peer_id()
    );
    assert_refused(
        cli(dir, &wrong_host, &identity, source)
            .output()
            .await
            .unwrap(),
        "authenticate command Host",
    );
    let wrong_image = packaged.join("bin/status.wasm");
    assert_refused(
        cli(dir, &pinned, &identity, wrong_image.to_str().unwrap())
            .output()
            .await
            .unwrap(),
        "does not match",
    );

    let mut waiting = waiting_command(dir, &pinned, &identity, source).await;
    waiting.kill().await.unwrap();
    wait_for_cancelled_cell(&log).await;

    // Hold the actual epoch-1 reference over the deployment transition.
    let net = ww::host::Net::new(vec![], Keypair::generate_ed25519(), None, vec![]).unwrap();
    let mut control = net.stream_control();
    let state = NetworkState::from_peer_id(net.local_peer_id().to_bytes());
    let (commands, rx) = mpsc::channel(4);
    let network = tokio::task::spawn_local(net.run(state, rx));
    let (reply, ack) = oneshot::channel();
    commands
        .send(SwarmCommand::Connect {
            peer_id: peer,
            addrs: vec![addr],
            reply,
        })
        .await
        .unwrap();
    ack.await.unwrap().unwrap();
    let (_connection, grant) = authenticate(&mut control, peer, &recipient).await;
    let response = grant.graft_request().send().promise.await.unwrap();
    let graft = response.get().unwrap();
    assert_eq!(graft.get_peer_id().unwrap(), peer.to_bytes());
    assert!(!graft.has_runtime() && !graft.has_authority() && !graft.has_identity());
    let executor: executor::Client =
        authority::get_extra(&graft.get_extras().unwrap(), "command.executor").unwrap();
    assert!(executor.bytecode_cid_request().send().promise.await.is_ok());
    let refused = executor.with_limits_request().send();
    let dependent = refused.pipeline.get_executor().spawn_request().send();
    let error = refused
        .promise
        .await
        .err()
        .expect("command profile denies derivation");
    assert_eq!(
        ::membrane::denied_method_key(&error),
        Some((<executor::Client as capnp::traits::HasTypeId>::TYPE_ID, 2))
    );
    assert!(dependent.promise.await.is_err());

    fs::write(layer.join("generation.txt"), "next").unwrap();
    let next = kubo.add_dir(&layer).await.unwrap();
    records.send(binding(&stem_key, &next, 2)).unwrap();
    wait_epoch(&http, &base, &mut host, 2).await;
    let (_, child_epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
    let mut stale_spawn = executor.spawn_request();
    stale_spawn
        .get()
        .set_membrane(authority::membrane_client(child_epoch, peer.to_bytes()));
    stale_spawn.get().set_pipe_stderr(true);
    stale_spawn.get().init_args(1).set(0, source);
    assert!(
        stale_spawn.send().promise.await.is_err(),
        "old Executor admitted a new process"
    );
    assert!(
        grant.graft_request().send().promise.await.is_err(),
        "old session survived epoch replacement"
    );
    assert_launch(dir, &pinned, &identity, source).await;
    wait_epoch(&http, &base, &mut host, 2).await;
    let mut interrupted = waiting_command(dir, &pinned, &identity, source).await;
    // Keep the CLI input pipe open so only Host loss can wake the waiting Cell.
    let _stdin = interrupted.stdin.take().unwrap();
    host.kill().await.unwrap();
    let output = tokio::time::timeout(DEADLINE, interrupted.wait_with_output())
        .await
        .expect("command CLI hung after Host interruption")
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    network.abort();
}
