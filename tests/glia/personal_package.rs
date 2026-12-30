//! Opt-in owner policy on a fresh managed installation, never an ambient HOME.
use super::*;
use authority::auth_capnp::{terminal, LoginStatus};
use futures::StreamExt;
use libp2p::PeerId;
use std::{io::Write, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

#[path = "../../src/cli/client_transport.rs"]
mod client_transport;

#[path = "installed_shell.rs"]
mod installed_shell;

const BOOT_TIMEOUT: Duration = Duration::from_secs(90);
const UPDATE: &[&str] = &["image", "upgrade"];

fn installed_cli(home: &Path) -> Command {
    let mut command = Command::new(home.join(".ww/bin/ww"));
    command
        .env_clear()
        .env("HOME", home)
        .current_dir(home)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
}

struct Running {
    installation: std::path::PathBuf,
    child: tokio::process::Child,
    admin: String,
    port: u16,
    pin: PeerId,
    root: cid::Cid,
}

impl Running {
    async fn boot(home: &Path, kubo: &Kubo, overlay: Option<&Path>) -> Result<Self> {
        let addr = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        let admin = format!("http://{addr}");
        let mut child = installed_cli(home)
            .env("IPFS_API", &kubo.url)
            .args([
                "boot",
                "--listen",
                "/ip4/127.0.0.1/tcp/0",
                "--with-http-admin",
            ])
            .arg(addr.to_string())
            .args(overlay)
            .spawn()?;
        let http = reqwest::Client::builder().no_proxy().build()?;
        timeout(BOOT_TIMEOUT, async {
            loop {
                ensure!(child.try_wait()?.is_none(), "Host exited before readiness");
                if http
                    .get(format!("{admin}/readyz"))
                    .send()
                    .await
                    .is_ok_and(|r| r.status().is_success())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            // Admin supplies a port, never the trusted peer identity.
            let addresses = http
                .get(format!("{admin}/host/addrs"))
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let port = addresses
                .lines()
                .find_map(|s| s.strip_prefix("/ip4/127.0.0.1/tcp/"))
                .context("missing loopback address")?
                .parse()?;
            let owner = ww::keys::load(
                home.join(".ww/identity")
                    .to_str()
                    .context("identity path")?,
            )?;
            let pin = ww::keys::to_libp2p(&owner)?.public().to_peer_id();
            let root = running_root(&admin).await?;
            Ok(Self {
                installation: home.to_owned(),
                child,
                admin,
                port,
                pin,
                root,
            })
        })
        .await
        .context("Host readiness")?
    }

    async fn check(&self, home: &Path, args: &[&str], refusal: Option<&str>) -> Result<()> {
        let output = timeout(
            client_transport::SETUP_TIMEOUT,
            installed_cli(&self.installation)
                .env("HOME", home)
                .current_dir(home)
                .args(args)
                .arg("--port")
                .arg(self.port.to_string())
                .output(),
        )
        .await??;
        let stdout = String::from_utf8(output.stdout)?;
        let stderr = String::from_utf8(output.stderr)?;
        if let Some(message) = refusal {
            ensure!(
                !output.status.success() && stdout.is_empty() && stderr.contains(message),
                "expected {message:?} from {args:?}, got {stdout:?} {stderr:?}"
            );
        } else {
            ensure!(
                output.status.success() && stdout.contains(&self.pin.to_string()),
                "owner {args:?} failed: {stdout:?} {stderr:?}"
            );
            if args == ["stat"] {
                ensure!(
                    stdout.contains("Connected peers")
                        && stdout.contains(&format!("/ip4/127.0.0.1/tcp/{}", self.port))
                );
            }
        }
        Ok(())
    }

    // The CLI uses the same key for pinning and login. Keep the actual pin
    // fixed here so a transport mismatch cannot count as policy denial.
    async fn login(&self, key: &SigningKey, expected: LoginStatus) -> Result<()> {
        self.inspect(key, expected, None).await
    }

    async fn inspect(
        &self,
        key: &SigningKey,
        expected: LoginStatus,
        expected_grants: Option<(bool, &[&str])>,
    ) -> Result<()> {
        type Terminal = terminal::Client<ww::system_capnp::membrane::Owned>;
        let address = format!("/ip4/127.0.0.1/tcp/{}", self.port).parse()?;
        let mut swarm = client_transport::dial(address, self.pin).await?;
        let mut control = swarm.behaviour().new_control();
        let login = async {
            let stream = rpc::user_terminal::open(&mut control, self.pin).await?;
            let vat = rpc::vat_dial::connect::<_, Terminal>(stream);
            let mut request = vat.bootstrap.login_request();
            request.get().set_signer(authority::user_terminal_signer(
                &self.pin,
                ww::keys::to_libp2p(key)?,
            ));
            let response = request.send().promise.await?;
            let result = response.get()?;
            assert_eq!(result.get_status()?, expected);
            assert_eq!(result.has_session(), expected == LoginStatus::Granted);
            if let Some((owner, exports)) = expected_grants {
                let session = result.get_session()?;
                let reply = session.graft_request().send().promise.await?;
                let grant = reply.get()?;
                let mut names = grant
                    .get_extras()?
                    .iter()
                    .map(|e| Ok(e.get_name()?.to_str()?.to_owned()))
                    .collect::<Result<Vec<_>>>()?;
                names.sort();
                assert_eq!(names, exports);
                assert_eq!(grant.has_runtime(), owner);
                assert_eq!(grant.has_authority(), owner);
                assert!(!grant.has_identity());
                assert_eq!(grant.get_network()?.get_stream().has_dialer(), owner);
                assert_eq!(grant.get_routing()?.has_finder(), owner);
                assert_eq!(!authority::command_path(grant)?.is_empty(), owner);
            }
            Ok(())
        };
        tokio::select! {
            result = login => result,
            _ = async { while swarm.next().await.is_some() {} } => anyhow::bail!("client swarm stopped"),
        }
    }

    async fn verify(
        &self,
        kubo: &Kubo,
        generation: &Generation,
        replacement: Option<&[u8]>,
    ) -> Result<()> {
        ensure!(running_root(&self.admin).await? == self.root);
        let client = ipfs::HttpClient::new(kubo.url.clone());
        let mut policy = false;
        for artifact in generation.descriptor.deployment.artifacts() {
            let path = artifact
                .path
                .strip_prefix("fhs/")
                .context("signed FHS path")?;
            let bytes = cell::image::read_verified_path(&client, self.root, path).await?;
            if path == POLICY.0 {
                policy = true;
                if let Some(selected) = replacement {
                    ensure!(bytes == selected && artifact.verify(&bytes).is_err());
                    continue;
                }
            }
            artifact.verify(&bytes)?;
        }
        let source = ipfs::BootClient::one_attempt(client, client_transport::SETUP_TIMEOUT);
        let (_cancel, mut cancelled) = tokio::sync::watch::channel(false);
        let kernel = cell::image::select_kernel_file(self.root, &source, &mut cancelled).await?;
        ensure!(kernel.auth_required() == policy);
        println!(
            "descriptor={} baseline={} effective={} epoch=0 policy={} override={}",
            generation.descriptor.cid()?,
            generation.descriptor.deployment.root,
            self.root,
            policy,
            replacement.is_some()
        );
        Ok(())
    }
}

async fn running_root(admin: &str) -> Result<cid::Cid> {
    let version: Value = reqwest::Client::builder()
        .no_proxy()
        .timeout(client_transport::SETUP_TIMEOUT)
        .build()?
        .get(format!("{admin}/version"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    ensure!(version["git_sha"] == env!("WW_BUILD_GIT_SHA") && version["kernel_epoch_seq"] == 0);
    Ok(version["kernel_effective_root"]
        .as_str()
        .context("effective root")?
        .parse()?)
}

async fn install(
    generation: &Generation,
    host: &Path,
    home: &Path,
    trust: &[u8],
    kubo: &Kubo,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    // Keep both disposable trust paths private even under a group-writable umask.
    fs::set_permissions(home, fs::Permissions::from_mode(0o700))?;
    let trust_path = home.join("release-keys");
    fs::write(&trust_path, trust)?;
    fs::set_permissions(trust_path, fs::Permissions::from_mode(0o600))?;
    let result = generation
        .command(home, host, &kubo.url, &["install"])
        .await?;
    ensure!(result["release"] == generation.root.to_string());
    let keys = home.join(".ww/release-keys");
    fs::File::create_new(&keys)?.write_all(trust)?;
    fs::set_permissions(keys, fs::Permissions::from_mode(0o600))?;
    generation.installed(home, host)
}

// The existing policy fixture selects the fourth public key in rotated mode.
// Only public configuration goes into this explicit operator layer.
async fn fresh_owner(home: &Path, kubo: &Kubo, personal: &Generation) -> Result<()> {
    let mut running = Running::boot(home, kubo, None).await?;
    running.verify(kubo, personal, None).await?;
    running.check(home, &["auth", "check"], None).await?;
    running.check(home, &["stat"], None).await?;
    let other = ww::keys::generate()?;
    let other_home = tempfile::tempdir()?;
    ww::keys::save(&other, &other_home.path().join(".ww/identity"))?;
    running
        .check(
            &other_home.path().canonicalize()?,
            &["auth", "check"],
            Some("Host identity mismatch"),
        )
        .await?;
    running.login(&other, LoginStatus::Denied).await?;
    running.child.kill().await?;
    println!("owner authenticated, Stat succeeded, wrong pin rejected, unrelated user denied without a session");

    let layer = tempfile::tempdir()?;
    let overlay = layer.path().canonicalize()?;
    fs::create_dir(overlay.join("boot"))?;
    fs::create_dir(overlay.join("etc"))?;
    let policy = fs::read("target/policy-cell/policy.wasm")?;
    fs::write(overlay.join(POLICY.0), &policy)?;
    let public = [
        ww::keys::generate()?,
        ww::keys::generate()?,
        ww::keys::generate()?,
        other.clone(),
    ]
    .map(|k| k.verifying_key());
    let mut users = Vec::new();
    for key in &public[..2] {
        users.push(hex::encode(
            authority::UserId::from_public_key(key)?.to_bytes(),
        ));
    }
    users.extend(public.map(|key| hex::encode(key.to_bytes())));
    fs::write(overlay.join("etc/users"), users.join(" "))?;
    fs::write(overlay.join("etc/mode"), "rotated")?;
    let mut replaced = Running::boot(home, kubo, Some(&overlay)).await?;
    ensure!(replaced.root != running.root && replaced.pin == running.pin);
    replaced.verify(kubo, personal, Some(&policy)).await?;
    replaced
        .check(home, &["auth", "check"], Some("authentication denied"))
        .await?;
    replaced.login(&other, LoginStatus::Granted).await?;
    replaced.child.kill().await?;

    fs::write(overlay.join(POLICY.0), b"invalid policy")?;
    let output = timeout(
        BOOT_TIMEOUT,
        installed_cli(home)
            .env("IPFS_API", &kubo.url)
            .args([
                "boot",
                "--listen",
                "/ip4/127.0.0.1/tcp/0",
                "--with-http-admin",
                "off",
            ])
            .arg(&overlay)
            .output(),
    )
    .await??;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure!(
        !output.status.success()
            && stderr.contains("PID0 startup failed: unpaired boot/auth.wasm")
            && !stderr.contains("[kernel][INFO] ready"),
        "unexpected invalid policy result: {stderr}"
    );
    println!("operator replacement changed admission, invalid policy failed before readiness");
    Ok(())
}

async fn transition(
    host: &Path,
    kubo: Kubo,
    trust: &[u8],
    control: &Generation,
    personal: &Generation,
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().canonicalize()?;
    install(control, host, &home, trust, &kubo).await?;
    let root = home.join(".ww");
    let binary = root.join("bin/ww");
    let policy = root.join("fhs").join(POLICY.0);
    let identity = fs::read(root.join("identity"))?;
    let locator = fs::read(root.join("installed-release.json"))?;
    let receipt = root.join("installation.json");
    let before = fs::read(&receipt)?;
    let mut initial = Running::boot(&home, &kubo, None).await?;
    initial.verify(&kubo, control, None).await?;
    initial.check(&home, &["auth", "check"], None).await?;

    // Reject a modified managed policy without overwriting the operator's bytes.
    let original = fs::read(&policy)?;
    fs::write(&policy, b"operator")?;
    let error = personal
        .command(&home, &binary, &kubo.url, UPDATE)
        .await
        .unwrap_err();
    ensure!(
        error
            .to_string()
            .contains("unrecognized or altered installation file"),
        "{error:#}"
    );
    ensure!(fs::read(&policy)? == b"operator" && fs::read(&receipt)? == before);
    fs::write(&policy, &original)?;
    let update = personal.command(&home, &binary, &kubo.url, UPDATE).await?;
    ensure!(update["release"] == personal.root.to_string());
    personal.installed(&home, host)?;
    initial.verify(&kubo, control, None).await?;
    initial.check(&home, &["auth", "check"], None).await?;
    initial.child.kill().await?;
    let offline = kubo.url.clone();
    drop(kubo);

    // Reconstruct an interruption after only the first tool became durable.
    // Retain the complete journal, including any proof associations.
    let journal = root.join("image-update.json");
    let retained = root.join("image-update-retained.json");
    fs::copy(&retained, &journal)?;
    fs::write(&receipt, &before)?;
    for (path, _) in &TOOLS[1..] {
        fs::remove_file(root.join("fhs").join(path))?;
    }
    let recovered = control.command(&home, &binary, &offline, UPDATE).await?;
    ensure!(
        recovered["release"] == personal.root.to_string()
            && recovered["recovery"] == "completed recorded FHS update"
    );
    personal.installed(&home, host)?;
    ensure!(fs::read(root.join("installed-release.json"))? == locator);

    // Boot against a new, empty repository. A rollback must not replace the
    // policy in this running generation. Each check starts a new login.
    let empty = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let mut active = Running::boot(&home, &empty, None).await?;
    ensure!(active.root != initial.root && active.pin == initial.pin);
    active.verify(&empty, personal, None).await?;
    active.check(&home, &["auth", "check"], None).await?;
    fs::copy(&retained, &journal)?;
    let driver = root.join("fhs/bin/glia/driver.wasm");
    let digest = blake3::hash(&fs::read(driver)?).to_hex();
    fs::remove_file(root.join(".fhs-recovery").join(digest.as_str()))?;
    let rollback = personal.command(&home, &binary, &offline, UPDATE).await?;
    ensure!(
        rollback["release"].is_null() && rollback["recovery"] == "restored previous FHS baseline"
    );
    control.installed(&home, host)?;
    ensure!(fs::read(&policy)? == original && fs::read(receipt)? == before);
    for (path, _) in TOOLS {
        ensure!(!root.join("fhs").join(path).try_exists()?);
    }
    ensure!(
        fs::read(root.join("identity"))? == identity
            && fs::read(root.join("installed-release.json"))? == locator
    );
    active.verify(&empty, personal, None).await?;
    active.check(&home, &["stat"], None).await?;
    active.child.kill().await?;
    let mut restored = Running::boot(&home, &empty, None).await?;
    restored.verify(&empty, control, None).await?;
    ensure!(restored.pin == initial.pin && restored.root != active.root);
    // Rollback removes managed files. An empty directory can change the root CID.
    if restored.root != initial.root {
        let client = ipfs::HttpClient::new(empty.url.clone());
        let tools =
            cell::image::read_verified_directory(&client, restored.root, "bin/glia").await?;
        ensure!(tools.is_some_and(|entries| entries.is_empty()));
    }
    restored.check(&home, &["auth", "check"], None).await?;
    restored.child.kill().await?;
    println!(
        "offline recovery restored tools, rollback removed tools, owner login survived restart"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "make glia-personal-package builds and boots disposable signed owner installations"]
async fn owner_package() -> Result<()> {
    let host = std::env::var_os("WW_GLIA_DEV_HOST").context("run make glia-personal-package")?;
    let host = Path::new(&host);
    let output = tempfile::Builder::new()
        .prefix("personal-")
        .tempdir_in("target/glia")?;
    let out = output.path().canonicalize()?;
    let kubo = Kubo::start().expect("requires WW_TEST_REQUIRE_KUBO=1");
    let (control, personal, trust) = build_pair(&out, host, &kubo, Image::Stock, Image::Personal)?;
    measure(&control.descriptor, &personal.descriptor)?;
    let policy = personal
        .descriptor
        .deployment
        .artifacts()
        .find(|f| f.path == "fhs/boot/auth.wasm")
        .context("missing signed policy")?;
    let bytes = fs::read(POLICY.1)?;
    policy.verify(&bytes)?;
    println!(
        "/{} {} bytes sha256={} bytecode={}",
        POLICY.0,
        policy.size,
        hex::encode(policy.sha256),
        cell::routing_key::derive(&bytes)
    );

    let fresh = tempfile::tempdir()?;
    let home = fresh.path().canonicalize()?;
    install(&personal, host, &home, &trust, &kubo).await?;
    timeout(
        Duration::from_secs(360),
        tokio::task::LocalSet::new().run_until(fresh_owner(&home, &kubo, &personal)),
    )
    .await??;
    personal.installed(&home, host)?;
    transition(host, kubo, &trust, &control, &personal).await?;
    println!("disposable owner packages: {}", output.keep().display());
    Ok(())
}
