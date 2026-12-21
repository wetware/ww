//! Exercise the Host generation with test PID0 and a verified effective FHS.
use super::*;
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

async fn exercise_logins(mut server: Swarm<libp2p_stream::Behaviour>) -> Result<()> {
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

    let (alice_rpc, alice) = connect(&mut control, peer).await?;
    let session = policy_client::login(&alice, peer, 3)
        .await
        .expect("Alice admitted");
    let grant = session.graft_request().send().promise.await?;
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
    let (_epoch, receiver) = watch::channel(Epoch {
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
            ensure!(matches!(mode, "absent" | "exit"), "unexpected PID0 readiness");
            // Only a Host with a registered policy can own this protocol.
            ensure!(control.accept(protocol.clone()).is_err() == (mode == "exit"),
                "unexpected user Terminal binding");
            if mode == "exit" {
                exercise_logins(server).await?;
            } else {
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
        "absent" => ensure!(outcome == Outcome::Terminated, "{outcome:?}"),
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
    timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(async {
            let ticked = ticked_executor::TickedExecutor::new();
            let (compile_tx, request_rx) = mpsc::channel(4);
            let (shutdown, shutdown_rx) = watch::channel(());
            let compiler = tokio::task::spawn_blocking(move || {
                CompilationService { request_rx }.run(shutdown_rx)
            });
            for mode in ["absent", "missing", "invalid", "exit"] {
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
