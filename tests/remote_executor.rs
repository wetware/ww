//! Two independent Host compositions with test PID0 and ordinary Rust Cells.

use std::{
    fs,
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use anyhow::{anyhow, Context, Result};
use ed25519_dalek::SigningKey;
use libp2p::{Multiaddr, PeerId};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, LocalSet};
use tracing_subscriber::{layer::SubscriberExt, Layer};
use ww::{
    ipfs, kernel,
    rpc::{NetworkState, SwarmCommand},
    services::{CompilationService, ExecutorPool, Host, SwarmService, SwarmServiceParams},
};

const KUBO_API_ENV: &str = "WW_TEST_REMOTE_EXECUTOR_KUBO_URL";

fn fixture_backend() -> Result<ipfs::HttpClient> {
    let api = std::env::var(KUBO_API_ENV)
        .with_context(|| format!("set {KUBO_API_ENV} to the disposable Kubo API"))?;
    Ok(ipfs::HttpClient::new(api))
}

#[path = "remote_executor/lifetimes.rs"]
mod lifetimes;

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
    let filesystem = completion.wait().await;
    let finalization = finalizer.await;
    pool.shutdown_and_join().await;
    let shutdown = host.shutdown_with_result().await;
    filesystem?;
    finalization??;
    shutdown?;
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

fn client_image(
    endpoint: &Endpoint,
    cid: &str,
    case: &str,
    job_prefix: Option<[u8; 16]>,
) -> Result<tempfile::TempDir> {
    image(
        json!({
            "role": "login",
            "peer": hex::encode(endpoint.peer.to_bytes()),
            "expected_cid": cid,
            "expected_status": case,
            "job_prefix": job_prefix.map(hex::encode),
        }),
        None,
    )
}

async fn start_publisher(
    publisher: tempfile::TempDir,
    backend: ipfs::HttpClient,
) -> Result<(
    Endpoint,
    watch::Sender<()>,
    JoinHandle<Result<kernel::Outcome>>,
)> {
    let (stop_a, terminate_a) = watch::channel(());
    let (ready_a, endpoint_a) = oneshot::channel();
    let mut host_a = tokio::task::spawn_local(async move {
        run_host(
            SigningKey::from_bytes(&[21; 32]),
            publisher.path(),
            backend,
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
    Ok((endpoint, stop_a, host_a))
}

#[derive(Clone, Copy)]
enum Checkpoint {
    Access,
    Spawn,
    Callback,
}

async fn checkpoint(mode: Checkpoint, launches: Option<&AtomicUsize>) -> Result<()> {
    let backend = fixture_backend()?;
    let worker_path = match mode {
        Checkpoint::Access => "examples/echo/bin/echo.wasm",
        Checkpoint::Spawn => "target/remote-executor/worker.wasm",
        Checkpoint::Callback => "target/remote-executor/callback-worker.wasm",
    };
    let worker = fs::read(worker_path).context("run make remote-executor-probes first")?;
    let expected_cid = hex::encode(kernel::runtime_cid(&worker).to_bytes());
    let recipient = SigningKey::from_bytes(&[22; 32]);
    let unlisted = SigningKey::from_bytes(&[23; 32]);
    let mut config =
        json!({"role": "publish", "recipient": hex::encode(recipient.verifying_key().as_bytes())});
    let cases = match mode {
        Checkpoint::Access => vec![(recipient, "granted", 1), (unlisted, "denied", 1)],
        Checkpoint::Spawn | Checkpoint::Callback => {
            let spawn_recipient = SigningKey::from_bytes(&[24; 32]);
            config["spawn_recipient"] =
                json!(hex::encode(spawn_recipient.verifying_key().as_bytes()));
            let (case, expected_launches) = if matches!(mode, Checkpoint::Callback) {
                ("callback", 3)
            } else {
                ("spawn", 2)
            };
            vec![
                (recipient, "inspect", 1),
                (spawn_recipient, case, expected_launches),
                (unlisted, "denied", 1),
            ]
        }
    };
    let publisher = image(config, Some(&worker))?;
    let (endpoint, stop_a, host_a) = start_publisher(publisher, backend.clone()).await?;

    // Boot B again with an unlisted identity for the negative control. A's
    // publication and policy stay fixed between connections.
    let mut client_results = Vec::new();
    for (key, status, expected_launches) in cases {
        let client = client_image(
            &endpoint,
            &expected_cid,
            status,
            (status == "callback").then(rand::random),
        )?;
        let (_stop_b, terminate_b) = watch::channel(());
        let before = launches.map(|count| count.load(Ordering::Relaxed));
        let outcome = run_host(
            key,
            client.path(),
            backend.clone(),
            Some(endpoint.clone()),
            terminate_b,
            None,
        )
        .await;
        let observed_launches = launches
            .zip(before)
            .map(|(count, before)| count.load(Ordering::Relaxed) - before);
        client_results.push((status, outcome, observed_launches, expected_launches));
    }
    let _ = stop_a.send(());
    assert_eq!(host_a.await??, kernel::Outcome::Terminated);
    for (status, outcome, observed_launches, expected_launches) in client_results {
        assert_eq!(
            outcome.with_context(|| format!("Host B ({status})"))?,
            kernel::Outcome::Exited(0),
            "Host B ({status})"
        );
        if let Some(observed) = observed_launches {
            assert_eq!(
                observed, expected_launches,
                "executor launches during Host B ({status})"
            );
            println!("{status}: {observed} executor launches, including Host B's client Cell");
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn authenticated_remote_executor() {
    tokio::time::timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(checkpoint(Checkpoint::Access, None)),
    )
    .await
    .expect("remote Executor checkpoint timed out")
    .expect("remote Executor checkpoint failed");
}

// Executor.spawn creates this span after checking its parameters and before
// constructing a Cell. Both Hosts drive their RPC servers on this LocalSet.
struct CountLaunches(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> Layer<S> for CountLaunches {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::Id,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if attrs.metadata().target() == "ww::launcher" && attrs.metadata().name() == "cell" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn authenticated_remote_spawn() {
    observed_checkpoint(Checkpoint::Spawn).await;
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn authenticated_remote_callback() {
    observed_checkpoint(Checkpoint::Callback).await;
}

async fn observed_checkpoint(mode: Checkpoint) {
    let launches = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(CountLaunches(launches.clone()));
    let _trace = tracing::subscriber::set_default(subscriber);
    tokio::time::timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(checkpoint(mode, Some(&launches))),
    )
    .await
    .expect("remote Executor checkpoint timed out")
    .expect("remote Executor checkpoint failed");
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn package_bound_supervisor() {
    observed_supervisor("worker.wasm", None, 3).await;
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn package_supervisor_delegation() {
    let worker = fs::read("target/remote-executor/callback-worker.wasm")
        .expect("run make remote-executor-probes first");
    let worker_cid = hex::encode(cell::routing_key::derive(&worker).to_bytes());
    // One supervisor, three stand-ins and two workers.
    observed_supervisor("callback-worker.wasm", Some(worker_cid), 6).await;
}

async fn observed_supervisor(worker: &str, delegation_worker_cid: Option<String>, expected: usize) {
    let launches = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(CountLaunches(launches.clone()));
    let _trace = tracing::subscriber::set_default(subscriber);
    tokio::time::timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(supervisor_checkpoint(worker, delegation_worker_cid)),
    )
    .await
    .expect("supervisor checkpoint timed out")
    .expect("supervisor checkpoint failed");

    assert_eq!(launches.load(Ordering::Relaxed), expected);
}

async fn supervisor_checkpoint(worker: &str, delegation_worker_cid: Option<String>) -> Result<()> {
    let backend = fixture_backend()?;
    let main = fs::read("target/remote-executor/probe.wasm")
        .context("run make remote-executor-probes first")?;
    let bytecode_cid = cell::routing_key::derive(&main).to_string();
    let mut packages = Vec::new();
    for worker in [worker, "lifetime-worker.wasm"] {
        let package = tempfile::tempdir()?;
        fs::write(package.path().join("main.wasm"), &main)?;
        fs::copy(
            Path::new("target/remote-executor").join(worker),
            package.path().join("worker.wasm"),
        )?;
        let root = backend.add_dir(package.path()).await?;
        let entries = backend.ls(&format!("/ipfs/{root}")).await?;
        let file_cid = |name| {
            entries
                .iter()
                .find(|entry| entry.name == name && entry.entry_type == 2)
                .map(|entry| entry.hash.clone())
                .with_context(|| format!("package {root} lacks file {name}"))
        };
        let main_cid = file_cid("main.wasm")?;
        let worker_cid = file_cid("worker.wasm")?;
        packages.push((root, main_cid, worker_cid));
    }

    let [(root_a, main_a, worker_a), (root_b, main_b, worker_b)] = packages.as_slice() else {
        unreachable!("fixture imports two packages");
    };
    assert_ne!(root_a, root_b);
    assert_eq!(main_a, main_b);
    assert_ne!(main_a, &bytecode_cid);
    assert_ne!(worker_a, worker_b);

    let launch =
        |root| json!({"recipient": "fixture-recipient", "root": root, "entry": "main.wasm"});
    let boot = image(
        json!({
            "role": "supervisor",
            "provisioned": launch(root_a),
            "substituted": launch(root_b),
            "bytecode_cid": hex::encode(cell::routing_key::derive(&main).to_bytes()),
            "delegation_worker_cid": delegation_worker_cid,
        }),
        None,
    )?;

    let (_stop, terminate) = watch::channel(());
    let outcome = run_host(
        SigningKey::from_bytes(&[59; 32]),
        boot.path(),
        backend,
        None,
        terminate,
        None,
    )
    .await?;
    assert_eq!(outcome, kernel::Outcome::Exited(0));
    println!("package roots {root_a} and {root_b} share file {main_a} (bytecode {bytecode_cid})");
    Ok(())
}
