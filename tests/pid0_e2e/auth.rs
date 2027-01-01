//! Exercise the packaged kernel and policy over separate effective FHS layers.
use super::{policy_client::*, *};
use anyhow::{bail, ensure, Context, Result};
use authority::{
    auth_capnp::LoginStatus,
    call_failure_code,
    system_capnp::{executor, membrane, runtime},
    CallFailureCode,
};
use futures::StreamExt;
use libp2p::{
    swarm::{dial_opts::DialOpts, SwarmEvent},
    Multiaddr, SwarmBuilder,
};
use rpc::vat_dial::{connect, VatDial};

#[path = "owner.rs"]
mod owner;
#[path = "auth/runtime_pull.rs"]
mod runtime_pull;

// Exercise the native client in a fresh process for every invocation.
async fn cli(home: &Path, port: u16, args: &[&str], error: Option<&str>) -> Result<String> {
    let output = tokio::time::timeout(
        EXIT_TIMEOUT,
        tokio::process::Command::new(ww_bin())
            .args(args)
            .arg("--port")
            .arg(port.to_string())
            .env("HOME", home.canonicalize()?)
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

async fn command_output(
    home: &Path,
    args: &[&str],
) -> Result<(std::process::ExitStatus, String, String)> {
    command_output_env(home, args, None).await
}

async fn command_output_env(
    home: &Path,
    args: &[&str],
    ipfs_api: Option<&str>,
) -> Result<(std::process::ExitStatus, String, String)> {
    let mut command = tokio::process::Command::new(ww_bin());
    command
        .args(args)
        .env("HOME", home.canonicalize()?)
        .env("NO_COLOR", "1")
        .env_remove("WW_PATH")
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_IDENTITY")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    match ipfs_api {
        Some(url) => command.env("IPFS_API", url),
        None => command.env_remove("IPFS_API"),
    };
    let output = tokio::time::timeout(EXIT_TIMEOUT, command.output())
        .await
        .with_context(|| format!("ww {args:?} timed out"))??;
    Ok((
        output.status,
        String::from_utf8(output.stdout)?,
        String::from_utf8(output.stderr)?,
    ))
}

async fn run_container_cli(
    home: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<(std::process::ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut command = tokio::process::Command::new(ww_bin());
    command
        .args(args)
        .env("HOME", home.canonicalize()?)
        .env("NO_COLOR", "1")
        .env_remove("WW_PATH")
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_IDENTITY")
        .env_remove("IPFS_API")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().context("open container stdin")?;
    tokio::io::AsyncWriteExt::write_all(&mut stdin, input).await?;
    drop(stdin);
    let output = tokio::time::timeout(EXIT_TIMEOUT, child.wait_with_output())
        .await
        .context("ww run --container timed out")??;
    Ok((output.status, output.stdout, output.stderr))
}

fn manifest_cid(manifest: &str) -> Result<Vec<u8>> {
    let digest = hex::decode(
        manifest
            .strip_prefix("sha256:")
            .context("manifest digest")?,
    )?;
    let hash = cid::multihash::Multihash::wrap(0x12, &digest)?;
    Ok(cid::Cid::new_v1(0x55, hash).to_bytes())
}

fn manifest_cid_text(manifest: &str) -> Result<String> {
    let bytes = manifest_cid(manifest)?;
    Ok(cid::Cid::try_from(bytes)?.to_string())
}

fn check_native_reservation(
    detail: &serde_json::Value,
    manifest_digest: &str,
    owner: &[u8],
) -> Result<()> {
    let owner_hex = hex::encode(owner);
    let manifest_cid = manifest_cid_text(manifest_digest)?;
    ensure!(
        detail["owner"].as_str() == Some(owner_hex.as_str()),
        "native reservation owner mismatch: {detail}"
    );
    ensure!(
        detail["manifest"].as_str() == Some(manifest_digest),
        "native reservation manifest mismatch: {detail}"
    );
    ensure!(
        detail["manifest_cid"].as_str() == Some(manifest_cid.as_str()),
        "native reservation manifest CID mismatch: {detail}"
    );
    ensure!(
        detail["executable_cid"].as_str() == Some(manifest_cid.as_str()),
        "native reservation executable CID mismatch: {detail}"
    );
    ensure!(
        detail["platform"].as_str() == Some("linux/arm64"),
        "native reservation platform mismatch: {detail}"
    );
    Ok(())
}

fn receipt_set(state: &Path) -> Result<std::collections::HashSet<PathBuf>> {
    let mut receipts = std::collections::HashSet::new();
    for entry in std::fs::read_dir(state)? {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("host-") && name.ends_with(".json"))
        {
            receipts.insert(path);
        }
    }
    Ok(receipts)
}

async fn wait_receipt(
    state: &Path,
    previous: &std::collections::HashSet<PathBuf>,
) -> Result<(PathBuf, Vec<serde_json::Value>)> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let current = receipt_set(state)?;
        let fresh: Vec<_> = current.difference(previous).cloned().collect();
        ensure!(fresh.len() <= 1, "multiple native receipts: {fresh:?}");
        if let Some(receipt) = fresh.into_iter().next() {
            if let Ok(bytes) = std::fs::read(&receipt) {
                if let Ok(events) = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) {
                    return Ok((receipt, events));
                }
            }
        }
        ensure!(
            Instant::now() < deadline,
            "timed out waiting for native receipt in {}",
            state.display()
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn check_native_receipt(
    state: &Path,
    receipt: &Path,
    events: &[serde_json::Value],
    manifest_digest: &str,
    wall_millis: u64,
    owner: &[u8],
) -> Result<String> {
    let names: Vec<_> = events
        .iter()
        .map(|event| event["event"].as_str().context("receipt event"))
        .collect::<Result<_>>()?;
    ensure!(
        names
            == [
                "reserved",
                "dispatch",
                "admitted",
                "private-wait",
                "output-complete",
                "reaped",
                "released",
            ],
        "unexpected native receipt order: {names:?}"
    );
    let detail = |name: &str| -> Result<&serde_json::Value> {
        Ok(&events
            .iter()
            .find(|event| event["event"] == name)
            .with_context(|| format!("missing receipt event {name}"))?["detail"])
    };
    check_native_reservation(detail("reserved")?, manifest_digest, owner)?;
    ensure!(
        detail("dispatch")?["wall_millis"].as_u64() == Some(wall_millis),
        "native dispatch limits mismatch"
    );
    ensure!(
        detail("private-wait")?.as_i64() == Some(23),
        "native private wait mismatch: {}",
        detail("private-wait")?
    );
    ensure!(
        detail("output-complete")?.as_bool() == Some(true),
        "native output incomplete"
    );
    let admitted = detail("admitted")?.as_str().context("admitted instance")?;
    ensure!(
        admitted.starts_with("ww:cell:v1:"),
        "unexpected native instance id: {admitted}"
    );
    check_native_cleanup(state, receipt)?;
    Ok(admitted.trim_start_matches("ww:cell:v1:").to_owned())
}

fn check_native_cleanup(state: &Path, receipt: &Path) -> Result<()> {
    let console_name = receipt
        .file_name()
        .and_then(|name| name.to_str())
        .context("receipt name")?
        .replace("host-", "console-")
        .replace(".json", ".log");
    let raw = std::fs::read(state.join(console_name))?;
    let raw_text = String::from_utf8_lossy(&raw);
    ensure!(
        raw_text.contains("\"cleanup_verified\":true"),
        "missing native cleanup evidence"
    );
    // The supervisor's exit receipt and observer census can interleave on the
    // shared console pipe. Remove the receipt line before scanning census lines.
    let mut normalized = raw_text.into_owned();
    while let Some(start) = normalized.find("ww-exit {") {
        let end = normalized[start..]
            .find('\n')
            .map_or(normalized.len(), |offset| start + offset + 1);
        normalized.replace_range(start..end, "");
    }
    let observe: Vec<_> = normalized
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| line.starts_with("ww-observe processes="))
        .collect();
    ensure!(
        observe
            .last()
            .is_some_and(|line| line.ends_with("processes=0 cgroups=0 mounts=0 state=0")),
        "native census did not return to zero"
    );
    ensure!(
        observe
            .iter()
            .any(|line| !line.ends_with("processes=0 cgroups=0 mounts=0 state=0")),
        "native census never observed activity"
    );
    ensure!(
        !std::fs::read_dir(state)?
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".guest-")),
        "native store lease remained"
    );
    Ok(())
}

async fn hold_native_grant(
    session: &membrane::Client,
    route: &str,
    manifest: &[u8],
) -> Result<executor::Client> {
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    let executor = if grant.has_runtime() {
        ensure!(route == "runtime", "unexpected Runtime on direct route");
        let runtime = grant.get_runtime()?;
        let mut load = runtime.load_request();
        let mut image = load.get().init_executable().init_container();
        image.set_manifest(manifest);
        image.set_platform("linux/arm64");
        let response = load.send().promise.await?;
        let reply = response.get()?;
        let authority::system_capnp::load_outcome::Loaded(loaded) = reply.get_outcome()?.which()?
        else {
            bail!("expected loaded native container");
        };
        ensure!(
            !loaded.has_source_file() && loaded.get_executable_cid()? == manifest,
            "unexpected loaded container identity"
        );
        ensure!(
            loaded.has_resolved_container(),
            "container load omitted resolvedContainer metadata"
        );
        let resolved = loaded.get_resolved_container()?;
        ensure!(
            resolved.get_manifest()? == manifest
                && resolved.get_platform()?.to_str()? == "linux/arm64",
            "resolvedContainer metadata mismatch"
        );
        let mut root = runtime.load_request();
        root.get().init_executable().set_container_root(manifest);
        ensure!(
            root.send().promise.await.is_err(),
            "prepared Runtime accepted a portable container root"
        );
        reply.get_executor()?
    } else {
        ensure!(route != "runtime", "missing Runtime on runtime route");
        authority::get_extra(&grant.get_extras()?, "command.executor")?
    };
    let mut narrow = executor.with_limits_request();
    narrow.get().set_single_use(true);
    let derived = narrow.send().promise.await?.get()?.get_executor()?;
    for binding in [&executor, &derived] {
        ensure!(
            binding
                .executable_cid_request()
                .send()
                .promise
                .await?
                .get()?
                .get_cid()?
                == manifest,
            "native grant identity mismatch"
        );
    }
    Ok(executor)
}

async fn expect_ww(home: &Path, args: &[&str], error: Option<&str>) -> Result<String> {
    let (status, stdout, stderr) = command_output(home, args).await?;
    if let Some(message) = error {
        ensure!(
            !status.success() && stdout.is_empty() && stderr.contains(message),
            "expected ww {args:?} to fail with {message:?}, got {status} {stdout:?} {stderr:?}"
        );
    } else {
        ensure!(status.success(), "ww {args:?} failed: {stderr}");
    }
    Ok(stdout)
}

fn write_host_profile(home: &Path, name: &str, content: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let home = home.canonicalize()?;
    let ww = home.join(".ww");
    let hosts = ww.join("hosts");
    std::fs::create_dir_all(&hosts)?;
    std::fs::set_permissions(&ww, std::fs::Permissions::from_mode(0o700))?;
    std::fs::set_permissions(&hosts, std::fs::Permissions::from_mode(0o700))?;
    let path = hosts.join(name);
    std::fs::write(&path, content)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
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
        let cid = executor.executable_cid_request().send().promise.await?;
        ensure!(cid.get()?.get_cid()? == ww::kernel::runtime_cid(&wasm).to_bytes());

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
    if exit {
        let status = node.wait(EXIT_TIMEOUT).await;
        assert_eq!(status.code(), Some(1), "{}", node.logs());
    }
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
    if !exit {
        // A healthy generation no longer ends when stdin closes; stop the
        // node the same way the harness teardown does.
        stop_node(node).await;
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
        stop_node(node).await;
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
        assert_eq!(count_event_code(&logs, 1), 1, "{case}: {logs}");
        if case == "invalid-wasm" {
            assert!(
                logs.contains("PID0 startup failed: unpaired boot/auth.wasm"),
                "{logs}"
            );
        } else {
            assert!(
                logs.contains("PID0 #initialize returned err (code 2)")
                    && logs.contains("failed to activate /boot/auth.wasm"),
                "{case}: {logs}"
            );
        }
    }
    Ok(())
}

async fn ipns_stem_endpoint(
    key: &libp2p::identity::Keypair,
    initial: Vec<u8>,
) -> (
    String,
    tokio::sync::watch::Sender<Vec<u8>>,
    tokio::task::JoinHandle<()>,
) {
    use axum::http::{header, StatusCode};
    use axum::routing::get;

    let (sender, record) = watch::channel(initial);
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
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (url, sender, server)
}

fn ipns_binding(key: &libp2p::identity::Keypair, cid: &str, seq: u64) -> Vec<u8> {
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

async fn publish_policy_layer(kubo: SocketAddr, mode: &str) -> Result<cid::Cid> {
    let layer = tempfile::tempdir()?;
    for (destination, source) in [
        ("boot/kernel.wasm", "std/kernel/bin/main.wasm"),
        ("boot/auth.wasm", "target/policy-cell/policy.wasm"),
        ("bin/status.wasm", "std/status/bin/status.wasm"),
    ] {
        let path = layer.path().join(destination);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::copy(source, path).with_context(|| format!("copy {source}"))?;
    }
    let etc = layer.path().join("etc");
    std::fs::create_dir_all(&etc)?;
    std::fs::write(etc.join("users"), config())?;
    std::fs::write(etc.join("mode"), mode)?;
    let root = ww::ipfs::HttpClient::new(format!("http://{kubo}"))
        .add_dir(layer.path())
        .await?;
    Ok(root.parse()?)
}

async fn wait_epoch(
    client: &reqwest::Client,
    admin: SocketAddr,
    node: &mut RunningNode,
    seq: u64,
) -> Result<()> {
    let deadline = Instant::now() + BOOT_TIMEOUT;
    loop {
        if let Some(status) = node.try_wait() {
            bail!("Host exited before epoch {seq}: {status}\n{}", node.logs());
        }
        if Instant::now() >= deadline {
            bail!("timed out waiting for epoch {seq}\n{}", node.logs());
        }
        let ready = client
            .get(format!("http://{admin}/readyz"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if ready {
            if let Ok(response) = client.get(format!("http://{admin}/version")).send().await {
                if response.status().is_success() {
                    if let Ok(version) = response.json::<serde_json::Value>().await {
                        if version["kernel_epoch_seq"] == seq {
                            return Ok(());
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn open_leaf(
    session: &membrane::Client,
    stat: bool,
    runtime_grant: bool,
    peer: &[u8],
) -> Result<(fixture_capnp::leaf::Client, Option<runtime::Client>)> {
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    ensure!(grant.get_peer_id()? == peer);
    ensure!(grant.has_stat() == stat);
    ensure!(grant.has_runtime() == runtime_grant);
    ensure!(!grant.has_identity() && !grant.has_authority());
    ensure!(!grant.has_network() && !grant.has_routing());
    let extras = grant.get_extras()?;
    ensure!(extras.len() == 1);
    let service: fixture_capnp::service::Client = authority::get_extra(&extras, "service")?;
    let runtime = grant
        .has_runtime()
        .then(|| grant.get_runtime())
        .transpose()?;
    let leaf = service
        .open_request()
        .send()
        .promise
        .await?
        .get()?
        .get_leaf()?;
    Ok((leaf, runtime))
}

async fn spawn_counted(
    runtime: &runtime::Client,
    peer: PeerId,
) -> Result<([u8; 32], executor::Client)> {
    let wasm = wat::parse_str(include_str!("../fixtures/counted-start-component.wat"))?;
    let mut load = runtime.load_request();
    load.get().init_executable().set_bytecode(&wasm);
    let executor = cell::executable::loaded_bytecode(&wasm, load.send().promise.await?.get()?)?;
    let (_epoch, receiver) = watch::channel(authority::Epoch::zero());
    let mut spawn = executor.spawn_request();
    spawn
        .get()
        .set_membrane(authority::membrane_client(receiver, peer.to_bytes()));
    let child = spawn.send().promise.await?;
    let id: [u8; 32] = child.get()?.get_instance_id()?.get_bytes()?.try_into()?;
    let exit = child
        .get()?
        .get_process()?
        .wait_request()
        .send()
        .promise
        .await?;
    ensure!(exit.get()?.get_exit_code() == 0);
    Ok((id, executor))
}

#[allow(clippy::too_many_arguments)]
async fn exercise_live_replacement(
    home: &Path,
    port: u16,
    address: libp2p::Multiaddr,
    pin: PeerId,
    admin: SocketAddr,
    client: &reqwest::Client,
    node: &mut RunningNode,
    stem_key: &libp2p::identity::Keypair,
    records: &watch::Sender<Vec<u8>>,
    new_root: &cid::Cid,
) -> Result<()> {
    check_cli(home, port, pin).await?;
    let stat = cli(home, port, &["stat"], None).await?;
    ensure!(
        stat.contains(&pin.to_string()) && stat.contains("Listen"),
        "unexpected Stat output: {stat:?}"
    );
    let component = wat::parse_str(include_str!("../fixtures/counted-start-component.wat"))?;
    let local = home.canonicalize()?.join("explicit.wasm");
    std::fs::write(&local, &component)?;
    let local = local.to_str().context("local path")?.to_owned();
    let (status, stdout, stderr) = run_cli(home, port, &[&local, "--flag", "two words"]).await?;
    ensure!(
        status.success() && stdout.is_empty() && stderr.is_empty(),
        "owner CLI run failed: {status} stdout={stdout:?} stderr={stderr:?}"
    );

    let mut alice_swarm = client_swarm(address.clone(), pin).await?;
    let mut alice_control = alice_swarm.behaviour().new_control();
    let _alice_driver =
        tokio::task::spawn_local(async move { while alice_swarm.next().await.is_some() {} });
    let alice_connection = terminal(&mut alice_control, pin).await?;
    let alice = login(&alice_connection.bootstrap, pin, 3)
        .await
        .expect("Alice admitted");
    let (alice_leaf, alice_runtime) = open_leaf(&alice, true, true, &pin.to_bytes()).await?;
    let runtime = alice_runtime.context("Alice missing Runtime")?;
    ensure!(read(&alice_leaf).await? == 7);
    let (old_id, old_executor) = spawn_counted(&runtime, pin).await?;

    {
        let future_credential = terminal(&mut alice_control, pin).await?;
        ensure!(
            login(&future_credential.bootstrap, pin, 6).await.err() == Some(LoginStatus::Denied),
            "replacement credential admitted before policy replacement"
        );
    }

    let mut bob_swarm = client_swarm(address.clone(), pin).await?;
    let mut bob_control = bob_swarm.behaviour().new_control();
    let _bob_driver =
        tokio::task::spawn_local(async move { while bob_swarm.next().await.is_some() {} });
    let bob_connection = terminal(&mut bob_control, pin).await?;
    let bob = login(&bob_connection.bootstrap, pin, 5)
        .await
        .expect("Bob admitted");
    let (bob_leaf, bob_runtime) = open_leaf(&bob, false, false, &pin.to_bytes()).await?;
    ensure!(bob_runtime.is_none());
    ensure!(read(&bob_leaf).await? == 7);
    let error = write(&bob_leaf, 99).await.unwrap_err();
    ensure!(
        call_failure_code(&error) == Some(CallFailureCode::PermissionDenied),
        "Bob direct write: {error:?}"
    );

    // Independent native CLI credentials against one Host: Bob has its own
    // default credential, profile with an explicit address, and direct
    // multiaddr selection. The profile credential for Alice's replacement key
    // is distinct from both the Host PeerID and that HOME's default identity.
    let bob_home = tempfile::tempdir()?;
    ww::keys::save(
        &SigningKey::from_bytes(&[5; 32]),
        &bob_home.path().join(".ww/identity"),
    )?;
    write_host_profile(
        bob_home.path(),
        "office",
        &format!("peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{port}\n"),
    )?;
    let bob_auth = expect_ww(
        bob_home.path(),
        &["auth", "check", "--host", "office"],
        None,
    )
    .await?;
    ensure!(
        bob_auth.contains("Authenticated") && bob_auth.contains(&pin.to_string()),
        "unexpected Bob profile authentication output: {bob_auth:?}"
    );
    expect_ww(
        bob_home.path(),
        &["stat", "--host", "office"],
        Some("session lacks Stat"),
    )
    .await?;
    let (status, stdout, stderr) = command_output(
        bob_home.path(),
        &[
            "run",
            "--host",
            "office",
            "--ipfs-url",
            "http://127.0.0.1:1",
            &local,
        ],
    )
    .await?;
    ensure!(
        !status.success()
            && stdout.is_empty()
            && stderr.contains("session lacks execution authority"),
        "Bob profile run: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    let direct = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{pin}");
    expect_ww(bob_home.path(), &["auth", "check", "--host", &direct], None).await?;

    // Explicit addresses are exclusive; bare PeerID and address-less profile
    // failures do not fall back to localhost.
    let offline = "http://127.0.0.1:1/private-kubo-endpoint";
    let bare = pin.to_string();
    let (status, stdout, stderr) = command_output(
        bob_home.path(),
        &["auth", "check", "--host", &bare, "--ipfs-url", offline],
    )
    .await?;
    ensure!(
        !status.success()
            && stdout.is_empty()
            && stderr.contains("cannot resolve Host PeerID")
            && !stderr.contains("private-kubo-endpoint"),
        "bare PeerID offline routing: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    write_host_profile(bob_home.path(), "routed", &format!("peer_id={pin}\n"))?;
    let (status, stdout, stderr) = command_output(
        bob_home.path(),
        &["auth", "check", "--host", "routed", "--ipfs-url", offline],
    )
    .await?;
    ensure!(
        !status.success()
            && stdout.is_empty()
            && stderr.contains("cannot resolve Host PeerID")
            && !stderr.contains("private-kubo-endpoint"),
        "profile offline routing: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    expect_ww(
        bob_home.path(),
        &["auth", "check", "--host", "../bad"],
        Some("Host profile name"),
    )
    .await?;
    write_host_profile(
        bob_home.path(),
        "writable",
        &format!("peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{port}\n"),
    )?;
    {
        use std::os::unix::fs::PermissionsExt;
        let path = bob_home.path().canonicalize()?.join(".ww/hosts/writable");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664))?;
    }
    expect_ww(
        bob_home.path(),
        &["auth", "check", "--host", "writable"],
        Some("must not be writable"),
    )
    .await?;
    let wrong_pin = ww::keys::to_libp2p(&SigningKey::from_bytes(&[10; 32]))?
        .public()
        .to_peer_id();
    write_host_profile(
        bob_home.path(),
        "wrong",
        &format!("peer_id={wrong_pin}\naddress=/ip4/127.0.0.1/tcp/{port}\n"),
    )?;
    expect_ww(
        bob_home.path(),
        &["auth", "check", "--host", "wrong"],
        Some("Host identity mismatch"),
    )
    .await?;
    let wrong_direct = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{wrong_pin}");
    expect_ww(
        bob_home.path(),
        &["auth", "check", "--host", &wrong_direct],
        Some("Host identity mismatch"),
    )
    .await?;

    let alice2_home = tempfile::tempdir()?;
    ww::keys::save(
        &SigningKey::from_bytes(&[9; 32]),
        &alice2_home.path().join(".ww/identity"),
    )?;
    ww::keys::save(
        &SigningKey::from_bytes(&[6; 32]),
        &alice2_home.path().join(".ww/credentials/office"),
    )?;
    write_host_profile(
        alice2_home.path(),
        "office",
        &format!("peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{port}\ncredential=~/.ww/credentials/office\n"),
    )?;
    let before = command_output(alice2_home.path(), &["auth", "check", "--host", "office"]).await?;
    ensure!(
        !before.0.success() && before.1.is_empty() && before.2.contains("authentication denied"),
        "future credential admitted before policy replacement: {} {:?} {:?}",
        before.0,
        before.1,
        before.2
    );

    let delegate_wasm = std::fs::read("target/policy-cell/delegate.wasm")?;
    let mut load = runtime.load_request();
    load.get().init_executable().set_bytecode(&delegate_wasm);
    let delegate_executor =
        cell::executable::loaded_bytecode(&delegate_wasm, load.send().promise.await?.get()?)?;
    let mut spawn = delegate_executor.spawn_request();
    spawn.get().set_membrane(bob.clone());
    let child = spawn.send().promise.await?;
    let _delegate_process = child.get()?.get_process()?;
    let bootstrap = _delegate_process.bootstrap_request().send().promise.await?;
    let delegate: fixture_capnp::delegate::Client =
        bootstrap.get()?.get_cap().get_as_capability()?;
    let reply = delegate.check_request().send().promise.await?;
    ensure!(reply.get()?.get_value() == 7);
    let delegated_leaf = reply.get()?.get_leaf()?;
    let error = write(&delegated_leaf, 88).await.unwrap_err();
    ensure!(
        call_failure_code(&error) == Some(CallFailureCode::PermissionDenied),
        "Bob delegated write: {error:?}"
    );
    ensure!(read(&delegated_leaf).await? == 7);
    write(&alice_leaf, 41).await?;
    ensure!(read(&bob_leaf).await? == 41);
    ensure!(read(&delegated_leaf).await? == 41);

    let mut pending_swarm = client_swarm(address.clone(), pin).await?;
    let mut pending_control = pending_swarm.behaviour().new_control();
    let _pending_driver =
        tokio::task::spawn_local(async move { while pending_swarm.next().await.is_some() {} });
    let pending_connection = terminal(&mut pending_control, pin).await?;
    let pending_login = async move {
        let mut request = pending_connection.bootstrap.login_request();
        request.get().set_signer(signer(pin, 4));
        match request.send().promise.await {
            Ok(response) => {
                let result = response.get()?;
                let status = result.get_status()?;
                ensure!(!result.has_session());
                ensure!(
                    matches!(
                        status,
                        LoginStatus::StaleEpoch | LoginStatus::BackendUnavailable
                    ),
                    "pending login status: {status:?}"
                );
                Ok::<(), anyhow::Error>(())
            }
            Err(error) if error.kind == capnp::ErrorKind::Disconnected => Ok(()),
            Err(error) => Err(error.into()),
        }
    };
    tokio::pin!(pending_login);
    {
        let marker = async {
            loop {
                if read(&alice_leaf).await? == 42 {
                    return Ok::<(), anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        };
        tokio::pin!(marker);
        tokio::select! {
            result = &mut pending_login => bail!("pending login ended before replacement: {result:?}"),
            result = &mut marker => result?,
        }
    }
    records.send(ipns_binding(stem_key, &new_root.to_string(), 1))?;
    tokio::time::timeout(Duration::from_secs(30), pending_login)
        .await
        .context("pending login did not retire after policy replacement")??;

    let stale = tokio::time::timeout(Duration::from_secs(5), async {
        let session = alice.graft_request().send().promise.await;
        let direct = read(&alice_leaf).await;
        let bob_direct = read(&bob_leaf).await;
        let delegated = read(&delegated_leaf).await;
        let executor = old_executor.executable_cid_request().send().promise.await;
        Ok::<bool, anyhow::Error>(
            session.is_err()
                && direct.is_err()
                && bob_direct.is_err()
                && delegated.is_err()
                && executor.is_err(),
        )
    })
    .await
    .context("stale reference check timed out")??;
    ensure!(stale, "old authority survived policy replacement");

    wait_epoch(client, admin, node, 1).await?;

    let removed = terminal(&mut alice_control, pin).await?;
    ensure!(
        login(&removed.bootstrap, pin, 3).await.err() == Some(LoginStatus::Denied),
        "removed credential admitted"
    );
    let unknown = terminal(&mut alice_control, pin).await?;
    ensure!(
        login(&unknown.bootstrap, pin, 9).await.err() == Some(LoginStatus::Denied),
        "unknown credential admitted"
    );

    let key6_connection = terminal(&mut alice_control, pin).await?;
    let key6 = login(&key6_connection.bootstrap, pin, 6)
        .await
        .expect("replacement credential admitted");
    let (key6_leaf, key6_runtime) = open_leaf(&key6, true, true, &pin.to_bytes()).await?;
    let key6_runtime = key6_runtime.context("key6 missing Runtime")?;
    ensure!(read(&key6_leaf).await? == 7);
    write(&key6_leaf, 43).await?;
    let (key6_id, _key6_executor) = spawn_counted(&key6_runtime, pin).await?;
    ensure!(key6_id != old_id);

    let key4_connection = terminal(&mut alice_control, pin).await?;
    let key4 = login(&key4_connection.bootstrap, pin, 4)
        .await
        .expect("rotated second Alice credential admitted");
    let (key4_leaf, key4_runtime) = open_leaf(&key4, true, true, &pin.to_bytes()).await?;
    let key4_runtime = key4_runtime.context("key4 missing Runtime")?;
    ensure!(read(&key4_leaf).await? == 43);
    let (key4_id, _key4_executor) = spawn_counted(&key4_runtime, pin).await?;
    ensure!(key4_id != old_id && key4_id != key6_id);

    let bob_new_connection = terminal(&mut alice_control, pin).await?;
    let bob_new = login(&bob_new_connection.bootstrap, pin, 5)
        .await
        .expect("Bob reregistered");
    let (bob_new_leaf, bob_new_runtime) =
        open_leaf(&bob_new, false, false, &pin.to_bytes()).await?;
    ensure!(bob_new_runtime.is_none());
    ensure!(read(&bob_new_leaf).await? == 43);
    let error = write(&bob_new_leaf, 99).await.unwrap_err();
    ensure!(
        call_failure_code(&error) == Some(CallFailureCode::PermissionDenied),
        "Bob fresh write: {error:?}"
    );

    // Recover through independent native processes and fresh TCP connections.
    // Key 4's old login was pending. Both Alice credentials must now work.
    ww::keys::save(
        &SigningKey::from_bytes(&[4; 32]),
        &alice2_home.path().join(".ww/credentials/second"),
    )?;
    write_host_profile(
        alice2_home.path(),
        "second",
        &format!("peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{port}\ncredential=~/.ww/credentials/second\n"),
    )?;
    let check = &["auth", "check", "--host", "office"];
    let (bob_after, alice2_auth, second_stat, _) = tokio::try_join!(
        expect_ww(bob_home.path(), check, None),
        expect_ww(alice2_home.path(), check, None),
        expect_ww(alice2_home.path(), &["stat", "--host", "second"], None),
        cli(
            home,
            port,
            &["auth", "check"],
            Some("authentication denied")
        ),
    )?;
    ensure!(
        second_stat.contains("Connected peers") && second_stat.contains(&pin.to_string()),
        "unexpected second credential Stat output: {second_stat:?}"
    );
    ensure!(
        bob_after.contains(&pin.to_string()),
        "unexpected Bob fresh authentication output: {bob_after:?}"
    );
    expect_ww(
        bob_home.path(),
        &["stat", "--host", "office"],
        Some("session lacks Stat"),
    )
    .await?;
    let (status, stdout, stderr) =
        command_output(bob_home.path(), &["run", "--host", "office", &local]).await?;
    ensure!(
        !status.success()
            && stdout.is_empty()
            && stderr.contains("session lacks execution authority"),
        "Bob fresh run: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    ensure!(
        alice2_auth.contains(&pin.to_string()),
        "unexpected Alice2 fresh authentication output: {alice2_auth:?}"
    );
    let alice2_stat = expect_ww(alice2_home.path(), &["stat", "--host", "office"], None).await?;
    ensure!(
        alice2_stat.contains("Connected peers"),
        "unexpected Alice2 Stat output: {alice2_stat:?}"
    );
    let (status, stdout, stderr) = command_output(
        alice2_home.path(),
        &["run", "--host", "office", &local, "--flag", "two words"],
    )
    .await?;
    ensure!(
        status.success() && stdout.is_empty() && stderr.is_empty(),
        "Alice2 profile run failed after replacement: {status} stdout={stdout:?} stderr={stderr:?}"
    );

    cli(home, port, &["stat"], Some("authentication denied")).await?;
    let (status, stdout, stderr) = run_cli(home, port, &[&local]).await?;
    ensure!(
        !status.success() && stdout.is_empty() && stderr.contains("authentication denied"),
        "removed CLI run: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes and online Kubo"]
async fn rust_pid0_policy_cli_resolves_peer_id_and_profile_through_kubo() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let home = tempfile::tempdir()?;
    let host_key = SigningKey::from_bytes(&[9; 32]);
    ww::keys::save(&host_key, &home.path().join(".ww/identity"))?;
    let pin = ww::keys::to_libp2p(&host_key)?.public().to_peer_id();
    let admin = unused_addr().await;
    let listen = unused_addr().await;
    let mut options = policy_options()?;
    options.insecure_ephemeral = false;
    options.listen_addr = Some(listen);
    options.http_addr = Some(unused_addr().await);
    let _config_layer = mount_config(&mut options, "normal")?;
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    wait_for_ready(&client, &format!("http://{admin}/readyz"), &mut node).await;
    let kubo_client = ww::ipfs::HttpClient::new(format!("http://{kubo}"));
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if kubo_client
            .find_peer(&pin)
            .await
            .is_ok_and(|addresses| !addresses.is_empty())
        {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "online Kubo routing/findpeer did not resolve Host {pin}\n{}",
            node.logs()
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let bob_home = tempfile::tempdir()?;
    ww::keys::save(
        &SigningKey::from_bytes(&[5; 32]),
        &bob_home.path().join(".ww/identity"),
    )?;
    write_host_profile(bob_home.path(), "routed", &format!("peer_id={pin}\n"))?;
    write_host_profile(
        bob_home.path(),
        "hinted",
        &format!(
            "peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{}\n",
            listen.port()
        ),
    )?;
    write_host_profile(
        bob_home.path(),
        "multi",
        &format!(
            "peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/1\naddress=/ip4/127.0.0.1/tcp/{}\n",
            listen.port()
        ),
    )?;
    let kubo_url = format!("http://{kubo}");
    let bare = pin.to_string();
    let (status, stdout, stderr) = command_output_env(
        bob_home.path(),
        &["auth", "check", "--host", &bare],
        Some(&kubo_url),
    )
    .await?;
    ensure!(
        status.success() && stdout.contains(&pin.to_string()),
        "bare PeerID env resolution: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    expect_ww(
        bob_home.path(),
        &["stat", "--host", &bare, "--ipfs-url", &kubo_url],
        Some("session lacks Stat"),
    )
    .await?;
    let stdout = expect_ww(
        bob_home.path(),
        &["auth", "check", "--host", "routed", "--ipfs-url", &kubo_url],
        None,
    )
    .await?;
    ensure!(
        stdout.contains(&pin.to_string()),
        "routed profile output: {stdout:?}"
    );
    expect_ww(
        bob_home.path(),
        &[
            "auth",
            "check",
            "--host",
            "routed",
            "--ipfs-url",
            "http://127.0.0.1:1",
        ],
        Some("cannot resolve Host PeerID"),
    )
    .await?;
    let stdout = expect_ww(
        bob_home.path(),
        &[
            "auth",
            "check",
            "--host",
            "hinted",
            "--ipfs-url",
            "http://127.0.0.1:1",
        ],
        None,
    )
    .await?;
    ensure!(
        stdout.contains(&pin.to_string()),
        "hinted profile output: {stdout:?}"
    );
    let stdout = expect_ww(
        bob_home.path(),
        &[
            "auth",
            "check",
            "--host",
            "multi",
            "--ipfs-url",
            "http://127.0.0.1:1",
        ],
        None,
    )
    .await?;
    ensure!(
        stdout.contains(&pin.to_string()),
        "multi-address profile output: {stdout:?}"
    );
    stop_node(node).await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes and Kubo"]
async fn rust_pid0_policy_live_replacement_cli_two_users() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let home = tempfile::tempdir()?;
    let host_key = SigningKey::from_bytes(&[3; 32]);
    ww::keys::save(&host_key, &home.path().join(".ww/identity"))?;
    let pin = ww::keys::to_libp2p(&host_key)?.public().to_peer_id();
    let admin = unused_addr().await;
    let listen = unused_addr().await;
    let old_root = publish_policy_layer(kubo, "pending-general").await?;
    let new_root = publish_policy_layer(kubo, "rotated-general").await?;
    let stem_key = libp2p::identity::Keypair::generate_ed25519();
    let (routing, records, server) =
        ipns_stem_endpoint(&stem_key, ipns_binding(&stem_key, &old_root.to_string(), 0)).await;
    let mut options = NodeOptions::installed(None);
    options.insecure_ephemeral = false;
    options.listen_addr = Some(listen);
    options.ipns_stem = Some((stem_key.public().to_peer_id().to_string(), routing));
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    if let Err(error) = wait_epoch(&client, admin, &mut node, 0).await {
        server.abort();
        return Err(error.context(node.logs()));
    }
    let address: libp2p::Multiaddr = format!("/ip4/127.0.0.1/tcp/{}", listen.port()).parse()?;
    let result = tokio::time::timeout(
        Duration::from_secs(180),
        tokio::task::LocalSet::new().run_until(exercise_live_replacement(
            home.path(),
            listen.port(),
            address,
            pin,
            admin,
            &client,
            &mut node,
            &stem_key,
            &records,
            &new_root,
        )),
    )
    .await;
    server.abort();
    let logs = node.logs();
    drop(node);
    match result {
        Ok(outcome) => outcome.context(logs)?,
        Err(_) => bail!("live policy replacement timed out\n{logs}"),
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn exercise_native_restricted(
    state: &Path,
    route: &str,
    manifest_digest: &str,
    image: &str,
    wall_millis: u64,
    port: u16,
    address: Multiaddr,
    pin: PeerId,
    admin: SocketAddr,
    client: &reqwest::Client,
    node: &mut RunningNode,
    stem_key: &libp2p::identity::Keypair,
    records: &watch::Sender<Vec<u8>>,
    new_root: &cid::Cid,
) -> Result<()> {
    let alice = tempfile::tempdir()?;
    let alice_second = tempfile::tempdir()?;
    let bob = tempfile::tempdir()?;
    let unknown = tempfile::tempdir()?;
    for (home, seed) in [(&alice, 3u8), (&alice_second, 4), (&bob, 5), (&unknown, 6)] {
        ww::keys::save(
            &SigningKey::from_bytes(&[seed; 32]),
            &home.path().join(".ww/identity"),
        )?;
        write_host_profile(
            home.path(),
            "office",
            &format!("peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{port}\n"),
        )?;
    }

    // Generation zero: Alice's two credentials receive the container grant,
    // Bob authenticates without execution authority, and key 6 is denied.
    for home in [&alice, &alice_second, &bob] {
        let auth = expect_ww(home.path(), &["auth", "check", "--host", "office"], None).await?;
        ensure!(
            auth.contains("Authenticated") && auth.contains(&pin.to_string()),
            "unexpected native policy authentication output: {auth:?}"
        );
    }
    expect_ww(
        unknown.path(),
        &["auth", "check", "--host", "office"],
        Some("authentication denied"),
    )
    .await?;
    expect_ww(
        bob.path(),
        &["stat", "--host", "office"],
        Some("session lacks Stat"),
    )
    .await?;

    let input = b"alice\n\x00\xff\n";
    let previous = receipt_set(state)?;
    let (status, stdout, stderr) = run_container_cli(
        alice.path(),
        &["run", "--host", "office", "--container", image],
        input,
    )
    .await?;
    let expected_stdout = [input.as_slice(), b"out\x00"].concat();
    ensure!(
        status.code() == Some(23) && stdout == expected_stdout && stderr == b"err\xff",
        "Alice native execution failed: status={status:?} stdout={stdout:?} stderr={stderr:?}"
    );
    let (receipt, events) = wait_receipt(state, &previous).await?;
    let alice_instance = check_native_receipt(
        state,
        &receipt,
        &events,
        manifest_digest,
        wall_millis,
        &user(1).to_bytes(),
    )?;

    let before_denial = receipt_set(state)?;
    let (status, stdout, stderr) = run_container_cli(
        bob.path(),
        &["run", "--host", "office", "--container", image],
        input,
    )
    .await?;
    ensure!(
        !status.success()
            && stdout.is_empty()
            && String::from_utf8_lossy(&stderr).contains("session lacks execution authority"),
        "Bob container execution was not denied: status={status:?} stdout={stdout:?} stderr={stderr:?}"
    );
    ensure!(
        receipt_set(state)? == before_denial,
        "denied Bob execution created a native receipt"
    );

    // Hold a live Alice grant and Bob session from generation zero across
    // the signed policy replacement.
    let mut alice_swarm = client_swarm(address.clone(), pin).await?;
    let mut alice_control = alice_swarm.behaviour().new_control();
    let _alice_driver =
        tokio::task::spawn_local(async move { while alice_swarm.next().await.is_some() {} });
    let alice_connection = terminal(&mut alice_control, pin).await?;
    let alice_session = login(&alice_connection.bootstrap, pin, 3)
        .await
        .map_err(|status| anyhow::anyhow!("raw Alice native login: {status:?}"))?;
    let old_executor = hold_native_grant(&alice_session, route, &manifest_cid(manifest_digest)?)
        .await
        .context("hold Alice native grant")?;
    let mut bob_swarm = client_swarm(address.clone(), pin).await?;
    let mut bob_control = bob_swarm.behaviour().new_control();
    let _bob_driver =
        tokio::task::spawn_local(async move { while bob_swarm.next().await.is_some() {} });
    let bob_connection = terminal(&mut bob_control, pin).await?;
    let bob_session = login(&bob_connection.bootstrap, pin, 5)
        .await
        .map_err(|status| anyhow::anyhow!("raw Bob native login: {status:?}"))?;
    bob_session.graft_request().send().promise.await?;

    records.send(ipns_binding(stem_key, &new_root.to_string(), 1))?;
    wait_epoch(client, admin, node, 1).await?;

    let error = old_executor
        .executable_cid_request()
        .send()
        .promise
        .await
        .err()
        .context("old native grant survived epoch retirement")?;
    ensure!(
        call_failure_code(&error) == Some(CallFailureCode::StaleEpoch)
            || error.kind == capnp::ErrorKind::Disconnected,
        "old native grant failure: {error}"
    );
    for session in [&alice_session, &bob_session] {
        let error = session
            .graft_request()
            .send()
            .promise
            .await
            .err()
            .context("old session survived epoch retirement")?;
        ensure!(
            call_failure_code(&error) == Some(CallFailureCode::StaleEpoch)
                || error.kind == capnp::ErrorKind::Disconnected,
            "old session failure: {error}"
        );
    }

    // Generation one removes key 3, leaves key 4 authenticated without
    // execution, and grants the exact container to Bob.
    expect_ww(
        alice.path(),
        &["auth", "check", "--host", "office"],
        Some("authentication denied"),
    )
    .await?;
    expect_ww(
        alice_second.path(),
        &["auth", "check", "--host", "office"],
        None,
    )
    .await?;
    let before_denial = receipt_set(state)?;
    let (status, stdout, stderr) = run_container_cli(
        alice_second.path(),
        &["run", "--host", "office", "--container", image],
        input,
    )
    .await?;
    ensure!(
        !status.success()
            && stdout.is_empty()
            && String::from_utf8_lossy(&stderr).contains("session lacks execution authority"),
        "post-rotation Alice execution was not denied: status={status:?} stdout={stdout:?} stderr={stderr:?}"
    );
    ensure!(
        receipt_set(state)? == before_denial,
        "denied Alice execution created a native receipt"
    );
    let bob_auth = expect_ww(bob.path(), &["auth", "check", "--host", "office"], None).await?;
    ensure!(
        bob_auth.contains("Authenticated") && bob_auth.contains(&pin.to_string()),
        "unexpected Bob generation-one authentication output: {bob_auth:?}"
    );
    let bob_input = b"bob\n\x00\xff\n";
    let previous = receipt_set(state)?;
    let (status, stdout, stderr) = run_container_cli(
        bob.path(),
        &["run", "--host", "office", "--container", image],
        bob_input,
    )
    .await?;
    let expected_stdout = [bob_input.as_slice(), b"out\x00"].concat();
    ensure!(
        status.code() == Some(23) && stdout == expected_stdout && stderr == b"err\xff",
        "Bob native execution failed: status={status:?} stdout={stdout:?} stderr={stderr:?}"
    );
    let (receipt, events) = wait_receipt(state, &previous).await?;
    let bob_instance = check_native_receipt(
        state,
        &receipt,
        &events,
        manifest_digest,
        wall_millis,
        &user(2).to_bytes(),
    )?;
    ensure!(
        alice_instance != bob_instance,
        "distinct principals received the same instance ID"
    );
    ensure!(
        node.try_wait().is_none(),
        "Host exited during native qualification\n{}",
        node.logs()
    );
    ensure!(
        receipt_set(state)?.len() == 2,
        "unexpected native receipt count"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std policy-cell-probes, Kubo and WW_TEST_NATIVE_PROFILE"]
async fn rust_pid0_native_restricted_two_principals() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let profile_path = PathBuf::from(
        std::env::var_os("WW_TEST_NATIVE_PROFILE")
            .context("WW_TEST_NATIVE_PROFILE must name a live native operator profile")?,
    );
    let profile: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile_path)?)?;
    let state = PathBuf::from(profile["state"].as_str().context("profile state")?);
    let route = profile["route"]
        .as_str()
        .context("profile route")?
        .to_owned();
    let manifest_digest = profile["manifest_digest"]
        .as_str()
        .context("profile manifest_digest")?
        .to_owned();
    let reference = profile["reference"].as_str().context("profile reference")?;
    let wall_millis = profile["limits"]["wall_millis"]
        .as_u64()
        .context("profile wall_millis")?;
    let image = format!(
        "{}@{}",
        reference
            .split_once('@')
            .map(|(name, _)| name)
            .unwrap_or(reference),
        manifest_digest
    );

    let home = tempfile::tempdir()?;
    let host_key = SigningKey::from_bytes(&[9; 32]);
    ww::keys::save(&host_key, &home.path().join(".ww/identity"))?;
    let pin = ww::keys::to_libp2p(&host_key)?.public().to_peer_id();
    let admin = unused_addr().await;
    let listen = unused_addr().await;
    let old_root = publish_policy_layer(kubo, "native").await?;
    let new_root = publish_policy_layer(kubo, "native-swapped").await?;
    let stem_key = libp2p::identity::Keypair::generate_ed25519();
    let (routing, records, server) =
        ipns_stem_endpoint(&stem_key, ipns_binding(&stem_key, &old_root.to_string(), 0)).await;
    let mut options = NodeOptions::installed(None);
    options.insecure_ephemeral = false;
    options.listen_addr = Some(listen);
    options.native_profile = Some(profile_path);
    options.ipns_stem = Some((stem_key.public().to_peer_id().to_string(), routing));
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    if let Err(error) = wait_epoch(&client, admin, &mut node, 0).await {
        server.abort();
        return Err(error.context(node.logs()));
    }
    let address: Multiaddr = format!("/ip4/127.0.0.1/tcp/{}", listen.port()).parse()?;
    let result = tokio::time::timeout(
        Duration::from_secs(180),
        tokio::task::LocalSet::new().run_until(exercise_native_restricted(
            &state,
            &route,
            &manifest_digest,
            &image,
            wall_millis,
            listen.port(),
            address,
            pin,
            admin,
            &client,
            &mut node,
            &stem_key,
            &records,
            &new_root,
        )),
    )
    .await;
    server.abort();
    let logs = node.logs();
    drop(node);
    match result {
        Ok(outcome) => outcome.context(logs)?,
        Err(_) => bail!("native restricted qualification timed out\n{logs}"),
    }
    Ok(())
}
