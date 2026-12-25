//! Packaged Host command acceptance. Only the Stem record transport and
//! application inputs are fixtures. PID0, the owner policy and CLI use
//! production code.
use super::{assert_refused, DEADLINE};
use authority::auth_capnp;
use ed25519_dalek::SigningKey;
use libp2p::{identity::Keypair, Multiaddr, PeerId};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use ww::rpc::{NetworkState, SwarmCommand};
use ww::system_capnp::membrane;

#[path = "terminal.rs"]
mod terminal;

type Terminal = auth_capnp::terminal::Client<membrane::Owned>;

async fn authenticate(
    control: &mut libp2p_stream::Control,
    peer: PeerId,
    signer: &SigningKey,
) -> (rpc::vat_dial::VatDial<Terminal>, membrane::Client) {
    let stream = rpc::user_terminal::open(control, peer).await.unwrap();
    let connection = rpc::vat_dial::connect::<_, Terminal>(stream);
    let mut login = connection.bootstrap.login_request();
    let key = ww::keys::to_libp2p(signer).unwrap();
    login
        .get()
        .set_signer(authority::user_terminal_signer(&peer, key));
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

fn cli(dir: &Path, home: &Path, port: u16, source: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ww"));
    command
        .current_dir(dir)
        .args(["run", "--port", &port.to_string(), source])
        .env("HOME", home)
        .env_remove("WW_EXECUTOR_FD")
        .env_remove("WW_COMMAND_RECIPIENT")
        .env_remove("WW_COMMAND_IMAGE")
        .env_remove("WW_COMMAND_HOST")
        .env_remove("WW_COMMAND_IDENTITY")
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

async fn assert_launch(dir: &Path, home: &Path, port: u16, source: &str) {
    let input = [0, 255, 0, 128].repeat(70000);
    let output = invoke(
        cli(dir, home, port, source).args(["--flag", "two words", source]),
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

async fn waiting_command(dir: &Path, home: &Path, port: u16, source: &str) -> Child {
    let mut child = cli(dir, home, port, source).arg("wait").spawn().unwrap();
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
    let dir = root.path().canonicalize().unwrap();
    let packaged = PathBuf::from(std::env::var_os("WW_PACKAGED_FHS").unwrap());
    let layer = dir.join("commands");
    for path in [
        "boot/kernel.wasm",
        "boot/auth.wasm",
        "bin/status.wasm",
        "bin/welcome.wasm",
    ] {
        let destination = layer.join(path);
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::copy(packaged.join(path), destination).unwrap();
    }
    let source = "./commands/bin/welcome.wasm";
    let bytes = fs::read(std::env::var_os("WW_COMMAND_FIXTURE").unwrap()).unwrap();
    fs::write(layer.join("generation.txt"), "initial").unwrap();

    let kubo = ipfs::HttpClient::new(std::env::var("IPFS_API").unwrap());
    let file_cid = kubo.add_bytes(&bytes).await.unwrap();
    let stem_key = Keypair::generate_ed25519();
    let first = kubo.add_dir(&layer).await.unwrap();
    let (routing, records) = stem_endpoint(&stem_key, binding(&stem_key, &first, 0)).await;

    let home = dir.join("home");
    fs::create_dir_all(home.join(".ww")).unwrap();
    let host_key = ww::keys::generate().unwrap();
    let peer = ww::keys::to_libp2p(&host_key)
        .unwrap()
        .public()
        .to_peer_id();
    let identity = home.join(".ww/identity");
    ww::keys::save(&host_key, &identity).unwrap();
    let wrong_home = dir.join("wrong-home");
    fs::create_dir_all(wrong_home.join(".ww")).unwrap();
    ww::keys::save(
        &ww::keys::generate().unwrap(),
        &wrong_home.join(".ww/identity"),
    )
    .unwrap();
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
        .arg(&identity)
        .arg("--ipns-stem")
        .arg(stem_key.public().to_peer_id().to_string())
        .arg("--ipns-routing-url")
        .arg(routing)
        .env("WW_LOG_FORMAT", "json")
        .env("RUST_LOG", "ww=info,ww::launcher=trace")
        .stderr(Stdio::from(fs::File::create(&log).unwrap()))
        .env("HOME", &home)
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_TTY")
        .env_remove("WW_COMMAND_RECIPIENT")
        .env_remove("WW_COMMAND_IMAGE")
        .env_remove("WW_COMMAND_HOST")
        .env_remove("WW_COMMAND_IDENTITY")
        .env_remove("WW_EXECUTOR_FD")
        .env("WW_CWASM_DIR", dir.join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let base = format!("http://{admin}");
    let http = reqwest::Client::new();
    wait_epoch(&http, &base, &mut host, 0).await;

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
    let port: u16 = addr
        .to_string()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    // The packaged welcome Cell wins over a same-named local file.
    fs::write(dir.join("welcome"), b"local shadow").unwrap();
    // Only stdout is a terminal. Reuse the same Host across all spawns.
    for no_color in [false, true] {
        let (master, slave) = terminal::open_pty();
        let mut command = cli(&dir, &home, port, "welcome");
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
    let welcome = cli(&dir, &home, port, "welcome")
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
        cli(&dir, &home, port, "missing").output().await.unwrap(),
        "not found in WW_PATH",
    );
    assert_refused(
        cli(&dir, &wrong_home, port, "welcome")
            .output()
            .await
            .unwrap(),
        "Host identity mismatch",
    );

    // The next effective FHS replaces welcome with the argv and I/O fixture.
    fs::write(layer.join("bin/welcome.wasm"), &bytes).unwrap();
    let replacement = kubo.add_dir(&layer).await.unwrap();
    records.send(binding(&stem_key, &replacement, 1)).unwrap();
    wait_epoch(&http, &base, &mut host, 1).await;
    for operand in ["welcome", source, &file_cid] {
        assert_launch(&dir, &home, port, operand).await;
        wait_epoch(&http, &base, &mut host, 1).await;
    }
    // The guest reads a single byte and exits while more native input is queued.
    let mut early_exit = waiting_command(&dir, &home, port, source).await;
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
        cli(&dir, &wrong_home, port, source).output().await.unwrap(),
        "Host identity mismatch",
    );

    let mut waiting = waiting_command(&dir, &home, port, source).await;
    waiting.kill().await.unwrap();
    wait_for_cancelled_cell(&log).await;

    // Hold the actual epoch-1 authenticated session over the deployment transition.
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
    assert!(
        control
            .open_stream(peer, rpc::vat_protocol("command").unwrap())
            .await
            .is_err(),
        "stock command vat is still published"
    );
    let (_connection, grant) = authenticate(&mut control, peer, &host_key).await;
    let response = grant.graft_request().send().promise.await.unwrap();
    let graft = response.get().unwrap();
    assert_eq!(graft.get_peer_id().unwrap(), peer.to_bytes());
    assert!(
        graft.has_runtime() && graft.has_stat() && graft.has_authority() && !graft.has_identity()
    );
    assert!(graft.get_extras().unwrap().is_empty());

    fs::write(layer.join("generation.txt"), "next").unwrap();
    let next = kubo.add_dir(&layer).await.unwrap();
    records.send(binding(&stem_key, &next, 2)).unwrap();
    wait_epoch(&http, &base, &mut host, 2).await;
    assert!(
        grant.graft_request().send().promise.await.is_err(),
        "old session survived epoch replacement"
    );
    assert_launch(&dir, &home, port, source).await;
    wait_epoch(&http, &base, &mut host, 2).await;
    let mut interrupted = waiting_command(&dir, &home, port, source).await;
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
