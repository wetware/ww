//! Live Runtime.pull qualification across owner, pull roles, and prepared native profiles.
use super::*;
use authority::system_capnp::{byte_stream, executor, process, runtime};
use sha2::{Digest, Sha256};

const STORE_LOG: &str = "ww::launcher::content=debug,ww=info,atom=info,cache=info,cell=info,ipfs=info,membrane=info,rpc=info,stem=info,rpc::http_listener=trace";
const INDEX: &str = "application/vnd.oci.image.index.v1+json";
const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";
const TAR: &str = "application/vnd.oci.image.layer.v1.tar";
fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

fn digest_cid(digest: &str) -> String {
    let bytes = hex::decode(digest.strip_prefix("sha256:").expect("sha256 digest")).unwrap();
    let hash = cid::multihash::Multihash::wrap(0x12, &bytes).unwrap();
    cid::Cid::new_v1(0x55, hash).to_string()
}

fn store_logged(logs: &str) -> bool {
    logs.lines().any(|line| {
        line.contains("ww::launcher::content")
            && (line.contains(" identity=")
                || line.contains(" downloaded_bytes=")
                || line.contains(" manifest="))
    })
}

struct StemHost {
    home: tempfile::TempDir,
    node: RunningNode,
    records: watch::Sender<Vec<u8>>,
    admin: SocketAddr,
    listen: SocketAddr,
    pin: PeerId,
    stem_key: libp2p::identity::Keypair,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for StemHost {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl StemHost {
    async fn start(
        kubo: SocketAddr,
        client: &reqwest::Client,
        root: cid::Cid,
        native_profile: Option<PathBuf>,
        extra_env: Vec<(String, String)>,
    ) -> Result<Self> {
        let home = tempfile::tempdir()?;
        let host_key = SigningKey::from_bytes(&[9; 32]);
        ww::keys::save(&host_key, &home.path().join(".ww/identity"))?;
        let pin = ww::keys::to_libp2p(&host_key)?.public().to_peer_id();
        let admin = unused_addr().await;
        let listen = unused_addr().await;
        let stem_key = libp2p::identity::Keypair::generate_ed25519();
        let (routing, records, server) =
            ipns_stem_endpoint(&stem_key, ipns_binding(&stem_key, &root.to_string(), 0)).await;
        let mut options = NodeOptions::installed(None);
        options.insecure_ephemeral = false;
        options.listen_addr = Some(listen);
        options.native_profile = native_profile;
        options.ipns_stem = Some((stem_key.public().to_peer_id().to_string(), routing));
        options.extra_env = extra_env;
        options.rust_log = Some(STORE_LOG.to_owned());
        let mut node = RunningNode::spawn(home.path(), admin, kubo, &options);
        if let Err(error) = wait_epoch(client, admin, &mut node, 0).await {
            server.abort();
            return Err(error.context(node.logs()));
        }
        Ok(Self {
            home,
            node,
            records,
            admin,
            listen,
            pin,
            stem_key,
            server,
        })
    }

    fn port(&self) -> u16 {
        self.listen.port()
    }

    async fn advance(&mut self, client: &reqwest::Client, root: &cid::Cid) -> Result<()> {
        self.records
            .send(ipns_binding(&self.stem_key, &root.to_string(), 1))?;
        wait_epoch(client, self.admin, &mut self.node, 1).await
    }

    fn address(&self) -> Result<Multiaddr> {
        Ok(format!("/ip4/127.0.0.1/tcp/{}", self.port()).parse()?)
    }
}

fn client_home(seed: u8, pin: PeerId, port: u16) -> Result<tempfile::TempDir> {
    let home = tempfile::tempdir()?;
    ww::keys::save(
        &SigningKey::from_bytes(&[seed; 32]),
        &home.path().join(".ww/identity"),
    )?;
    write_host_profile(
        home.path(),
        "office",
        &format!("peer_id={pin}\naddress=/ip4/127.0.0.1/tcp/{port}\n"),
    )?;
    Ok(home)
}

async fn publish_owner_layer(kubo: SocketAddr) -> Result<cid::Cid> {
    let layer = tempfile::tempdir()?;
    for (destination, source) in [
        ("boot/kernel.wasm", "std/kernel/bin/main.wasm"),
        ("boot/auth.wasm", "target/owner-policy.wasm"),
        ("bin/status.wasm", "std/status/bin/status.wasm"),
    ] {
        let path = layer.path().join(destination);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::copy(source, path).with_context(|| format!("copy {source}"))?;
    }
    let root = ww::ipfs::HttpClient::new(format!("http://{kubo}"))
        .add_dir(layer.path())
        .await?;
    Ok(root.parse()?)
}

struct OciLayout {
    _source: tempfile::TempDir,
    cid: String,
    root_cid: String,
    manifest_digest: String,
}

async fn publish_oci_layout(kubo: SocketAddr) -> Result<OciLayout> {
    let layer = vec![0u8; 1024];
    let config = serde_json::json!({
        "architecture": "arm64",
        "os": "linux",
        "config": {"Cmd": ["/bin/sh"]},
        "rootfs": {"type": "layers", "diff_ids": [digest(&layer)]},
    })
    .to_string()
    .into_bytes();
    let manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": {
            "mediaType": CONFIG,
            "digest": digest(&config),
            "size": config.len()
        },
        "layers": [{
            "mediaType": TAR,
            "digest": digest(&layer),
            "size": layer.len()
        }]
    })
    .to_string()
    .into_bytes();
    let other_manifest = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": MANIFEST,
        "config": {
            "mediaType": CONFIG,
            "digest": digest(b"other platform config"),
            "size": 21
        },
        "layers": []
    })
    .to_string()
    .into_bytes();
    let index = serde_json::json!({
        "schemaVersion": 2,
        "mediaType": INDEX,
        "manifests": [{
            "mediaType": MANIFEST,
            "digest": digest(&other_manifest),
            "size": other_manifest.len(),
            "platform": {"os": "linux", "architecture": "amd64"}
        }, {
            "mediaType": MANIFEST,
            "digest": digest(&manifest),
            "size": manifest.len(),
            "platform": {"os": "linux", "architecture": "arm64"}
        }]
    })
    .to_string()
    .into_bytes();
    let root_cid = digest_cid(&digest(&index));
    let manifest_digest = digest(&manifest);
    let source = tempfile::tempdir()?;
    let blobs = source.path().join("blobs/sha256");
    std::fs::create_dir_all(&blobs)?;
    std::fs::write(
        source.path().join("oci-layout"),
        br#"{"imageLayoutVersion":"1.0.0"}"#,
    )?;
    std::fs::write(source.path().join("index.json"), &index)?;
    std::fs::write(blobs.join(&digest(&manifest)[7..]), &manifest)?;
    std::fs::write(blobs.join(&digest(&config)[7..]), &config)?;
    std::fs::write(blobs.join(&digest(&layer)[7..]), &layer)?;
    let cid = ww::ipfs::HttpClient::new(format!("http://{kubo}"))
        .add_dir(source.path())
        .await?;
    ensure!(
        root_cid != digest_cid(&manifest_digest),
        "test layout must distinguish root index from manifest"
    );
    Ok(OciLayout {
        _source: source,
        cid,
        root_cid,
        manifest_digest,
    })
}

async fn pull_cli(
    home: &Path,
    args: &[&str],
    ipfs_api: Option<&str>,
    layout: Option<&Path>,
) -> Result<(std::process::ExitStatus, String, String)> {
    let mut command = tokio::process::Command::new(ww_bin());
    command
        .arg("pull")
        .args(args)
        .env("HOME", home.canonicalize()?)
        .env("NO_COLOR", "1")
        .env_remove("IPFS_API")
        .env_remove("WW_OCI_LAYOUT")
        .env_remove("WW_DEFAULT_REGISTRY")
        .env_remove("WW_REGISTRY_ENDPOINT")
        .env_remove("WW_PATH")
        .env_remove("WW_FHS_ROOT")
        .env_remove("WW_IDENTITY")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if let Some(api) = ipfs_api {
        command.env("IPFS_API", api);
    }
    if let Some(layout) = layout {
        command.env("WW_OCI_LAYOUT", layout);
    }
    let output = tokio::time::timeout(EXIT_TIMEOUT, command.output())
        .await
        .context("ww pull timed out")??;
    Ok((
        output.status,
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

async fn expect_file_pull(home: &Path, operand: &str) -> Result<String> {
    let (status, stdout, stderr) =
        pull_cli(home, &["--host", "office", operand], None, None).await?;
    ensure!(
        status.success() && stdout.starts_with("Pulled: ") && stdout.contains("\nContent: "),
        "file pull failed: {status} {stdout:?} {stderr:?}"
    );
    Ok(stdout)
}

async fn expect_container_pull(
    home: &Path,
    operand: &str,
    root_cid: &str,
    manifest_digest: &str,
    reused: bool,
) -> Result<String> {
    let manifest_cid = digest_cid(manifest_digest);
    ensure!(
        root_cid != manifest_cid,
        "expected distinct root and manifest identities"
    );
    let (status, stdout, stderr) = pull_cli(
        home,
        &["--host", "office", "--container", operand],
        None,
        None,
    )
    .await?;
    ensure!(
        status.success()
            && stdout.contains(&format!("Root CID: {root_cid}"))
            && stdout.contains(&format!("Manifest CID: {manifest_cid}"))
            && stdout.contains(&format!("Manifest: {manifest_digest}"))
            && stdout.contains("Platform: linux/arm64")
            && stdout.contains("Downloaded: ")
            && !stdout.contains("Layout:"),
        "container pull failed: {status} {stdout:?} {stderr:?}"
    );
    if reused {
        ensure!(
            !stdout.contains("Reused: 0 bytes"),
            "cache reuse was not reported: {stdout}"
        );
    } else {
        ensure!(
            stdout.contains("Reused: 0 bytes"),
            "expected a cold acquisition: {stdout}"
        );
    }
    Ok(stdout)
}

async fn expect_pull_denied(home: &Path, args: &[&str], needle: &str) -> Result<()> {
    let (status, stdout, stderr) = pull_cli(home, args, None, None).await?;
    ensure!(
        !status.success() && stdout.is_empty() && stderr.contains(needle),
        "expected pull denial {needle:?}: status={status:?} stdout={stdout:?} stderr={stderr:?}"
    );
    Ok(())
}

fn check_layout(layout: &Path, manifest_digest: &str) -> Result<()> {
    let index = std::fs::read_to_string(layout.join("index.json"))?;
    ensure!(
        index.contains(manifest_digest.trim_start_matches("sha256:")),
        "layout did not publish selected manifest: {index}"
    );
    fn partial(path: &Path) -> Result<bool> {
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_name() == ".ww-oci-partial" {
                return Ok(true);
            }
            if entry.file_type()?.is_dir() && partial(&entry.path())? {
                return Ok(true);
            }
        }
        Ok(false)
    }
    ensure!(!partial(layout)?, "partial OCI object remained");
    Ok(())
}

async fn hold_runtime(session: &membrane::Client) -> Result<runtime::Client> {
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    ensure!(grant.has_runtime(), "session omitted Runtime");
    ensure!(
        !grant.get_extras()?.iter().any(|extra| {
            extra
                .get_name()
                .is_ok_and(|name| name.to_str().is_ok_and(|name| name == "command.executor"))
        }),
        "Runtime session also exposed command.executor"
    );
    Ok(grant.get_runtime()?)
}

async fn probe_runtime(runtime: &runtime::Client) -> capnp::Result<()> {
    let mut request = runtime.pull_request();
    {
        let source = request.get().init_source();
        let mut input = source.init_container();
        input.set_platform("linux/amd64");
        input.set_registry("unused");
    }
    request.send().promise.await?;
    Ok(())
}

fn retired_or_stale(error: &capnp::Error) -> bool {
    call_failure_code(error) == Some(CallFailureCode::StaleEpoch)
        || error.kind == capnp::ErrorKind::Disconnected
}

struct Retained {
    process: process::Client,
    // Retain the attached streams so the fixture remains blocked on stdin.
    _stdin: byte_stream::Client,
    _stdout: byte_stream::Client,
    _stderr: byte_stream::Client,
    instance: String,
}

async fn spawn_retained(executor: &executor::Client) -> Result<Retained> {
    let mut request = executor.spawn_request();
    request.get().set_pipe_stderr(true);
    let reply = request.send().promise.await?;
    let result = reply.get()?;
    let instance = hex::encode(result.get_instance_id()?.get_bytes()?);
    let process = result.get_process()?;
    let stdin = process
        .stdin_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let stdout = process
        .stdout_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let stderr = process
        .stderr_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stream()?;
    let mut ready = stdout.read_request();
    ready.get().set_max_bytes(1);
    ensure!(
        ready.send().promise.await?.get()?.get_data()? == b"R",
        "retained native Cell did not become ready"
    );
    Ok(Retained {
        process,
        _stdin: stdin,
        _stdout: stdout,
        _stderr: stderr,
        instance,
    })
}

fn check_terminated_receipt(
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
                "termination-request",
                "private-wait",
                "output-complete",
                "reaped",
                "released",
            ],
        "unexpected retired Process receipt order: {names:?}"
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
        "retired Process dispatch limits mismatch"
    );
    let admitted = detail("admitted")?.as_str().context("admitted instance")?;
    ensure!(
        admitted.starts_with("ww:cell:v1:"),
        "unexpected retired Process instance id: {admitted}"
    );
    ensure!(
        detail("termination-request")?.as_str() == Some(admitted),
        "termination target mismatch: {}",
        detail("termination-request")?
    );
    ensure!(
        detail("private-wait")?.as_i64() == Some(137),
        "retired Process wait mismatch: {}",
        detail("private-wait")?
    );
    ensure!(
        detail("output-complete")?.as_bool() == Some(true),
        "retired Process output incomplete"
    );
    check_native_cleanup(state, receipt)?;
    Ok(admitted.trim_start_matches("ww:cell:v1:").to_owned())
}

async fn stock_owner() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let root = publish_owner_layer(kubo).await?;
    let host_layout = tempfile::tempdir()?;
    let host = StemHost::start(
        kubo,
        &client,
        root,
        None,
        vec![(
            "WW_OCI_LAYOUT".to_owned(),
            host_layout.path().display().to_string(),
        )],
    )
    .await?;
    write_host_profile(
        host.home.path(),
        "office",
        &format!(
            "peer_id={}\naddress=/ip4/127.0.0.1/tcp/{}\n",
            host.pin,
            host.port()
        ),
    )?;
    let address = host.address()?;
    let mut swarm = client_swarm(address, host.pin).await?;
    let mut control = swarm.behaviour().new_control();
    let _driver = tokio::task::spawn_local(async move { while swarm.next().await.is_some() {} });
    let connection = terminal(&mut control, host.pin).await?;
    let session = login(&connection.bootstrap, host.pin, 9)
        .await
        .map_err(|status| anyhow::anyhow!("owner login: {status:?}"))?;
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    ensure!(grant.has_runtime(), "stock owner session omitted Runtime");
    let mut load = grant.get_runtime()?.load_request();
    {
        let input = load.get().init_executable();
        let mut path = input.init_unixfs();
        path.reborrow().set_root(&root.to_bytes());
        path.set_path("bin/status.wasm");
    }
    let response = load.send().promise.await?;
    let reply = response.get()?;
    let authority::system_capnp::load_outcome::Loaded(loaded) = reply.get_outcome()?.which()?
    else {
        bail!("expected stock owner Wasm load");
    };
    ensure!(
        !loaded.has_resolved_container()
            && loaded.has_source_file()
            && !loaded.get_executable_cid()?.is_empty(),
        "Wasm load emitted resolvedContainer or omitted identity/source"
    );

    let api = format!("http://{kubo}");
    let file_operand = format!("/ipfs/{root}/bin/status.wasm");
    let (status, local_file, stderr) =
        pull_cli(host.home.path(), &[&file_operand], Some(&api), None).await?;
    ensure!(
        status.success()
            && local_file.starts_with("Pulled: ")
            && local_file.contains("\nContent: "),
        "local file pull failed: {status} {local_file:?} {stderr:?}"
    );
    let remote_file = expect_file_pull(host.home.path(), &file_operand).await?;
    ensure!(
        remote_file == local_file,
        "remote file pull differed from local: {remote_file:?} {local_file:?}"
    );

    let fixture = publish_oci_layout(kubo).await?;
    let operand = format!("/ipfs/{}", fixture.cid);
    let local_layout = tempfile::tempdir()?;
    let (status, local_container, stderr) = pull_cli(
        host.home.path(),
        &["--container", &operand],
        Some(&api),
        Some(local_layout.path()),
    )
    .await?;
    ensure!(
        status.success()
            && local_container.contains(&format!("Root CID: {}", fixture.root_cid))
            && local_container.contains(&format!(
                "Manifest CID: {}",
                digest_cid(&fixture.manifest_digest)
            ))
            && local_container.contains(&format!("Manifest: {}", fixture.manifest_digest))
            && local_container.contains("Platform: linux/arm64")
            && local_container.contains("Layout: ")
            && local_container.contains("Downloaded: "),
        "local container pull failed: {status} {local_container:?} {stderr:?}"
    );
    check_layout(local_layout.path(), &fixture.manifest_digest)?;
    let remote_container = expect_container_pull(
        host.home.path(),
        &operand,
        &fixture.root_cid,
        &fixture.manifest_digest,
        false,
    )
    .await?;
    ensure!(
        store_logged(&host.node.logs()),
        "owner Runtime.pull was not traced\n{}",
        host.node.logs()
    );
    println!("profile=stock {remote_container}");
    check_layout(host_layout.path(), &fixture.manifest_digest)?;

    let component = wat::parse_str(include_str!("../../fixtures/counted-start-component.wat"))?;
    let local = host.home.path().canonicalize()?.join("explicit.wasm");
    std::fs::write(&local, component)?;
    let local = local.to_str().context("local path")?;
    let (status, stdout, stderr) =
        command_output(host.home.path(), &["run", "--host", "office", local]).await?;
    ensure!(
        status.success() && stdout.is_empty() && stderr.is_empty(),
        "owner Runtime execution failed: {status} {stdout:?} {stderr:?}"
    );
    Ok(())
}

async fn pull_roles() -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let old_root = publish_policy_layer(kubo, "pull").await?;
    let new_root = publish_policy_layer(kubo, "pull-swapped").await?;
    let layout = tempfile::tempdir()?;
    let mut host = StemHost::start(
        kubo,
        &client,
        old_root,
        None,
        vec![(
            "WW_OCI_LAYOUT".to_owned(),
            layout.path().display().to_string(),
        )],
    )
    .await?;
    let port = host.port();
    let pin = host.pin;
    let alice = client_home(3, pin, port)?;
    let alice_second = client_home(4, pin, port)?;
    let bob = client_home(5, pin, port)?;
    let unknown = client_home(6, pin, port)?;
    for home in [&alice, &bob] {
        let auth = expect_ww(home.path(), &["auth", "check", "--host", "office"], None).await?;
        ensure!(
            auth.contains("Authenticated"),
            "unexpected auth output: {auth:?}"
        );
    }
    expect_ww(
        unknown.path(),
        &["auth", "check", "--host", "office"],
        Some("authentication denied"),
    )
    .await?;

    let address = host.address()?;
    let mut raw = client_swarm(address, pin).await?;
    let mut raw_control = raw.behaviour().new_control();
    let _raw_driver = tokio::task::spawn_local(async move { while raw.next().await.is_some() {} });
    let raw_connection = terminal(&mut raw_control, pin).await?;
    let raw_session = login(&raw_connection.bootstrap, pin, 3)
        .await
        .map_err(|status| anyhow::anyhow!("raw pull login: {status:?}"))?;
    let alice_runtime = hold_runtime(&raw_session).await?;

    let api = format!("http://{kubo}");
    let file_operand = format!("/ipfs/{old_root}/bin/status.wasm");
    let (status, local_file, stderr) =
        pull_cli(alice.path(), &[&file_operand], Some(&api), None).await?;
    ensure!(
        status.success()
            && local_file.starts_with("Pulled: ")
            && local_file.contains("\nContent: "),
        "local file pull failed: {status} {local_file:?} {stderr:?}"
    );
    let remote_file = expect_file_pull(alice.path(), &file_operand).await?;
    ensure!(
        remote_file == local_file,
        "remote file pull differed from local: {remote_file:?} {local_file:?}"
    );

    let fixture = publish_oci_layout(kubo).await?;
    let operand = format!("/ipfs/{}", fixture.cid);
    let image = format!("docker.io/library/test@{}", fixture.manifest_digest);
    let first = expect_container_pull(
        alice.path(),
        &operand,
        &fixture.root_cid,
        &fixture.manifest_digest,
        false,
    )
    .await?;
    ensure!(
        store_logged(&host.node.logs()),
        "Alice Runtime.pull was not traced\n{}",
        host.node.logs()
    );
    println!("profile=pull {first}");
    check_layout(layout.path(), &fixture.manifest_digest)?;
    expect_pull_denied(
        bob.path(),
        &["--host", "office", "--container", &operand],
        "acquisition denied: authenticated session lacks Runtime",
    )
    .await?;
    expect_pull_denied(
        bob.path(),
        &["--host", "office", &file_operand],
        "acquisition denied: authenticated session lacks Runtime",
    )
    .await?;
    let (status, stdout, stderr) = run_container_cli(
        alice.path(),
        &["run", "--host", "office", "--container", &image],
        b"",
    )
    .await?;
    ensure!(
        !status.success() && stdout.is_empty() && !stderr.is_empty(),
        "pull Runtime gained execution authority: {status} {stdout:?} {stderr:?}"
    );

    host.advance(&client, &new_root).await?;
    let error = probe_runtime(&alice_runtime)
        .await
        .expect_err("old Runtime.pull grant survived epoch");
    ensure!(retired_or_stale(&error), "old Runtime failure: {error}");
    let error = raw_session
        .graft_request()
        .send()
        .promise
        .await
        .err()
        .context("old pull session survived epoch")?;
    ensure!(retired_or_stale(&error), "old session failure: {error}");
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
    expect_ww(bob.path(), &["auth", "check", "--host", "office"], None).await?;
    expect_pull_denied(
        alice_second.path(),
        &["--host", "office", "--container", &operand],
        "acquisition denied: authenticated session lacks Runtime",
    )
    .await?;
    expect_pull_denied(
        alice_second.path(),
        &["--host", "office", &file_operand],
        "acquisition denied: authenticated session lacks Runtime",
    )
    .await?;
    let (status, stdout, stderr) = run_container_cli(
        alice_second.path(),
        &["run", "--host", "office", "--container", &image],
        b"",
    )
    .await?;
    ensure!(
        !status.success() && stdout.is_empty() && !stderr.is_empty(),
        "rotated pull-only session gained execution authority: {status} {stdout:?} {stderr:?}"
    );
    let second = expect_container_pull(
        bob.path(),
        &operand,
        &fixture.root_cid,
        &fixture.manifest_digest,
        true,
    )
    .await?;
    let bob_file = expect_file_pull(bob.path(), &file_operand).await?;
    ensure!(
        bob_file == local_file,
        "rotated file pull differed from local: {bob_file:?} {local_file:?}"
    );
    ensure!(
        store_logged(&host.node.logs()),
        "Bob Runtime.pull was not traced\n{}",
        host.node.logs()
    );
    println!("profile=pull-swapped {second}");
    check_layout(layout.path(), &fixture.manifest_digest)?;
    ensure!(
        host.node.try_wait().is_none(),
        "Host exited during Runtime.pull qualification\n{}",
        host.node.logs()
    );
    Ok(())
}

async fn native_pull_profile(env_name: &str, expected_route: &str) -> Result<()> {
    let _guard = e2e_lock().await;
    let (kubo, client) = require_kubo().await;
    let profile_path =
        PathBuf::from(std::env::var_os(env_name).with_context(|| format!("set {env_name}"))?);
    let profile: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile_path)?)?;
    let state = PathBuf::from(profile["state"].as_str().context("profile state")?);
    let route = profile["route"].as_str().context("profile route")?;
    ensure!(route == expected_route, "profile route mismatch: {route}");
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
    let manifest = manifest_cid(&manifest_digest)?;
    let old_root = publish_policy_layer(kubo, "native-pull").await?;
    let new_root = publish_policy_layer(kubo, "native-swapped-pull").await?;
    let layout = tempfile::tempdir()?;
    let mut host = StemHost::start(
        kubo,
        &client,
        old_root,
        Some(profile_path),
        vec![(
            "WW_OCI_LAYOUT".to_owned(),
            layout.path().display().to_string(),
        )],
    )
    .await?;
    let port = host.port();
    let pin = host.pin;
    let alice = client_home(3, pin, port)?;
    let alice_second = client_home(4, pin, port)?;
    let bob = client_home(5, pin, port)?;
    let unknown = client_home(6, pin, port)?;
    for home in [&alice, &alice_second, &bob] {
        let auth = expect_ww(home.path(), &["auth", "check", "--host", "office"], None).await?;
        ensure!(
            auth.contains("Authenticated"),
            "unexpected auth output: {auth:?}"
        );
    }
    expect_ww(
        unknown.path(),
        &["auth", "check", "--host", "office"],
        Some("authentication denied"),
    )
    .await?;

    let address = host.address()?;
    let mut alice_swarm = client_swarm(address.clone(), pin).await?;
    let mut alice_control = alice_swarm.behaviour().new_control();
    let _alice_driver =
        tokio::task::spawn_local(async move { while alice_swarm.next().await.is_some() {} });
    let alice_connection = terminal(&mut alice_control, pin).await?;
    let alice_session = login(&alice_connection.bootstrap, pin, 3)
        .await
        .map_err(|status| anyhow::anyhow!("raw Alice native login: {status:?}"))?;
    let executor = hold_native_grant(&alice_session, route, &manifest).await?;
    let previous = receipt_set(&state)?;
    let retained = spawn_retained(&executor).await?;
    let alice_instance = retained.instance.clone();

    let mut bob_swarm = client_swarm(address, pin).await?;
    let mut bob_control = bob_swarm.behaviour().new_control();
    let _bob_driver =
        tokio::task::spawn_local(async move { while bob_swarm.next().await.is_some() {} });
    let bob_connection = terminal(&mut bob_control, pin).await?;
    let bob_session = login(&bob_connection.bootstrap, pin, 5)
        .await
        .map_err(|status| anyhow::anyhow!("raw Bob pull login: {status:?}"))?;
    let bob_runtime = hold_runtime(&bob_session).await?;

    let fixture = publish_oci_layout(kubo).await?;
    let operand = format!("/ipfs/{}", fixture.cid);
    let bob_pull = expect_container_pull(
        bob.path(),
        &operand,
        &fixture.root_cid,
        &fixture.manifest_digest,
        false,
    )
    .await?;
    ensure!(
        store_logged(&host.node.logs()),
        "Bob Runtime.pull was not traced\n{}",
        host.node.logs()
    );
    println!("profile={expected_route}+pull gen0-bob {bob_pull}");
    check_layout(layout.path(), &fixture.manifest_digest)?;
    match route {
        "runtime" => {
            expect_pull_denied(
                alice.path(),
                &["--host", "office", "--container", &operand],
                "container acquisition denied",
            )
            .await?;
        }
        "direct" => {
            expect_pull_denied(
                alice.path(),
                &["--host", "office", "--container", &operand],
                "acquisition denied: authenticated session lacks Runtime",
            )
            .await?;
        }
        _ => bail!("unexpected native route {route}"),
    }
    if route == "direct" {
        let (status, stdout, stderr) = run_container_cli(
            bob.path(),
            &["run", "--host", "office", "--container", &image],
            b"release\n",
        )
        .await?;
        ensure!(
            !status.success() && stdout.is_empty() && !stderr.is_empty(),
            "direct pull Runtime gained execution authority: {status} {stdout:?} {stderr:?}"
        );
    }

    host.advance(&client, &new_root).await?;
    let error = executor
        .executable_cid_request()
        .send()
        .promise
        .await
        .err()
        .context("old native grant survived epoch")?;
    ensure!(
        retired_or_stale(&error),
        "old native grant failure: {error}"
    );
    let error = alice_session
        .graft_request()
        .send()
        .promise
        .await
        .err()
        .context("old Alice session survived epoch")?;
    ensure!(
        retired_or_stale(&error),
        "old Alice session failure: {error}"
    );
    let error = probe_runtime(&bob_runtime)
        .await
        .expect_err("old Bob Runtime.pull grant survived epoch");
    ensure!(retired_or_stale(&error), "old Bob Runtime failure: {error}");
    let error = bob_session
        .graft_request()
        .send()
        .promise
        .await
        .err()
        .context("old Bob session survived epoch")?;
    ensure!(retired_or_stale(&error), "old Bob session failure: {error}");
    let waited = tokio::time::timeout(EXIT_TIMEOUT, retained.process.wait_request().send().promise)
        .await
        .context("retained Process wait timed out after epoch")?;
    match waited {
        Ok(reply) => ensure!(
            reply.get()?.get_exit_code() == 137,
            "retained Process exited without transport retirement: {}",
            reply.get()?.get_exit_code()
        ),
        Err(error) => ensure!(
            retired_or_stale(&error),
            "unexpected retained Process wait failure: {error}"
        ),
    }
    let (alice_receipt, alice_events) = wait_receipt(&state, &previous).await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let alice_finished = check_terminated_receipt(
        &state,
        &alice_receipt,
        &alice_events,
        &manifest_digest,
        wall_millis,
        &user(1).to_bytes(),
    )?;
    ensure!(
        alice_finished == alice_instance,
        "retained Process identity mismatch: {alice_finished} {alice_instance}"
    );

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
    expect_ww(bob.path(), &["auth", "check", "--host", "office"], None).await?;
    let alice_pull = expect_container_pull(
        alice_second.path(),
        &operand,
        &fixture.root_cid,
        &fixture.manifest_digest,
        true,
    )
    .await?;
    ensure!(
        store_logged(&host.node.logs()),
        "Alice rotated Runtime.pull was not traced\n{}",
        host.node.logs()
    );
    println!("profile={expected_route}+pull gen1-alice {alice_pull}");
    if route == "direct" {
        let (status, stdout, stderr) = run_container_cli(
            alice_second.path(),
            &["run", "--host", "office", "--container", &image],
            b"release\n",
        )
        .await?;
        ensure!(
            !status.success() && stdout.is_empty() && !stderr.is_empty(),
            "rotated direct pull Runtime gained execution authority: {status} {stdout:?} {stderr:?}"
        );
    }
    match route {
        "runtime" => {
            expect_pull_denied(
                bob.path(),
                &["--host", "office", "--container", &operand],
                "container acquisition denied",
            )
            .await?;
        }
        "direct" => {
            expect_pull_denied(
                bob.path(),
                &["--host", "office", "--container", &operand],
                "acquisition denied: authenticated session lacks Runtime",
            )
            .await?;
        }
        _ => bail!("unexpected native route {route}"),
    }
    let previous_bob = receipt_set(&state)?;
    let (status, stdout, stderr) = run_container_cli(
        bob.path(),
        &["run", "--host", "office", "--container", &image],
        b"release\n",
    )
    .await?;
    ensure!(
        status.code() == Some(23) && stdout == b"Rout\x00" && stderr == b"err\xff",
        "Bob native execution failed: {status} {stdout:?} {stderr:?}"
    );
    let (bob_receipt, bob_events) = wait_receipt(&state, &previous_bob).await?;
    let bob_instance = check_native_receipt(
        &state,
        &bob_receipt,
        &bob_events,
        &manifest_digest,
        wall_millis,
        &user(2).to_bytes(),
    )?;
    ensure!(
        alice_finished != bob_instance,
        "distinct executions received the same instance ID: {alice_finished} {bob_instance}"
    );
    ensure!(
        host.node.try_wait().is_none(),
        "Host exited during Runtime.pull native qualification\n{}",
        host.node.logs()
    );
    ensure!(
        receipt_set(&state)?.len() == 2,
        "unexpected native receipt count"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires make std owner-policy policy-cell-probes, Kubo and native-pull"]
async fn rust_pid0_runtime_pull_stock_owner() -> Result<()> {
    tokio::task::LocalSet::new().run_until(stock_owner()).await
}

#[tokio::test]
#[ignore = "requires make std owner-policy policy-cell-probes, Kubo and native-pull"]
async fn rust_pid0_runtime_pull_roles() -> Result<()> {
    tokio::task::LocalSet::new().run_until(pull_roles()).await
}

#[tokio::test]
#[ignore = "requires make std owner-policy policy-cell-probes, Kubo, native profile and native-pull"]
async fn rust_pid0_runtime_pull_runtime_plus_pull() -> Result<()> {
    tokio::task::LocalSet::new()
        .run_until(native_pull_profile(
            "WW_TEST_NATIVE_PROFILE_RUNTIME",
            "runtime",
        ))
        .await
}

#[tokio::test]
#[ignore = "requires make std owner-policy policy-cell-probes, Kubo, native profile and native-pull"]
async fn rust_pid0_runtime_pull_direct_plus_pull() -> Result<()> {
    tokio::task::LocalSet::new()
        .run_until(native_pull_profile(
            "WW_TEST_NATIVE_PROFILE_DIRECT",
            "direct",
        ))
        .await
}
