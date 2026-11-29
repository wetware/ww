//! The trusted test PID0 exports one Executor to an explicitly listed signer.
//! A native provisioner logs in once and delegates the session on socketpairs.
use super::{invoke_grant, launch_grant, DEADLINE};
use authority::auth_capnp;
use capnp::capability::FromClientHook;
use ed25519_dalek::SigningKey;
use libp2p::{identity::Keypair, Multiaddr, PeerId};
use std::fs;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use ww::rpc::{NetworkState, SwarmCommand};
use ww::system_capnp::membrane;

type Terminal = auth_capnp::terminal::Client<auth_capnp::opaque_session::Owned>;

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
) -> (rpc::vat_dial::VatDial<Terminal>, Option<membrane::Client>) {
    let stream = control
        .open_stream(peer, rpc::vat_protocol("command-test").unwrap())
        .await
        .unwrap();
    let connection = rpc::vat_dial::connect::<_, Terminal>(stream);
    let mut login = connection.bootstrap.login_request();
    login.get().set_signer(capnp_rpc::new_client(FixtureSigner(
        ww::keys::to_libp2p(signer).unwrap(),
    )));
    let response = login.send().promise.await.unwrap();
    let result = response.get().unwrap();
    let grant = match result.get_status().unwrap() {
        auth_capnp::LoginStatus::Denied => {
            assert!(!result.has_session());
            None
        }
        auth_capnp::LoginStatus::Granted => Some(FromClientHook::new(
            result.get_session().unwrap().client.hook,
        )),
        status => panic!("unexpected login status {status:?}"),
    };
    (connection, grant)
}

#[tokio::test]
#[ignore = "requires WASI SDK, test PID0, and disposable Kubo; run tests/test_cli_run.py"]
async fn booted_host() {
    tokio::task::LocalSet::new()
        .run_until(async {
            tokio::time::timeout(Duration::from_secs(150), exercise_booted_host())
                .await
                .expect("booted Host test deadline")
        })
        .await;
}

async fn exercise_booted_host() {
    let root = tempfile::tempdir().unwrap();
    let fhs = root.path().join("fhs");
    for dir in ["boot", "bin", "etc"] {
        fs::create_dir_all(fhs.join(dir)).unwrap();
    }
    fs::copy(
        std::env::var_os("WW_COMMAND_KERNEL").unwrap(),
        fhs.join("boot/kernel.wasm"),
    )
    .unwrap();
    let bytes = fs::read(std::env::var_os("WW_COMMAND_FIXTURE").unwrap()).unwrap();
    fs::write(fhs.join("bin/program.wasm"), &bytes).unwrap();
    let recipient = ww::keys::generate().unwrap();
    fs::write(
        fhs.join("etc/command-test.key"),
        recipient.verifying_key().to_bytes(),
    )
    .unwrap();
    let local = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let admin = local.local_addr().unwrap();
    drop(local);
    let mut host = Command::new(env!("CARGO_BIN_EXE_ww"))
        .args([
            "boot",
            "--listen",
            "/ip4/127.0.0.1/tcp/0",
            "--insecure-ephemeral",
            "--executor-threads",
            "1",
            "--with-http-admin",
        ])
        .arg(admin.to_string())
        .arg("--fhs-root")
        .arg(fhs.canonicalize().unwrap())
        .env("HOME", root.path())
        .env_remove("WW_IDENTITY")
        .env_remove("WW_TTY")
        .env("WW_CWASM_DIR", root.path().join("cache"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let base = format!("http://{admin}");
    let http = reqwest::Client::new();
    loop {
        assert!(
            host.try_wait().unwrap().is_none(),
            "ww boot exited before readiness"
        );
        if http
            .get(format!("{base}/readyz"))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let peer: PeerId = http
        .get(format!("{base}/host/id"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
        .trim()
        .parse()
        .unwrap();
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

    let (_, denied) = authenticate(&mut control, peer, &ww::keys::generate().unwrap()).await;
    assert!(denied.is_none());
    let (_connection, grant) = authenticate(&mut control, peer, &recipient).await;
    let grant = grant.unwrap();
    let kubo = ipfs::HttpClient::new(std::env::var("IPFS_API").unwrap());
    let cid = kubo.add_bytes(&bytes).await.unwrap();
    for source in ["./fhs/bin/program.wasm", cid.as_str()] {
        let output = invoke_grant(
            root.path(),
            source,
            &["--flag", "two words", source],
            grant.clone(),
            &[0, 255],
        )
        .await;
        assert_eq!(
            output.status.code(),
            Some(37),
            "{}",
            String::from_utf8_lossy(&output.stderr[..output.stderr.len().min(256)])
        );
        let pattern: Vec<_> = (0..=255).cycle().take(262144).collect();
        assert!(output.stderr == pattern);
        assert!(output.stdout == [pattern.as_slice(), &[0, 255]].concat());
        assert!(http
            .get(format!("{base}/readyz"))
            .send()
            .await
            .unwrap()
            .status()
            .is_success());
    }
    let (mut command, bridge) = launch_grant(root.path(), &cid, &["wait"], grant);
    let mut ready = [0; 5];
    command
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .await
        .unwrap();
    assert_eq!(&ready, b"ready");
    let _input = command.stdin.take().unwrap();
    host.kill().await.unwrap();
    let output = tokio::time::timeout(DEADLINE, command.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(!output.status.success());
    assert!(!output.stderr.is_empty());
    bridge.await.unwrap();
    network.abort();
}
