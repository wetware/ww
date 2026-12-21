//! Exercise the Host generation with test PID0 and a verified effective FHS.
use super::*;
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
    let identity = libp2p::identity::Keypair::generate_ed25519();
    let transport = libp2p::core::transport::MemoryTransport::default()
        .upgrade(libp2p::core::upgrade::Version::V1)
        .authenticate(libp2p::noise::Config::new(&identity).unwrap())
        .multiplex(libp2p::yamux::Config::default())
        .boxed();
    Swarm::new(
        transport,
        libp2p_stream::Behaviour::new(),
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

    // This policy withholds execution from Bob even when PID0 enables it.
    let (bob_rpc, bob) = connect(control, peer).await?;
    let reader = policy_client::login(&bob, peer, 5)
        .await
        .expect("Bob admitted");
    policy_client::open(&reader, false, &peer.to_bytes()).await?;

    let (alice_rpc, alice) = connect(control, peer).await?;
    let session = policy_client::login(&alice, peer, 3)
        .await
        .expect("Alice admitted");
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    ensure!(grant.get_peer_id()? == peer.to_bytes());
    ensure!(grant.has_stat() && !grant.has_identity() && !grant.has_authority());
    ensure!(!grant.has_network() && !grant.has_routing());
    let extras = grant.get_extras()?;
    let _: fixture_capnp::service::Client = authority::get_extra(&extras, "service")?;
    let wasm = image::command()?;
    let executor: executor::Client = if mode == "general" {
        ensure!(extras.len() == 1 && grant.has_runtime());
        let mut load = grant.get_runtime()?.load_request();
        load.get().set_wasm(&wasm);
        load.send().promise.await?.get()?.get_executor()?
    } else {
        ensure!(extras.len() == 2 && !grant.has_runtime());
        authority::get_extra(&extras, "command")?
    };
    let cid = executor.bytecode_cid_request().send().promise.await?;
    ensure!(cid.get()?.get_cid()?.to_str()? == cell::routing_key::derive(&wasm).to_string());
    let mut spawn = executor.spawn_request();
    spawn.get().set_membrane(authority::membrane_client(
        epoch.subscribe(),
        peer.to_bytes(),
    ));
    let child = spawn.send().promise.await?;
    ensure!(child.get()?.get_instance_id()?.get_bytes()?.len() == 32);
    let process = child.get()?.get_process()?;
    ensure!(
        process
            .wait_request()
            .send()
            .promise
            .await?
            .get()?
            .get_exit_code()
            == 0
    );

    // Keep both swarms and the granted capabilities alive across retirement.
    epoch.send_modify(|current| current.seq += 1);
    ensure!(executor
        .bytecode_cid_request()
        .send()
        .promise
        .await
        .is_err());
    ensure!(session.graft_request().send().promise.await.is_err());
    let _ = alice_rpc.await?;
    let _ = bob_rpc.await?;
    Ok(())
}

async fn exercise_logins(
    mut server: Swarm<libp2p_stream::Behaviour>,
    mode: &str,
    epoch: &watch::Sender<Epoch>,
) -> Result<()> {
    let peer = *server.local_peer_id();
    server.listen_on("/memory/0".parse()?)?;
    let address = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
            break address;
        }
    };
    let mut client = swarm();
    let mut control = client.behaviour().new_control();
    client.dial(
        libp2p::swarm::dial_opts::DialOpts::peer_id(peer)
            .addresses(vec![address])
            .build(),
    )?;
    let mut drivers = tokio::task::JoinSet::new();
    drivers.spawn_local(async move { while server.next().await.is_some() {} });
    while !matches!(
        client.select_next_some().await,
        SwarmEvent::ConnectionEstablished { peer_id, .. } if peer_id == peer
    ) {}
    drivers.spawn_local(async move { while client.next().await.is_some() {} });

    if matches!(mode, "general" | "images") {
        exercise_execution(&mut control, peer, mode, epoch).await?;
        drivers.shutdown().await;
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
    drivers.shutdown().await;
    Ok(())
}

async fn exercise(
    mode: &str,
    ticked: &ticked_executor::TickedExecutor,
    compiler: mpsc::Sender<CompileRequest>,
) -> Result<()> {
    let image = image::Image::new(mode).await?;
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
    let (epoch, receiver) = watch::channel(Epoch {
        seq: 1,
        head: vec![],
        root: Some(image.root),
    });
    let gate = Arc::new(KernelReadyGate::new(receiver.clone()));
    let (terminate, terminate_rx) = watch::channel(());
    let (constructed, construction) = oneshot::channel();
    let (admit, admitted) = oneshot::channel();
    let server = swarm();
    let mut control = server.behaviour().new_control();
    let generation = kernel::Generation::new(
        prepared,
        kernel::Root::new(image.root, tree),
        EpochGuard {
            issued_seq: 1,
            receiver: receiver.clone(),
        },
        kernel::IdentityState::pending(receiver),
        gate.clone(),
        kernel::Bootstrap::new(
            rpc::NetworkState::from_peer_id(server.local_peer_id().to_bytes()),
            mpsc::channel(1).0,
            Arc::new(ed25519_dalek::SigningKey::from_bytes(&[7; 32])),
            control.clone(),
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
        kernel::Stdio::Closed,
        terminate_rx,
        kernel::LaunchAdmission {
            constructed,
            admitted,
        },
    )?;
    let tasks = LocalTaskScope::enter();
    let mut worker = tokio::task::spawn_local(generation.run());
    construction.await?;
    let _ = admit.send(());
    let protocol = libp2p::StreamProtocol::new(rpc::user_terminal::PROTOCOL);
    let outcome = tokio::select! {
        result = &mut worker => result??,
        _ = async {
            while !gate.is_ready() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {
            ensure!(matches!(mode, "absent" | "exit" | "general" | "images"), "unexpected PID0 readiness");
            // Only a Host with a registered policy can own this protocol.
            ensure!(control.accept(protocol.clone()).is_err() == (mode != "absent"),
                "unexpected user Terminal binding");
            if mode != "absent" {
                exercise_logins(server, mode, &epoch).await?;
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
    tasks.shutdown();
    tasks.wait().await;
    match mode {
        "absent" | "general" | "images" => ensure!(outcome == Outcome::Terminated, "{outcome:?}"),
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
    exercise_modes(&["general", "images"]).await
}

async fn exercise_modes(modes: &[&'static str]) -> Result<()> {
    timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(async {
            let ticked = ticked_executor::TickedExecutor::new();
            let (compile_tx, request_rx) = mpsc::channel(4);
            let (shutdown, shutdown_rx) = watch::channel(());
            let compiler = tokio::task::spawn_blocking(move || {
                CompilationService { request_rx }.run(shutdown_rx)
            });
            for &mode in modes {
                exercise(mode, &ticked, compile_tx.clone())
                    .await
                    .context(mode)?;
            }
            drop(shutdown);
            compiler.await?
        }),
    )
    .await?
}
