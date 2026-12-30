//! Personal owner policy on a pinned loopback Host, without a command grant.
use super::*;
use auth::SigningDomain;
use authority::auth_capnp::signer;
use libp2p::{swarm::DialError, StreamProtocol};
use libp2p_stream::OpenStreamError;
use std::cell::Cell;

const RETIRED_PROTOCOLS: [&str; 2] = ["/ww/0.1.0/terminal", "/ww/0.2.0/terminal"];

// Only negative probes need a domain other than the pinned user Terminal.
struct WrongDomainSigner {
    key: Cell<Option<libp2p::identity::Keypair>>,
    domain: SigningDomain,
}

impl signer::Server for WrongDomainSigner {
    async fn sign(
        self: capnp::capability::Rc<Self>,
        params: signer::SignParams,
        mut results: signer::SignResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let key = self
            .key
            .take()
            .ok_or_else(|| capnp::Error::failed("signer reused".into()))?;
        let payload = [
            params.get_nonce().to_be_bytes(),
            params.get_epoch_seq().to_be_bytes(),
        ]
        .concat();
        let envelope = libp2p::core::SignedEnvelope::new(
            &key,
            self.domain.as_str().into(),
            self.domain.payload_type().to_vec(),
            payload,
        )
        .map_err(|e| capnp::Error::failed(e.to_string()))?;
        results.get().set_sig(&envelope.into_protobuf_encoding());
        Ok(())
    }
}

enum Probe {
    Current,
    Execute,
    LegacyProtocol(&'static str),
    WrongDomain(SigningDomain),
}

async fn execute(runtime: authority::system_capnp::runtime::Client, pin: PeerId) -> Result<()> {
    let wasm = wat::parse_str(include_str!("../fixtures/counted-start-component.wat"))?;
    let mut load = runtime.load_request();
    load.get().init_executable().set_bytecode(&wasm);
    let executor = cell::executable::loaded_bytecode(&wasm, load.send().promise.await?.get()?)?;
    // The same authenticated grant can ask the Host to retrieve immutable content.
    // The source CID from Kubo and the canonical bytecode identity are distinct.
    let (kubo, _) = require_kubo().await;
    let source: cid::Cid = ww::ipfs::HttpClient::new(format!("http://{kubo}"))
        .add_bytes(&wasm)
        .await?
        .parse()?;
    let mut fetch = runtime.load_request();
    fetch.get().init_executable().set_cid(&source.to_bytes());
    let reply = fetch.send().promise.await?;
    let cell::executable::LoadOutcome::Loaded { bytecode_cid, .. } =
        cell::executable::Executable::Cid(source).read_outcome(reply.get()?)?
    else {
        bail!("expected the owner Runtime to load the selected component");
    };
    ensure!(bytecode_cid == cell::routing_key::derive(&wasm));

    let mut limits = executor.with_limits_request();
    limits
        .get()
        .init_limits()
        .init_wasm()
        .init_lifetime()
        .set_restrict_to(1_000_000);
    let restricted = limits.send().promise.await?.get()?.get_executor()?;
    let cid = restricted.executable_cid_request().send().promise.await?;
    ensure!(cid.get()?.get_cid()? == cell::routing_key::derive(&wasm).to_bytes());

    // Give the child peer metadata only. Keep the owner session in the client.
    let (_epoch, receiver) = watch::channel(authority::Epoch::zero());
    let mut spawn = restricted.spawn_request();
    spawn
        .get()
        .set_membrane(authority::membrane_client(receiver, pin.to_bytes()));
    let child = spawn.send().promise.await?;
    ensure!(rpc::CellInstanceId::from_spawn_result(child.get()?)?.is_some());
    let process = child.get()?.get_process()?;
    let exit = process.wait_request().send().promise.await?;
    ensure!(exit.get()?.get_exit_code() == 0);
    Ok(())
}

async fn probe(
    address: Multiaddr,
    pin: PeerId,
    credential: &SigningKey,
    kind: Probe,
    presentations: &mut usize,
) -> Result<LoginStatus> {
    let mut swarm = client_swarm(address, pin).await?;
    let key = ww::keys::to_libp2p(credential)?;
    ensure!(*swarm.local_peer_id() != key.public().to_peer_id());
    let mut control = swarm.behaviour().new_control();
    let login = async {
        let mut vat = if let Probe::LegacyProtocol(protocol) = kind {
            connect(
                control
                    .open_stream(pin, StreamProtocol::new(protocol))
                    .await?,
            )
        } else {
            terminal(&mut control, pin).await?
        };
        let mut request = vat.bootstrap.login_request();
        let run_child = matches!(kind, Probe::Execute);
        let signer = match kind {
            Probe::Current | Probe::Execute => authority::user_terminal_signer(&pin, key),
            Probe::LegacyProtocol(_) => bail!("Host accepted the retired protocol"),
            Probe::WrongDomain(domain) => capnp_rpc::new_client(WrongDomainSigner {
                key: Cell::new(Some(key)),
                domain,
            }),
        };
        request.get().set_signer(signer);
        // Count presentations, even if the remote Terminal never calls sign.
        *presentations += 1;
        let response = request.send().promise.await?;
        let result = response.get()?;
        let status = result.get_status()?;
        ensure!(result.has_session() == (status == LoginStatus::Granted));
        if status == LoginStatus::Granted {
            let graft = result.get_session()?.graft_request().send().promise.await?;
            let grant = graft.get()?;
            ensure!(grant.get_peer_id()? == pin.to_bytes());
            ensure!(!grant.has_identity() && grant.has_runtime());
            ensure!(grant.get_extras()?.is_empty());
            ensure!(grant.has_authority() && grant.has_stat());
            let network = grant.get_network()?;
            let stream = network.get_stream();
            let vat = network.get_vat();
            let http = network.get_http();
            ensure!(stream.has_listener() && stream.has_dialer());
            ensure!(vat.has_listener() && vat.has_dialer());
            ensure!(http.has_listener() && !http.has_dialer());
            let routing = grant.get_routing()?;
            ensure!(routing.has_finder() && routing.has_announcer());
            let snapshot = grant.get_stat()?.snapshot_request().send().promise.await?;
            ensure!(!snapshot.get()?.get_stat()?.get_listen_addrs()?.is_empty());
            if run_child {
                execute(grant.get_runtime()?, pin).await?;
            }
        }
        // Keep polling the swarm through disconnect, as the CLI does. Dropping
        // the swarm first can race the managed driver's transport flush.
        drop(response);
        drop(vat.bootstrap);
        vat.driver.shutdown_and_join().await??;
        Ok(status)
    };
    tokio::select! {
        result = login => result,
        _ = async { while swarm.next().await.is_some() {} } => bail!("client swarm stopped"),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Owner,
    BoundProof,
    Absent,
}

async fn exercise_owner(
    home: &Path,
    port: u16,
    case: Case,
    kubo_addr: std::net::SocketAddr,
) -> Result<()> {
    // Only the port varies in this isolated test. Neither discovery nor the
    // admin API supplies the pin. Changing the login key cannot change it.
    let address: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}").parse()?;
    let path = home.join(".ww/identity");
    let owner = ww::keys::load(path.to_str().context("identity path")?)?;
    let pin = ww::keys::to_libp2p(&owner)?.public().to_peer_id();
    let mut presentations = 0;
    if case == Case::BoundProof {
        for protocol in RETIRED_PROTOCOLS {
            let err = probe(
                address.clone(),
                pin,
                &owner,
                Probe::LegacyProtocol(protocol),
                &mut presentations,
            )
            .await
            .unwrap_err();
            ensure!(
                matches!(
                    err.downcast_ref::<OpenStreamError>(),
                    Some(OpenStreamError::UnsupportedProtocol(p)) if p.as_ref() == protocol
                ),
                "{err:#}"
            );
            ensure!(presentations == 0);
        }

        // Authenticate the same transport destination and present the real
        // owner's proof for a different Host, service or legacy context.
        let other = ww::keys::to_libp2p(&ww::keys::generate()?)?
            .public()
            .to_peer_id();
        let domains = [
            ("different Host", authority::user_terminal_domain(&other)),
            (
                "different service",
                SigningDomain::new(format!(
                    "ww-user-login/ww/0.3.0/other/peer/{}",
                    hex::encode(pin.to_bytes())
                )),
            ),
            (
                "previous protocol",
                SigningDomain::new(format!(
                    "ww-user-login/ww/0.2.0/terminal/peer/{}",
                    hex::encode(pin.to_bytes())
                )),
            ),
            ("legacy domain", SigningDomain::terminal_membrane()),
        ];
        for (description, domain) in domains {
            let status = probe(
                address.clone(),
                pin,
                &owner,
                Probe::WrongDomain(domain),
                &mut presentations,
            )
            .await?;
            ensure!(
                status == LoginStatus::InvalidProof,
                "{description}: {status:?}"
            );
        }
        ensure!(presentations == 4);
        // A fresh proof for the same Host must still work on a new connection.
        ensure!(
            probe(address, pin, &owner, Probe::Current, &mut presentations).await?
                == LoginStatus::Granted
        );
        return Ok(());
    }
    if case == Case::Absent {
        cli(
            home,
            port,
            &["auth", "check"],
            Some("user Terminal unavailable"),
        )
        .await?;
        for source in ["welcome", "./program.wasm"] {
            let (status, stdout, stderr) = run_cli(home, port, &[source]).await?;
            ensure!(
                !status.success()
                    && stdout.is_empty()
                    && stderr.contains("user Terminal unavailable"),
                "absent policy command {source}: {status} stdout={stdout:?} stderr={stderr:?}"
            );
        }
        let err = probe(address, pin, &owner, Probe::Current, &mut presentations)
            .await
            .unwrap_err();
        ensure!(
            matches!(
                err.downcast_ref::<OpenStreamError>(),
                Some(OpenStreamError::UnsupportedProtocol(_))
            ),
            "{err:#}"
        );
        ensure!(presentations == 0);
        return Ok(());
    }

    check_cli(home, port, pin).await?;
    let stdout = cli(home, port, &["stat"], None).await?;
    ensure!(
        stdout.contains(&pin.to_string())
            && stdout.contains("Connected peers")
            && stdout.contains(&address.to_string()),
        "unexpected Stat output: {stdout:?}"
    );
    let (status, stdout, stderr) = run_cli(home, port, &["welcome", "--flag", "two words"]).await?;
    ensure!(
        status.success() && stdout.is_empty() && stderr.is_empty(),
        "ww run welcome failed: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    let (status, stdout, stderr) = run_cli(home, port, &["missing"]).await?;
    ensure!(
        !status.success() && stdout.is_empty() && stderr.contains("not found"),
        "ww run missing command: {status} stdout={stdout:?} stderr={stderr:?}"
    );

    let component = wat::parse_str(include_str!("../fixtures/counted-start-component.wat"))?;
    let local = home.canonicalize()?.join("explicit.wasm");
    std::fs::write(&local, &component)?;
    let (status, stdout, stderr) = run_cli(
        home,
        port,
        &[local.to_str().context("local path")?, "--flag", "two words"],
    )
    .await?;
    ensure!(
        status.success() && stdout.is_empty() && stderr.is_empty(),
        "ww run local component failed: {status} stdout={stdout:?} stderr={stderr:?}"
    );
    let kubo = ww::ipfs::HttpClient::new(format!("http://{kubo_addr}"));
    let file_cid = kubo.add_bytes(&component).await?;
    let tree = tempfile::tempdir()?;
    std::fs::create_dir_all(tree.path().join("apps/demo"))?;
    std::fs::write(tree.path().join("main.wasm"), &component)?;
    std::fs::write(tree.path().join("apps/demo/main.wasm"), &component)?;
    let root_cid = kubo.add_dir(tree.path()).await?;
    for source in [
        format!("/ipfs/{file_cid}"),
        format!("/ipfs/{root_cid}"),
        format!("/ipfs/{root_cid}/apps/demo"),
    ] {
        let (status, stdout, stderr) =
            run_cli(home, port, &[source.as_str(), "--flag", "two words"]).await?;
        ensure!(
            status.success() && stdout.is_empty() && stderr.is_empty(),
            "ww run {source} failed: {status} stdout={stdout:?} stderr={stderr:?}"
        );
    }
    let missing = format!("/ipfs/{root_cid}/absent.wasm");
    let (status, stdout, stderr) = run_cli(home, port, &[missing.as_str()]).await?;
    ensure!(
        !status.success() && stdout.is_empty() && stderr.contains("is missing"),
        "ww run missing UnixFS path: {status} stdout={stdout:?} stderr={stderr:?}"
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let resolver_addr = listener.local_addr()?;
    let target = format!("/ipfs/{root_cid}");
    let app = axum::Router::new().route(
        "/api/v0/name/resolve",
        axum::routing::post(move || {
            let target = target.clone();
            async move { axum::Json(serde_json::json!({"Path": target})) }
        }),
    );
    let resolver = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let ipns_api = format!("http://{resolver_addr}");
    let (status, stdout, stderr) = run_cli_env(
        home,
        port,
        &["/ipns/example/apps/demo", "--flag", "two words"],
        Some(&ipns_api),
        None,
    )
    .await?;
    resolver.abort();
    ensure!(
        status.success() && stdout.is_empty() && stderr.is_empty(),
        "ww run IPNS directory failed: {status} stdout={stdout:?} stderr={stderr:?}"
    );

    let error_wat = include_str!("../fixtures/counted-start-component.wat").replace(
        "i32.const 0\n      call $task-return",
        "i32.const 1\n      call $task-return",
    );
    let error_component = wat::parse_str(&error_wat)?;
    let local_bin = home.canonicalize()?.join("bin");
    std::fs::create_dir_all(&local_bin)?;
    std::fs::write(local_bin.join("welcome.wasm"), &error_component)?;
    let empty_bin = home.canonicalize()?.join("empty-bin");
    std::fs::create_dir_all(&empty_bin)?;
    let missing_bin = home.canonicalize()?.join("missing-bin");
    let local_path = local_bin.to_str().context("local PATH")?;
    let empty_path = empty_bin.to_str().context("empty PATH")?;
    let missing_path = missing_bin.to_str().context("missing PATH")?;
    for path in ["", ":@host"] {
        let (status, stdout, stderr) = run_cli_env(
            home,
            port,
            &[local.to_str().context("local path")?, "--flag", "two words"],
            None,
            Some(path),
        )
        .await?;
        ensure!(
            status.success() && stdout.is_empty() && stderr.is_empty(),
            "explicit operand with WW_PATH={path:?}: {status} stdout={stdout:?} stderr={stderr:?}"
        );
    }

    let error_tree = tempfile::tempdir()?;
    std::fs::write(error_tree.path().join("welcome.wasm"), &error_component)?;
    let error_root = kubo.add_dir(error_tree.path()).await?;
    let error_ipfs = format!("/ipfs/{error_root}");

    // Unset WW_PATH implicitly uses @host. Explicit configurations preserve
    // order, advance only on verified absence and fail closed on invalid input.
    let cases = [
        (None, true, ""),
        (Some("@host"), true, ""),
        (Some(""), false, "disabled by empty WW_PATH"),
        (Some(local_path), false, ""),
        (Some(&format!("{local_path}:@host")), false, ""),
        (Some(&format!("@host:{local_path}")), true, ""),
        (Some(&format!("{empty_path}:@host")), true, ""),
        (
            Some(&format!("{missing_path}:@host")),
            false,
            "inspect WW_PATH entry",
        ),
        (Some(":@host"), false, "invalid WW_PATH"),
        (Some("@other"), false, "invalid WW_PATH"),
        (Some(&error_ipfs), false, ""),
        (Some(&error_root), false, ""),
        (Some(&format!("{error_ipfs}:@host")), false, ""),
        (Some(&format!("@host:{error_ipfs}")), true, ""),
    ];
    for (path, success, diagnostic) in cases {
        let (status, stdout, stderr) =
            run_cli_env(home, port, &["welcome", "--flag", "two words"], None, path).await?;
        ensure!(
            status.success() == success
                && stdout.is_empty()
                && (diagnostic.is_empty() || stderr.contains(diagnostic)),
            "WW_PATH={path:?}: {status} stdout={stdout:?} stderr={stderr:?}"
        );
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let resolver_addr = listener.local_addr()?;
    let target = format!("/ipfs/{error_root}");
    let app = axum::Router::new().route(
        "/api/v0/name/resolve",
        axum::routing::post(move || {
            let target = target.clone();
            async move { axum::Json(serde_json::json!({"Path": target})) }
        }),
    );
    let resolver = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let ipns_api = format!("http://{resolver_addr}");
    let (status, stdout, stderr) = run_cli_env(
        home,
        port,
        &["welcome"],
        Some(&ipns_api),
        Some("/ipns/example"),
    )
    .await?;
    resolver.abort();
    ensure!(
        !status.success() && stdout.is_empty(),
        "WW_PATH IPNS directory: {status} stdout={stdout:?} stderr={stderr:?}"
    );

    let unrelated = ww::keys::generate()?;
    let other_home = tempfile::tempdir()?;
    ww::keys::save(&unrelated, &other_home.path().join(".ww/identity"))?;
    cli(
        other_home.path(),
        port,
        &["auth", "check"],
        Some("Host identity mismatch"),
    )
    .await?;
    for source in ["welcome", "./program.wasm"] {
        let (status, stdout, stderr) = run_cli(other_home.path(), port, &[source]).await?;
        ensure!(
            !status.success() && stdout.is_empty() && stderr.contains("Host identity mismatch"),
            "unrelated command {source}: {status} stdout={stdout:?} stderr={stderr:?}"
        );
    }
    let wrong = ww::keys::to_libp2p(&unrelated)?.public().to_peer_id();
    let err = probe(
        address.clone(),
        wrong,
        &owner,
        Probe::Current,
        &mut presentations,
    )
    .await
    .unwrap_err();
    ensure!(
        matches!(err.downcast_ref::<DialError>(), Some(DialError::WrongPeerId { obtained, .. }) if *obtained == pin),
        "{err:#}"
    );
    ensure!(presentations == 0);
    ensure!(
        probe(
            address.clone(),
            pin,
            &owner,
            Probe::Execute,
            &mut presentations
        )
        .await?
            == LoginStatus::Granted
    );
    ensure!(presentations == 1);
    ensure!(
        probe(address, pin, &unrelated, Probe::Current, &mut presentations).await?
            == LoginStatus::Denied
    );
    ensure!(presentations == 2);
    Ok(())
}

async fn boot_owner(case: Case) -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let home = tempfile::tempdir()?;
    ww::keys::save(&ww::keys::generate()?, &home.path().join(".ww/identity"))?;
    let admin = unused_addr().await;
    let listen = unused_addr().await;
    let mut options = NodeOptions::installed(Some(unused_addr().await));
    options.insecure_ephemeral = false;
    options.listen_addr = Some(listen);
    if case != Case::Absent {
        let policy = Path::new("target/owner-policy.wasm")
            .canonicalize()
            .context("run make owner-policy")?;
        options
            .mounts
            .push(format!("{}:/boot/auth.wasm", policy.display()));
    }
    if case == Case::Owner {
        let welcome = home.path().canonicalize()?.join("welcome.wasm");
        std::fs::write(
            &welcome,
            wat::parse_str(include_str!("../fixtures/counted-start-component.wat"))?,
        )?;
        options
            .mounts
            .push(format!("{}:/bin/welcome.wasm", welcome.display()));
    }
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    wait_for_ready(&client, &format!("http://{admin}/readyz"), &mut node).await;
    tokio::time::timeout(
        EXIT_TIMEOUT,
        tokio::task::LocalSet::new().run_until(exercise_owner(
            home.path(),
            listen.port(),
            case,
            kubo,
        )),
    )
    .await
    .context("owner Terminal timeout")
    .and_then(|r| r)
    .with_context(|| node.logs())?;
    // A healthy generation no longer ends when stdin closes; stop the node
    // the same way the harness teardown does.
    stop_node(node).await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std owner-policy and Kubo"]
async fn rust_pid0_policy_owner_same_key() -> Result<()> {
    boot_owner(Case::Owner).await
}

#[tokio::test]
#[ignore = "requires make std and Kubo"]
async fn rust_pid0_policy_absent_disables_terminal() -> Result<()> {
    boot_owner(Case::Absent).await
}

#[tokio::test]
#[ignore = "requires make std owner-policy and Kubo"]
async fn rust_pid0_policy_requires_bound_proof() -> Result<()> {
    boot_owner(Case::BoundProof).await
}

/// One isolated Host with the owner policy mounted at `/boot/auth.wasm` and,
/// optionally, a whole-root whiteout overlay applied after every mount.
struct PolicyHost {
    home: tempfile::TempDir,
    node: RunningNode,
    listen: std::net::SocketAddr,
    admin: std::net::SocketAddr,
    owner: ed25519_dalek::SigningKey,
    pin: PeerId,
}

impl PolicyHost {
    fn address(&self) -> Multiaddr {
        format!("/ip4/127.0.0.1/tcp/{}", self.listen.port())
            .parse()
            .expect("loopback listener address")
    }

    async fn finish(self) -> Result<()> {
        // A healthy generation no longer ends when stdin closes; stop the
        // node the same way the harness teardown does.
        stop_node(self.node).await;
        Ok(())
    }
}

async fn policy_host(
    policy: &Path,
    overlay: Option<String>,
    kubo: std::net::SocketAddr,
    client: &reqwest::Client,
) -> Result<PolicyHost> {
    let home = tempfile::tempdir()?;
    let owner = ww::keys::generate()?;
    ww::keys::save(&owner, &home.path().join(".ww/identity"))?;
    let pin = ww::keys::to_libp2p(&owner)?.public().to_peer_id();
    let admin = unused_addr().await;
    let listen = unused_addr().await;
    let mut options = NodeOptions::installed(Some(unused_addr().await));
    options.insecure_ephemeral = false;
    options.listen_addr = Some(listen);
    options
        .mounts
        .push(format!("{}:/boot/auth.wasm", policy.display()));
    if let Some(overlay) = overlay {
        options.mounts.push(overlay);
    }
    let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
    wait_for_ready(client, &format!("http://{admin}/readyz"), &mut node).await;
    Ok(PolicyHost {
        home,
        node,
        listen,
        admin,
        owner,
        pin,
    })
}

/// Owner admission through the user Terminal. The swarm probe needs a
/// `LocalSet`; the CLI check runs the native client in its own process.
async fn assert_admission_enabled(host: &PolicyHost) -> Result<()> {
    check_cli(host.home.path(), host.listen.port(), host.pin).await?;
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut presentations = 0;
            ensure!(
                probe(
                    host.address(),
                    host.pin,
                    &host.owner,
                    Probe::Current,
                    &mut presentations
                )
                .await?
                    == LoginStatus::Granted,
                "owner admission must succeed"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await?;
    Ok(())
}

/// Masked admission must not expose the user Terminal and must not present a
/// credential. The swarm probe needs a `LocalSet`.
async fn assert_admission_disabled(host: &PolicyHost) -> Result<()> {
    cli(
        host.home.path(),
        host.listen.port(),
        &["auth", "check"],
        Some("user Terminal unavailable"),
    )
    .await?;
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut presentations = 0;
            let error = probe(
                host.address(),
                host.pin,
                &host.owner,
                Probe::Current,
                &mut presentations,
            )
            .await
            .unwrap_err();
            ensure!(
                matches!(
                    error.downcast_ref::<OpenStreamError>(),
                    Some(OpenStreamError::UnsupportedProtocol(_))
                ),
                "masked admission must not expose the Terminal: {error:#}"
            );
            ensure!(
                presentations == 0,
                "masked admission presented a credential"
            );
            Ok::<(), anyhow::Error>(())
        })
        .await?;
    Ok(())
}

/// A Composer whiteout that masks the bundled policy disables user admission
/// for the composed effective root without consulting any lower layer, and
/// withdrawing the overlay restores admission. The policy blocks stay
/// retrievable by CID: masking removes the entry, not the content.
#[tokio::test]
#[ignore = "requires make std owner-policy and Kubo"]
async fn rust_pid0_whiteout_masked_auth_disables_admission_and_withdrawal_restores_it() -> Result<()>
{
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let policy = Path::new("target/owner-policy.wasm")
        .canonicalize()
        .context("run make owner-policy")?;

    // Control: the mounted policy admits the owner through the user Terminal.
    let host = policy_host(&policy, None, kubo, &client).await?;
    assert_admission_enabled(&host).await?;
    let control_root = activated_root(&client, host.admin, 0).await;
    let auth_cid = immutable_path_cid(&client, kubo, &control_root, "boot/auth.wasm").await;
    host.finish().await?;

    // Masked: the same baseline and policy overlay remain mounted; a later
    // whole-root whiteout removes the composed /boot/auth.wasm entry.
    let (descriptor, bytes) = cell::image::encode_whiteout_layer(None, &["/boot/auth.wasm"])?;
    store_descriptor_block(&client, kubo, &descriptor, &bytes).await;
    let host = policy_host(&policy, Some(format!("/ipfs/{descriptor}")), kubo, &client).await?;
    assert_admission_disabled(&host).await?;
    let masked_root = activated_root(&client, host.admin, 0).await;
    ensure!(
        masked_root != control_root,
        "masking left the effective root unchanged"
    );
    ensure!(
        resolve_path_option(&client, kubo, &masked_root, "boot/kernel.wasm")
            .await
            .is_some(),
        "masking the policy removed the kernel"
    );
    ensure!(
        resolve_path_option(&client, kubo, &masked_root, "boot/auth.wasm")
            .await
            .is_none(),
        "the policy entry survived masking"
    );
    // Masking does not delete blocks or revoke access by CID.
    kubo_call(
        &client,
        kubo,
        "block/get",
        &[("arg", &auth_cid.to_string())],
    )
    .await;
    host.finish().await?;

    // Withdrawn: the identical control configuration restores admission.
    let host = policy_host(&policy, None, kubo, &client).await?;
    assert_admission_enabled(&host).await?;
    let restored_root = activated_root(&client, host.admin, 0).await;
    ensure!(
        resolve_path_option(&client, kubo, &restored_root, "boot/auth.wasm")
            .await
            .is_some(),
        "withdrawal did not restore the policy entry"
    );
    host.finish().await?;
    Ok(())
}
