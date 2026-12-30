//! Exercise the Host generation with test PID0 and a verified effective FHS.
use super::*;
#[path = "recovery.rs"]
mod recovery;
#[path = "tcp.rs"]
mod tcp;
use authority::system_capnp::executor;
use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
use futures::{AsyncReadExt, StreamExt};
use libp2p::{swarm::SwarmEvent, Swarm, Transport};
use rpc::managed_rpc::ManagedRpcSystem;
use tokio::sync::mpsc;
use ww::{
    kernel::{self, Outcome},
    services::{CompilationService, CompileRequest, Service},
};

fn swarm() -> Swarm<libp2p_stream::Behaviour> {
    swarm_with_identity(libp2p::identity::Keypair::generate_ed25519())
}

fn swarm_with_identity(identity: libp2p::identity::Keypair) -> Swarm<libp2p_stream::Behaviour> {
    let transport = libp2p::core::transport::MemoryTransport::default()
        .upgrade(libp2p::core::upgrade::Version::V1)
        .authenticate(libp2p::noise::Config::new(&identity).unwrap())
        .multiplex(libp2p::yamux::Config::default())
        .boxed();
    Swarm::new(
        transport,
        ww::host::application_streams(),
        identity.public().to_peer_id(),
        libp2p::swarm::Config::with_tokio_executor()
            .with_idle_connection_timeout(Duration::from_secs(60)),
    )
}

type Terminal = auth_capnp::terminal::Client<membrane::Owned>;

async fn connect(
    control: &mut libp2p_stream::Control,
    peer: libp2p::PeerId,
) -> Result<(ManagedRpc, Terminal)> {
    let stream = rpc::user_terminal::open(control, peer).await?;
    let (reader, writer) = stream.split();
    let network = VatNetwork::new(reader, writer, Side::Client, Default::default());
    let mut system = ManagedRpcSystem::new(Box::new(network), None);
    let terminal = system.bootstrap(Side::Server);
    Ok((ManagedRpc::spawn(system), terminal))
}

async fn expect_no_grant(terminal: Terminal, peer: libp2p::PeerId, seed: u8) -> Result<()> {
    let mut request = terminal.login_request();
    request.get().set_signer(policy_client::signer(peer, seed));
    // The listener may close the stream before the denial reaches the peer.
    if let Ok(response) = request.send().promise.await {
        ensure!(!response.get()?.has_session());
        ensure!(matches!(
            response.get()?.get_status()?,
            LoginStatus::BackendUnavailable | LoginStatus::StaleEpoch
        ));
    }
    Ok(())
}

async fn exercise_execution(
    control: &mut libp2p_stream::Control,
    peer: libp2p::PeerId,
    mode: &str,
    epoch: &watch::Sender<Epoch>,
) -> Result<()> {
    let (mut denied_rpc, unknown) = connect(control, peer).await?;
    assert_eq!(
        policy_client::login(&unknown, peer, 9).await.err(),
        Some(LoginStatus::Denied)
    );
    let _ = denied_rpc.shutdown_and_join().await?;

    let (bob_rpc, bob) = connect(control, peer).await?;
    let (alice_rpc, alice) = connect(control, peer).await?;
    let mut grants = Vec::new();
    let mut drivers = vec![alice_rpc, bob_rpc];
    if mode == "shared" {
        let (second_rpc, second) = connect(control, peer).await?;
        drivers.push(second_rpc);
        let (first, other, reader) = tokio::join!(
            policy_client::login(&alice, peer, 3),
            policy_client::login(&second, peer, 4),
            policy_client::login(&bob, peer, 5),
        );
        grants.push((first.expect("Alice admitted"), true));
        grants.push((other.expect("Alice's second credential admitted"), true));
        grants.push((reader.expect("Bob admitted"), false));
    } else {
        // Bob receives only the read-only service in these modes.
        let reader = policy_client::login(&bob, peer, 5)
            .await
            .expect("Bob admitted");
        policy_client::open(&reader, false, &peer.to_bytes()).await?;
        let session = policy_client::login(&alice, peer, 3)
            .await
            .expect("Alice admitted");
        grants.push((session, true));
    }

    let mut ids = std::collections::HashSet::new();
    let mut executors = Vec::new();
    for (session, stat) in &grants {
        let (executor, id) = execute_command(session, *stat, peer, mode, epoch).await?;
        ensure!(
            ids.insert(id),
            "distinct spawns returned the same instance ID"
        );
        executors.push(executor);
    }
    // Keep the swarms and all execution grants alive across retirement.
    epoch.send_modify(|current| current.seq += 1);
    for executor in executors {
        ensure!(executor
            .executable_cid_request()
            .send()
            .promise
            .await
            .is_err());
    }
    for (session, _) in grants {
        ensure!(session.graft_request().send().promise.await.is_err());
    }
    for driver in drivers {
        let _ = driver.await?;
    }
    Ok(())
}

async fn execute_command(
    session: &membrane::Client,
    stat: bool,
    peer: libp2p::PeerId,
    mode: &str,
    epoch: &watch::Sender<Epoch>,
) -> Result<(executor::Client, [u8; 32])> {
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    ensure!(grant.get_peer_id()? == peer.to_bytes());
    ensure!(grant.has_stat() == stat && !grant.has_identity() && !grant.has_authority());
    ensure!(!grant.has_network() && !grant.has_routing());
    let extras = grant.get_extras()?;
    let _: fixture_capnp::service::Client = authority::get_extra(&extras, "service")?;
    let wasm = image::command()?;
    let executor: executor::Client = if matches!(mode, "general" | "limited" | "shared") {
        ensure!(extras.len() == 1 && grant.has_runtime());
        let mut load = grant.get_runtime()?.load_request();
        load.get().init_executable().set_bytecode(&wasm);
        cell::executable::loaded_bytecode(&wasm, load.send().promise.await?.get()?)?
    } else {
        ensure!(extras.len() == 2 && !grant.has_runtime());
        authority::get_extra(&extras, "command")?
    };
    let cid = executor.executable_cid_request().send().promise.await?;
    ensure!(cid.get()?.get_cid()? == cell::routing_key::derive(&wasm).to_bytes());
    let executor = if mode == "limited" {
        let mut derive = executor.with_limits_request();
        derive
            .get()
            .init_limits()
            .init_wasm()
            .init_lifetime()
            .set_restrict_to(u64::MAX);
        derive.send().promise.await?.get()?.get_executor()?
    } else {
        executor
    };
    let mut spawn = executor.spawn_request();
    spawn.get().set_membrane(authority::membrane_client(
        epoch.subscribe(),
        peer.to_bytes(),
    ));
    let child = spawn.send().promise.await?;
    let id = child.get()?.get_instance_id()?.get_bytes()?.try_into()?;
    let process = child.get()?.get_process()?;
    let expected_exit = if mode == "limited" { 1 } else { 0 };
    ensure!(
        process
            .wait_request()
            .send()
            .promise
            .await?
            .get()?
            .get_exit_code()
            == expected_exit
    );

    Ok((executor, id))
}

async fn listen(server: &mut Swarm<libp2p_stream::Behaviour>) -> Result<libp2p::Multiaddr> {
    server.listen_on("/memory/0".parse()?)?;
    let address = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
            break address;
        }
    };
    Ok(address)
}

async fn dial(
    peer: libp2p::PeerId,
    address: libp2p::Multiaddr,
    drivers: &mut tokio::task::JoinSet<()>,
) -> Result<libp2p_stream::Control> {
    let mut client = swarm();
    let control = client.behaviour().new_control();
    client.dial(
        libp2p::swarm::dial_opts::DialOpts::peer_id(peer)
            .addresses(vec![address])
            .build(),
    )?;
    while !matches!(
        client.select_next_some().await,
        SwarmEvent::ConnectionEstablished { peer_id, .. } if peer_id == peer
    ) {}
    drivers.spawn_local(async move { while client.next().await.is_some() {} });

    Ok(control)
}

async fn exercise_logins(
    mut server: Swarm<libp2p_stream::Behaviour>,
    drivers: &mut tokio::task::JoinSet<()>,
    mode: &str,
    epoch: &watch::Sender<Epoch>,
) -> Result<()> {
    let peer = *server.local_peer_id();
    let address = listen(&mut server).await?;
    drivers.spawn_local(async move { while server.next().await.is_some() {} });
    let mut control = dial(peer, address, drivers).await?;

    if matches!(mode, "general" | "images" | "limited" | "shared") {
        exercise_execution(&mut control, peer, mode, epoch).await?;
        return Ok(());
    }

    let (alice_rpc, alice) = connect(&mut control, peer).await?;
    let session = policy_client::login(&alice, peer, 3)
        .await
        .expect("Alice admitted");
    let grant = session.graft_request().send().promise.await?;
    ensure!(!grant.get()?.has_runtime());
    let stat = grant.get()?.get_stat()?;
    stat.snapshot_request().send().promise.await?;
    let extras = grant.get()?.get_extras()?;
    ensure!(extras.len() == 1);
    let service: fixture_capnp::service::Client = authority::get_extra(&extras, "service")?;
    let leaf = service
        .open_request()
        .send()
        .promise
        .await?
        .get()?
        .get_leaf()?;
    ensure!(leaf.read_request().send().promise.await?.get()?.get_value() == 7);

    let (pending_rpc, second) = connect(&mut control, peer).await?;
    let pending = expect_no_grant(second, peer, 4);
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => anyhow::bail!("second login finished before exit: {result:?}"),
        entered = async {
            while leaf.read_request().send().promise.await?.get()?.get_value() != 42 {
                tokio::task::yield_now().await;
            }
            capnp::Result::Ok(())
        } => entered?,
    }
    let (bob_rpc, bob) = connect(&mut control, peer).await?;
    expect_no_grant(bob, peer, 5).await?;
    pending.await?;

    // Keep the swarms and the original session alive. The Host must close
    // all three RPC connections without a client shutdown request.
    let _ = alice_rpc.await?;
    let _ = pending_rpc.await?;
    let _ = bob_rpc.await?;
    ensure!(stat.snapshot_request().send().promise.await.is_err());
    ensure!(leaf.read_request().send().promise.await.is_err());
    Ok(())
}

struct Host {
    epoch: watch::Sender<Epoch>,
    gate: Arc<KernelReadyGate>,
    identity: kernel::IdentityState,
    network: rpc::NetworkState,
    control: libp2p_stream::Control,
}

struct Running {
    terminate: watch::Sender<()>,
    worker: JoinHandle<Result<Outcome>>,
}

impl Host {
    fn new(server: &Swarm<libp2p_stream::Behaviour>, image: &image::Image) -> Self {
        Self::with_network(
            image,
            rpc::NetworkState::from_peer_id(server.local_peer_id().to_bytes()),
            server.behaviour().new_control(),
        )
    }

    fn with_network(
        image: &image::Image,
        network: rpc::NetworkState,
        control: libp2p_stream::Control,
    ) -> Self {
        let (epoch, receiver) = watch::channel(Epoch {
            seq: 1,
            head: vec![],
            root: Some(image.root),
        });
        let gate = Arc::new(KernelReadyGate::new(receiver.clone()));
        Self {
            epoch,
            gate,
            identity: kernel::IdentityState::pending(receiver),
            network,
            control,
        }
    }

    async fn start(
        &self,
        image: &image::Image,
        ticked: &ticked_executor::TickedExecutor,
        compiler: mpsc::Sender<CompileRequest>,
    ) -> Result<Running> {
        let engine = ticked.runtime_engine();
        let boot = ipfs::BootClient::one_attempt(image.backend.clone(), Duration::from_secs(10));
        let (_cancel, mut cancel_rx) = watch::channel(false);
        let file = cell::image::select_kernel_file(image.root, &boot, &mut cancel_rx).await?;
        let prepared =
            kernel::PreparedKernel::prepare(file, &kernel::Compilation::default(), engine.clone())
                .await?;
        let resources = support::filesystem_resources();
        let ownership = support::filesystem_ownership();
        let tree = Arc::new(cell::vfs::CidTree::new(
            image.root,
            image.backend.clone(),
            image.staging.path().to_owned(),
            resources.clone(),
            ownership.test_scope().clone(),
        ));
        let cache = cache::PinsetCache::new(
            Arc::new(ww::deployment::RetainedPinner::new(image.backend.clone())),
            1024,
            resources.clone(),
        )
        .await?;
        let (terminate, terminate_rx) = watch::channel(());
        let (constructed, construction) = oneshot::channel();
        let (admit, admitted) = oneshot::channel();
        let generation = kernel::Generation::new(
            prepared,
            kernel::Root::new(image.root, tree),
            EpochGuard {
                issued_seq: self.epoch.borrow().seq,
                receiver: self.epoch.subscribe(),
            },
            self.identity.clone(),
            self.gate.clone(),
            kernel::Bootstrap::new(
                self.network.clone(),
                mpsc::channel(1).0,
                Arc::new(ed25519_dalek::SigningKey::from_bytes(&[7; 32])),
                self.control.clone(),
                Vec::new(),
            ),
            kernel::RuntimeInputs::new(
                false,
                engine,
                compiler,
                rpc::CachePolicy::Shared,
                Arc::new(cache),
                resources,
            ),
            terminate_rx,
            kernel::LaunchAdmission {
                constructed,
                admitted,
            },
        )?;
        let worker = tokio::task::spawn_local(generation.run());
        construction.await?;
        let _ = admit.send(());
        Ok(Running { terminate, worker })
    }
}

async fn wait_ready(gate: &KernelReadyGate) {
    while !gate.is_ready() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn exercise(
    mode: &str,
    ticked: &ticked_executor::TickedExecutor,
    compiler: mpsc::Sender<CompileRequest>,
) -> Result<()> {
    let image = image::Image::new(mode).await?;
    let server = swarm();
    let host = Host::new(&server, &image);
    let tasks = LocalTaskScope::enter();
    let Running {
        terminate,
        mut worker,
    } = host.start(&image, ticked, compiler).await?;
    let Host {
        epoch,
        gate,
        mut control,
        ..
    } = host;
    let protocol = libp2p::StreamProtocol::new(rpc::user_terminal::PROTOCOL);
    // Keep the Swarm alive through the registration check. A stopped
    // behaviour cannot register a successor, even after Terminal exits.
    let mut drivers = tokio::task::JoinSet::new();
    let outcome = tokio::select! {
        result = &mut worker => result??,
        _ = wait_ready(&gate) => {
            ensure!(matches!(mode, "absent" | "exit" | "general" | "images" | "limited" | "shared"), "unexpected PID0 readiness");
            // Only a Host with a registered policy can own this protocol.
            ensure!(control.accept(protocol.clone()).is_err() == (mode != "absent"),
                "unexpected user Terminal binding");
            if mode != "absent" {
                let metrics = ticked.runtime_engine().fuel_metrics();
                let exhausted = || metrics.snapshot_by_limits().lifetime.decisions.exhausted;
                let before = exhausted();
                exercise_logins(server, &mut drivers, mode, &epoch).await?;
                if mode == "limited" {
                    ensure!(exhausted() > before, "registered lifetime ceiling did not exhaust fuel");
                }
            }
            if mode != "exit" {
                terminate.send(())?;
            }
            worker.await??
        }
    };
    ensure!(!gate.is_ready(), "readiness survived generation exit");
    ensure!(
        control.accept(protocol).is_ok(),
        "Terminal survived generation exit"
    );
    drivers.shutdown().await;
    tasks.shutdown();
    tasks.wait().await;
    match mode {
        "absent" | "general" | "images" | "limited" | "shared" => {
            ensure!(outcome == Outcome::Terminated, "{outcome:?}")
        }
        "exit" => ensure!(outcome == Outcome::Exited(1), "{outcome:?}"),
        _ => {
            let Outcome::StartupFailed(error) = outcome else {
                anyhow::bail!("unexpected outcome {outcome:?}")
            };
            ensure!(
                error
                    .to_string()
                    .contains("did not register /boot/auth.wasm"),
                "{error}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn stock_registration_and_readiness() -> Result<()> {
    exercise_modes(&["absent", "missing", "invalid", "exit"]).await
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn login_commits_only_policy_selected_execution() -> Result<()> {
    exercise_modes(&["general", "images", "limited", "shared"]).await
}

#[tokio::test]
#[ignore = "requires make std owner-policy"]
async fn owner_command_path_tracks_generation() -> Result<()> {
    with_compiler(async |ticked, compiler| {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let mut server = swarm_with_identity(ww::keys::to_libp2p(&key)?);
        let peer = *server.local_peer_id();
        let address = listen(&mut server).await?;
        let (first, a) = image::Image::owner(Some(b"first")).await?;
        let (second, b) = image::Image::owner(Some(b"second")).await?;
        let (absent, none) = image::Image::owner(None).await?;
        ensure!(a != b && a.is_some() && b.is_some() && none.is_none());
        let host = Host::new(&server, &first);
        let tasks = LocalTaskScope::enter();
        let mut drivers = tokio::task::JoinSet::new();
        drivers.spawn_local(async move { while server.next().await.is_some() {} });
        let mut control = dial(peer, address, &mut drivers).await?;
        for (image, expected, next) in [
            (&first, a, Some(second.root)),
            (&second, b, Some(absent.root)),
            (&absent, none, None),
        ] {
            let mut generation = host.start(image, ticked, compiler.clone()).await?;
            tokio::select! {
                result = &mut generation.worker => anyhow::bail!("PID0 stopped before readiness: {:?}", result??),
                _ = wait_ready(&host.gate) => {}
            }
            let (rpc, terminal) = connect(&mut control, peer).await?;
            let session = policy_client::login(&terminal, peer, 7).await.expect("owner login");
            for _ in 0..2 {
                let response = session.graft_request().send().promise.await?;
                let grant = response.get()?;
                ensure!(grant.has_runtime() && grant.has_stat() && !grant.has_identity());
                ensure!(grant.get_extras()?.is_empty());
                let path = grant.get_command_path()?;
                ensure!(path.len() == u32::from(expected.is_some()));
                if let Some(bin) = expected {
                    ensure!(path.get(0).get_bytes()? == bin.to_bytes());
                }
            }
            host.epoch.send_modify(|epoch| {
                epoch.seq += 1;
                epoch.root = next;
            });
            let _ = rpc.await?;
            ensure!(session.graft_request().send().promise.await.is_err());
            generation.terminate.send(())?;
            ensure!(generation.worker.await?? == Outcome::Terminated);
        }
        drivers.shutdown().await;
        tasks.shutdown();
        tasks.wait().await;
        Ok(())
    }).await
}

async fn exercise_modes(modes: &[&'static str]) -> Result<()> {
    with_compiler(async |ticked, compile_tx| {
        for &mode in modes {
            exercise(mode, ticked, compile_tx.clone())
                .await
                .context(mode)?;
        }
        Ok(())
    })
    .await
}

async fn with_compiler(
    run: impl AsyncFnOnce(&ticked_executor::TickedExecutor, mpsc::Sender<CompileRequest>) -> Result<()>,
) -> Result<()> {
    timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(async {
            let ticked = ticked_executor::TickedExecutor::new();
            let (compile_tx, request_rx) = mpsc::channel(4);
            let (shutdown, shutdown_rx) = watch::channel(());
            let compiler = tokio::task::spawn_blocking(move || {
                CompilationService { request_rx }.run(shutdown_rx)
            });
            run(&ticked, compile_tx).await?;
            drop(shutdown);
            compiler.await?
        }),
    )
    .await?
}
