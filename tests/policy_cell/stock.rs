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

// Drive two signed logins through the actual listener and the installed Cell.
// Alice receives a session. Bob's key triggers policy exit in this fixture.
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
    client.dial(address)?;
    let mut drivers = tokio::task::JoinSet::new();
    drivers.spawn_local(async move { while server.next().await.is_some() {} });
    while !matches!(
        client.select_next_some().await,
        SwarmEvent::ConnectionEstablished { .. }
    ) {}
    drivers.spawn_local(async move { while client.next().await.is_some() {} });

    for seed in [3, 5] {
        let stream = control
            .open_stream(
                peer,
                libp2p::StreamProtocol::new(rpc::user_terminal::PROTOCOL),
            )
            .await?;
        let (reader, writer) = stream.split();
        let network = VatNetwork::new(reader, writer, Side::Client, Default::default());
        let mut system = ManagedRpcSystem::new(Box::new(network), None);
        let terminal = system.bootstrap(Side::Server);
        let mut owner = ManagedRpc::spawn(system);
        if seed == 3 {
            let session = acceptance::login(&terminal, seed)
                .await
                .expect("Alice admitted");
            let grant = session.graft_request().send().promise.await?;
            ensure!(grant.get()?.has_stat());
            let extras = grant.get()?.get_extras()?;
            ensure!(extras.len() == 1 && extras.get(0).get_name()?.to_str()? == "service");
        } else {
            let mut request = terminal.login_request();
            request.get().set_signer(acceptance::signer(seed));
            // Shutdown can disconnect the stream before the denial arrives.
            if let Ok(response) = request.send().promise.await {
                ensure!(!response.get()?.has_session());
            }
        }
        let _ = owner.shutdown_and_join().await?;
    }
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
