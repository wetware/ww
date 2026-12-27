//! Exercise the packaged kernel and policy over separate effective FHS layers.
use super::{policy_client::*, *};
use anyhow::{bail, ensure, Context, Result};
use authority::{auth_capnp::LoginStatus, call_failure_code, CallFailureCode};
use futures::StreamExt;
use libp2p::{
    swarm::{dial_opts::DialOpts, SwarmEvent},
    Multiaddr, SwarmBuilder,
};
use rpc::vat_dial::{connect, VatDial};

#[path = "owner.rs"]
mod owner;

// Exercise the native client in a fresh process for every invocation.
// Invalid command settings must not influence ordinary user admission.
async fn cli(home: &Path, port: u16, args: &[&str], error: Option<&str>) -> Result<String> {
    let output = tokio::time::timeout(
        EXIT_TIMEOUT,
        tokio::process::Command::new(ww_bin())
            .args(args)
            .arg("--port")
            .arg(port.to_string())
            .env("HOME", home.canonicalize()?)
            .env_remove("WW_COMMAND_HOST")
            .env_remove("WW_COMMAND_IDENTITY")
            .env_remove("WW_EXECUTOR_FD")
            .env_remove("WW_COMMAND_RECIPIENT")
            .env_remove("WW_COMMAND_IMAGE")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .with_context(|| format!("ww {args:?} timed out"))??;
    let stdout = String::from_utf8(output.stdout)?;
    let stderr = String::from_utf8(output.stderr)?;
    if let Some(message) = error {
        ensure!(
            !output.status.success() && stdout.is_empty() && stderr.contains(message),
            "expected ww {args:?} to fail with {message:?}, got {} {stdout:?} {stderr:?}",
            output.status
        );
    } else {
        ensure!(output.status.success(), "ww {args:?} failed: {stderr}");
    }
    Ok(stdout)
}

async fn run_cli_env(
    home: &Path,
    port: u16,
    args: &[&str],
    ipfs_api: Option<&str>,
    ww_path: Option<&str>,
) -> Result<(std::process::ExitStatus, String, String)> {
    let mut command = tokio::process::Command::new(ww_bin());
    command
        .arg("run")
        .arg("--port")
        .arg(port.to_string())
        .args(args)
        .env("HOME", home.canonicalize()?)
        .env_remove("WW_COMMAND_HOST")
        .env_remove("WW_COMMAND_IDENTITY")
        .env_remove("WW_EXECUTOR_FD")
        .env_remove("WW_COMMAND_RECIPIENT")
        .env_remove("WW_COMMAND_IMAGE")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    match ipfs_api {
        Some(url) => command.env("IPFS_API", url),
        None => command.env_remove("IPFS_API"),
    };
    match ww_path {
        Some(path) => command.env("WW_PATH", path),
        None => command.env_remove("WW_PATH"),
    };
    let output = tokio::time::timeout(EXIT_TIMEOUT, command.output())
        .await
        .with_context(|| format!("ww run {args:?} timed out"))??;
    Ok((
        output.status,
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?,
    ))
}

async fn run_cli(
    home: &Path,
    port: u16,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String, String)> {
    run_cli_env(home, port, args, None, None).await
}

async fn check_cli(home: &Path, port: u16, pin: PeerId) -> Result<()> {
    let stdout = cli(home, port, &["auth", "check"], None).await?;
    ensure!(
        stdout.contains("Authenticated") && stdout.contains(&pin.to_string()),
        "unexpected authentication output: {stdout:?}"
    );
    Ok(())
}

fn policy_options() -> Result<NodeOptions> {
    let policy = Path::new("target/policy-cell/policy.wasm")
        .canonicalize()
        .context("run make policy-cell-probes")?;
    let mut options = NodeOptions::installed(None);
    options
        .mounts
        .push(format!("{}:/boot/auth.wasm", policy.display()));
    Ok(options)
}

fn mount_config(options: &mut NodeOptions, mode: &str) -> Result<tempfile::TempDir> {
    let config_layer = tempfile::tempdir()?;
    let etc = config_layer.path().join("etc");
    std::fs::create_dir(&etc)?;
    std::fs::write(etc.join("users"), config())?;
    std::fs::write(etc.join("mode"), mode)?;
    options
        .mounts
        .push(config_layer.path().canonicalize()?.display().to_string());
    Ok(config_layer)
}

async fn terminal(control: &mut libp2p_stream::Control, peer: PeerId) -> Result<VatDial<Terminal>> {
    let stream = rpc::user_terminal::open(control, peer).await?;
    Ok(connect(stream))
}

async fn client_swarm(
    address: Multiaddr,
    pin: PeerId,
) -> Result<libp2p::Swarm<libp2p_stream::Behaviour>> {
    let mut swarm = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            Default::default(),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        )?
        .with_behaviour(|_| libp2p_stream::Behaviour::new())?
        .build();
    ensure!(*swarm.local_peer_id() != pin);
    swarm.dial(DialOpts::peer_id(pin).addresses(vec![address]).build())?;
    loop {
        match swarm.select_next_some().await {
            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                ensure!(peer_id == pin);
                return Ok(swarm);
            }
            SwarmEvent::OutgoingConnectionError { error, .. } => return Err(error.into()),
            _ => {}
        }
    }
}

async fn exercise(
    address: Multiaddr,
    peer: PeerId,
    mode: &str,
    expected_path: &[cid::Cid],
) -> Result<()> {
    let mut swarm = client_swarm(address, peer).await?;
    let mut control = swarm.behaviour().new_control();
    let _driver = tokio::task::spawn_local(async move { while swarm.next().await.is_some() {} });
    let alice = terminal(&mut control, peer).await?;
    let session = login(&alice.bootstrap, peer, 3)
        .await
        .expect("Alice admitted");
    if mode == "general" {
        let response = session.graft_request().send().promise.await?;
        let grant = response.get()?;
        ensure!(grant.has_runtime() && grant.has_stat() && !grant.has_identity());
        ensure!(authority::command_path(grant)?.is_empty());
        let extras = grant.get_extras()?;
        ensure!(extras.len() == 1);
        let _: fixture_capnp::service::Client = authority::get_extra(&extras, "service")?;
        let wasm = required_artifact(STATUS_WASM_PATH);
        let mut load = grant.get_runtime()?.load_request();
        load.get().init_executable().set_bytecode(&wasm);
        let executor = cell::executable::loaded_bytecode(&wasm, load.send().promise.await?.get()?)?;
        let cid = executor.bytecode_cid_request().send().promise.await?;
        ensure!(cid.get()?.get_cid()?.to_str()? == ww::kernel::runtime_cid(&wasm).to_string());

        // open checks that Bob receives only the service, without Runtime or other extras.
        let bob = terminal(&mut control, peer).await?;
        let session = login(&bob.bootstrap, peer, 5).await.expect("Bob admitted");
        ensure!(expected_path.len() == 2 && expected_path[0] != expected_path[1]);
        for _ in 0..2 {
            let response = session.graft_request().send().promise.await?;
            let grant = response.get()?;
            ensure!(!grant.has_runtime() && !grant.has_identity() && !grant.has_authority());
            let path = authority::command_path(grant)?;
            ensure!(path.len() == expected_path.len());
            for (entry, expected) in path.into_iter().zip(expected_path) {
                ensure!(entry == expected.to_bytes());
            }
        }
        let reader = open(&session, false, &peer.to_bytes()).await?;
        ensure!(read(&reader).await? == 7);
        return Ok(());
    }
    let writer = open(&session, true, &peer.to_bytes()).await?;
    ensure!(read(&writer).await? == 7);
    write(&writer, 41).await?;

    let bob = terminal(&mut control, peer).await?;
    if matches!(mode, "exit" | "exit-zero") {
        // Bob triggers policy exit. Keep Alice's RPC and grant alive until
        // PID0 retires, even if Bob saw the denial before disconnection.
        let mut request = bob.bootstrap.login_request();
        request.get().set_signer(signer(peer, 5));
        if let Ok(response) = request.send().promise.await {
            ensure!(!response.get()?.has_session());
            ensure!(matches!(
                response.get()?.get_status()?,
                LoginStatus::BackendUnavailable | LoginStatus::StaleEpoch
            ));
        }
        let _ = alice.driver.await?;
        ensure!(read(&writer).await.is_err());
    } else {
        let session = login(&bob.bootstrap, peer, 5).await.expect("Bob admitted");
        let reader = open(&session, false, &peer.to_bytes()).await?;
        ensure!(read(&reader).await? == 41);
        assert_eq!(
            call_failure_code(&write(&reader, 99).await.unwrap_err()),
            Some(CallFailureCode::PermissionDenied)
        );
        ensure!(read(&writer).await? == 41);
        // The second credential for Alice resolves to the same writable grant.
        let alternate = terminal(&mut control, peer).await?;
        let session = login(&alternate.bootstrap, peer, 4)
            .await
            .expect("Alice's second key");
        let second_writer = open(&session, true, &peer.to_bytes()).await?;
        write(&second_writer, 43).await?;
        ensure!(read(&reader).await? == 43);

        let unknown = terminal(&mut control, peer).await?;
        assert_eq!(
            login(&unknown.bootstrap, peer, 9).await.err(),
            Some(LoginStatus::Denied)
        );
    }
    Ok(())
}

async fn run(mode: &str) -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let home = tempfile::tempdir()?;
    let admin = unused_addr().await;
    let mut options = policy_options()?;
    let host = ww::keys::generate()?;
    ww::keys::save(&host, &home.path().join(".ww/identity"))?;
    let pin = ww::keys::to_libp2p(&host)?.public().to_peer_id();
    options.insecure_ephemeral = false;
    let listen = unused_addr().await;
    options.listen_addr = Some(listen);
    let expected_exit = match mode {
        "exit" => Some(42),
        "exit-zero" => Some(0),
        _ => None,
    };
    let exit = expected_exit.is_some();
    options.tty = mode != "exit";
    if !exit {
        options.http_addr = Some(unused_addr().await);
    }
    let config_layer = mount_config(&mut options, mode)?;
    let mut expected_path = Vec::new();
    if mode == "general" {
        let priority = tempfile::tempdir()?;
        std::fs::write(
            priority.path().join("tool.wasm"),
            required_artifact(STATUS_WASM_PATH),
        )?;
        let directory: cid::Cid = ww::ipfs::HttpClient::new(format!("http://{kubo}"))
            .add_dir(priority.path())
            .await?
            .parse()?;
        std::fs::write(
            config_layer.path().join("etc/priority"),
            directory.to_bytes(),
        )?;
        expected_path.push(directory);
    }
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    wait_for_ready(&client, &format!("http://{admin}/readyz"), &mut node).await;
    if let Some(http) = options.http_addr {
        assert_status_route(&client, http, &node).await;
    }
    if mode == "general" {
        let root = activated_root(&client, admin, 0).await;
        expected_path.push(immutable_path_cid(&client, kubo, &root, "bin").await);
        // The Host's own key has no enrollment in this replacement policy.
        cli(
            home.path(),
            listen.port(),
            &["auth", "check"],
            Some("authentication denied"),
        )
        .await?;
    }
    let address = format!("/ip4/127.0.0.1/tcp/{}", listen.port()).parse()?;
    tokio::time::timeout(
        EXIT_TIMEOUT,
        tokio::task::LocalSet::new().run_until(exercise(address, pin, mode, &expected_path)),
    )
    .await
    .context("Terminal RPC timeout")
    .and_then(|r| r)
    .with_context(|| node.logs())?;
    if !exit {
        node.close_stdin();
    }
    let status = node.wait(EXIT_TIMEOUT).await;
    assert_eq!(status.code(), Some(i32::from(exit)), "{}", node.logs());
    if let Some(code) = expected_exit {
        let diagnostic = format!("policy exited unexpectedly with status {code}");
        let logs = node.logs();
        if !logs.contains(&diagnostic) {
            bail!("missing PID0 exit diagnostic\n{logs}");
        }
        ensure!(
            count_event_code(&logs, 1) == 0,
            "Host misclassified a policy exit after readiness\n{logs}"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes and Kubo"]
async fn rust_pid0_policy_grants_from_config_layer() -> Result<()> {
    run("normal").await
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes and Kubo"]
async fn rust_pid0_policy_replacement_selects_execution() -> Result<()> {
    run("general").await
}

#[tokio::test]
#[ignore = "requires make std policy-cell-only and Kubo"]
async fn rust_pid0_policy_cli_distinguishes_denial_from_missing_stat() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    // The local client always uses the Host principal. Boot once as Bob
    // (a read-only session) and once as an unenrolled principal.
    for seed in [5, 9] {
        let home = tempfile::tempdir()?;
        let host = SigningKey::from_bytes(&[seed; 32]);
        ww::keys::save(&host, &home.path().join(".ww/identity"))?;
        let admin = unused_addr().await;
        let listen = unused_addr().await;
        let port = listen.port();
        let mut options = policy_options()?;
        options.insecure_ephemeral = false;
        options.listen_addr = Some(listen);
        options.http_addr = Some(unused_addr().await);
        let _config_layer = mount_config(&mut options, "normal")?;
        let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
        wait_for_ready(&client, &format!("http://{admin}/readyz"), &mut node).await;
        if seed == 5 {
            let pin = ww::keys::to_libp2p(&host)?.public().to_peer_id();
            check_cli(home.path(), port, pin).await?;
            cli(home.path(), port, &["stat"], Some("session lacks Stat")).await?;
            for source in ["welcome", "./program.wasm"] {
                let (status, stdout, stderr) = run_cli(home.path(), port, &[source]).await?;
                ensure!(
                    !status.success()
                        && stdout.is_empty()
                        && stderr.contains("session lacks execution authority"),
                    "read-only command {source}: {status} stdout={stdout:?} stderr={stderr:?}"
                );
            }
        } else {
            cli(
                home.path(),
                port,
                &["auth", "check"],
                Some("authentication denied"),
            )
            .await?;
            cli(home.path(), port, &["stat"], Some("authentication denied")).await?;
            for source in ["welcome", "./program.wasm"] {
                let (status, stdout, stderr) = run_cli(home.path(), port, &[source]).await?;
                ensure!(
                    !status.success()
                        && stdout.is_empty()
                        && stderr.contains("authentication denied"),
                    "unenrolled command {source}: {status} stdout={stdout:?} stderr={stderr:?}"
                );
            }
        }
        node.close_stdin();
        ensure!(node.wait(EXIT_TIMEOUT).await.success(), "{}", node.logs());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes and Kubo"]
async fn rust_pid0_policy_exit_retires_generation() -> Result<()> {
    run("exit").await?;
    run("exit-zero").await
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes and Kubo"]
async fn rust_pid0_policy_startup_failure_never_ready() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    for case in ["missing-config", "fail-start", "invalid-wasm"] {
        let home = tempfile::tempdir()?;
        let admin = unused_addr().await;
        let mut options = if case == "invalid-wasm" {
            let file = home.path().join("invalid.wasm");
            std::fs::write(&file, b"invalid policy")?;
            let mut options = NodeOptions::installed(None);
            options.mounts.push(format!(
                "{}:/boot/auth.wasm",
                file.canonicalize()?.display()
            ));
            options
        } else {
            policy_options()?
        };
        let _config_layer = (case == "fail-start")
            .then(|| mount_config(&mut options, case))
            .transpose()?;
        let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
        let (exit, _) = wait_for_exit_without_readiness(&client, admin, &mut node).await;
        let logs = node.logs();
        assert_eq!(exit.code(), Some(1), "{case}: {logs}");
        assert!(
            logs.contains("PID0 #initialize returned err (code 2)")
                && logs.contains("failed to activate /boot/auth.wasm")
                && count_event_code(&logs, 1) == 1,
            "{case}: {logs}"
        );
    }
    Ok(())
}
