//! Two independent Host compositions with test PID0 and ordinary Rust Cells.

use std::{fs, path::Path, sync::Arc, time::Duration};

use anyhow::{anyhow, Context, Result};
use ed25519_dalek::SigningKey;
use libp2p::{Multiaddr, PeerId};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, LocalSet};
use ww::{
    ipfs, kernel,
    rpc::{NetworkState, SwarmCommand},
    services::{CompilationService, ExecutorPool, Host, SwarmService, SwarmServiceParams},
};

#[derive(Clone)]
struct Endpoint {
    peer: PeerId,
    address: Multiaddr,
}

// Each boot has its own supervisor, runtime engine, epoch, PID0, and swarm.
// The disposable Kubo daemon serves immutable fixture files to both Hosts.
async fn run_host(
    key: SigningKey,
    image: &Path,
    backend: ipfs::HttpClient,
    remote: Option<Endpoint>,
    terminate: watch::Receiver<()>,
    publisher_ready: Option<oneshot::Sender<Endpoint>>,
) -> Result<kernel::Outcome> {
    let (owner, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::default(),
    )?;
    let mut host = Host::new(resources.clone(), owner);
    let pool = ExecutorPool::try_new(1, host.shutdown_rx(), resources.clone())?;
    let keypair = ww::keys::to_libp2p(&key)?;
    let peer = keypair.public().to_peer_id();
    let state = NetworkState::from_peer_id(peer.to_bytes());
    let (swarm_tx, swarm_rx) = mpsc::channel(4);
    let (swarm_ready_tx, swarm_ready_rx) = oneshot::channel();
    host.try_spawn(
        "swarm",
        SwarmService {
            params: SwarmServiceParams {
                listen: vec!["/ip4/127.0.0.1/tcp/0".parse()?],
                keypair,
                kubo_bootstrap: None,
                kubo_peers: Vec::new(),
            },
            cmd_rx: swarm_rx,
            ready_tx: swarm_ready_tx,
            network_state: state.clone(),
        },
    )?;
    let swarm = swarm_ready_rx.await??;
    let address = Multiaddr::try_from(state.wait_for_listen_addr().await)?;
    if let Some(remote) = remote {
        let (reply, result) = oneshot::channel();
        swarm_tx
            .send(SwarmCommand::Connect {
                peer_id: remote.peer,
                addrs: vec![remote.address],
                reply,
            })
            .await?;
        result
            .await?
            .map_err(|error| anyhow!("explicit peer connection: {error}"))?;
    }
    let (compile_tx, request_rx) = mpsc::channel(4);
    host.try_spawn("compiler", CompilationService { request_rx })?;

    let root = backend.add_dir(image).await?.parse()?;
    let boot = ipfs::BootClient::one_attempt(backend.clone(), Duration::from_secs(10));
    let (_cancel, mut cancel_rx) = watch::channel(false);
    let file = cell::image::select_kernel_file(root, &boot, &mut cancel_rx).await?;
    let engine = pool.runtime_engine();
    let prepared =
        kernel::PreparedKernel::prepare(file, &kernel::Compilation::default(), engine.clone())
            .await?;
    let (scope, scope_owner, finalizer, completion) = resources.try_filesystem_scope()?;
    let finalizer = tokio::task::spawn_local(finalizer.run());
    let staging = tempfile::tempdir()?;
    let tree = Arc::new(cell::vfs::CidTree::new(
        root,
        backend.clone(),
        staging.path().to_owned(),
        resources.clone(),
        scope,
    ));
    let pins = Arc::new(
        cache::PinsetCache::new(
            Arc::new(ww::deployment::RetainedPinner::new(backend)),
            1024,
            resources.clone(),
        )
        .await?,
    );
    let (epoch, epoch_rx) = watch::channel(authority::Epoch {
        seq: 1,
        head: Vec::new(),
        root: Some(root),
    });
    let ready = Arc::new(authority::KernelReadyGate::new(epoch_rx.clone()));
    let (constructed, construction) = oneshot::channel();
    let (admit, admitted) = oneshot::channel();
    let generation = kernel::Generation::new(
        prepared,
        kernel::Root::new(root, tree),
        authority::EpochGuard {
            issued_seq: 1,
            receiver: epoch_rx.clone(),
        },
        kernel::IdentityState::pending(epoch_rx),
        ready.clone(),
        kernel::Bootstrap::new(
            state,
            swarm_tx,
            Arc::new(key),
            swarm.stream_control,
            Vec::new(),
        ),
        kernel::RuntimeInputs::new(
            false,
            engine,
            compile_tx,
            rpc::CachePolicy::Shared,
            pins,
            resources,
        ),
        kernel::Stdio::Closed,
        terminate,
        kernel::LaunchAdmission {
            constructed,
            admitted,
        },
    )?;

    let generation = tokio::task::spawn_local(generation.run());
    if construction.await.is_ok() {
        let _ = admit.send(());
    }
    let outcome = finish_generation(
        generation,
        ready,
        publisher_ready,
        Endpoint { peer, address },
    )
    .await;
    // Retire epoch-scoped registrations before stopping the swarm.
    epoch.send_replace(authority::Epoch {
        seq: 2,
        head: Vec::new(),
        root: None,
    });
    drop(scope_owner);
    completion.wait().await?;
    finalizer.await??;
    pool.shutdown_and_join().await;
    host.shutdown_with_result().await?;
    outcome
}

async fn finish_generation(
    mut generation: JoinHandle<Result<kernel::Outcome>>,
    ready: Arc<authority::KernelReadyGate>,
    publisher_ready: Option<oneshot::Sender<Endpoint>>,
    endpoint: Endpoint,
) -> Result<kernel::Outcome> {
    if let Some(publisher_ready) = publisher_ready {
        tokio::select! {
            result = &mut generation => return result?,
            _ = async {
                while !ready.is_ready() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            } => {
                let _ = publisher_ready.send(endpoint);
            }
        }
    }
    generation.await?
}

fn image(config: Value, worker: Option<&[u8]>) -> Result<tempfile::TempDir> {
    let image = tempfile::tempdir()?;
    let root = image.path().canonicalize()?;
    for directory in ["boot", "bin", "etc"] {
        fs::create_dir(root.join(directory))?;
    }
    for (source, target) in [
        ("target/remote-executor/kernel.wasm", "boot/kernel.wasm"),
        ("target/remote-executor/probe.wasm", "bin/probe.wasm"),
    ] {
        fs::copy(source, root.join(target)).context("run make remote-executor-probes first")?;
    }
    fs::write(
        root.join("etc/remote-executor.json"),
        serde_json::to_vec(&config)?,
    )?;
    if let Some(bytes) = worker {
        fs::write(root.join("bin/worker.wasm"), bytes)?;
    }
    Ok(image)
}

async fn checkpoint() -> Result<()> {
    let api =
        std::env::var("IPFS_API_URL").context("set IPFS_API_URL to the disposable Kubo API")?;
    let backend = ipfs::HttpClient::new(api);
    let worker =
        fs::read("examples/echo/bin/echo.wasm").context("run make remote-executor-probes first")?;
    let expected_cid = kernel::runtime_cid(&worker).to_string();
    let recipient = SigningKey::from_bytes(&[22; 32]);
    let publisher = image(
        json!({"role": "publish", "recipient": hex::encode(recipient.verifying_key().as_bytes())}),
        Some(&worker),
    )?;
    let (stop_a, terminate_a) = watch::channel(());
    let (ready_a, endpoint_a) = oneshot::channel();
    let publisher_backend = backend.clone();
    let mut host_a = tokio::task::spawn_local(async move {
        run_host(
            SigningKey::from_bytes(&[21; 32]),
            publisher.path(),
            publisher_backend,
            None,
            terminate_a,
            Some(ready_a),
        )
        .await
    });
    let endpoint = tokio::select! {
        result = &mut host_a => return Err(anyhow!("Host A exited during publication: {:?}", result??)),
        endpoint = endpoint_a => match endpoint {
            Ok(endpoint) => endpoint,
            Err(_) => return Err(anyhow!("Host A failed to publish: {:?}", host_a.await??)),
        },
    };

    // Boot B again with an unlisted identity for the negative control. A's
    // publication and policy stay fixed between the two connections.
    let mut client_results = Vec::new();
    for (key, status) in [
        (recipient, "granted"),
        (SigningKey::from_bytes(&[23; 32]), "denied"),
    ] {
        let client = image(
            json!({
                "role": "login",
                "peer": hex::encode(endpoint.peer.to_bytes()),
                "expected_cid": expected_cid,
                "expected_status": status,
            }),
            None,
        )?;
        let (_stop_b, terminate_b) = watch::channel(());
        let outcome = run_host(
            key,
            client.path(),
            backend.clone(),
            Some(endpoint.clone()),
            terminate_b,
            None,
        )
        .await;
        client_results.push((status, outcome));
    }
    let _ = stop_a.send(());
    assert_eq!(host_a.await??, kernel::Outcome::Terminated);
    for (status, outcome) in client_results {
        assert_eq!(
            outcome.with_context(|| format!("Host B ({status})"))?,
            kernel::Outcome::Exited(0),
            "Host B ({status})"
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn authenticated_remote_executor() {
    tokio::time::timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(checkpoint()),
    )
    .await
    .expect("remote Executor checkpoint timed out")
    .expect("remote Executor checkpoint failed");
}
