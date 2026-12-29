//! End-to-end production discovery capability delivery.
//!
//! Runs the compiled production PID0 and production Survey v1 Cell against the
//! production HostDiscovery runtime, actual NetworkState listener/connectivity
//! events, InterfaceManager generations, an in-memory DatagramTopic and the
//! production DiscoverySink wired through serve_host. The qualification seam
//! replaces the OS observer and multicast socket/Topic driver with
//! deterministic interface assignments while retaining HostDiscovery views,
//! connectivity, extras, epoch and shutdown lifecycle. Native CandidateSink
//! admission and stock QUIC dialing are covered separately. The in-memory
//! filesystem image is disposable and no stock activation occurs.
mod support;
#[path = "support/ticked_executor.rs"]
mod ticked_executor;

use std::{
    collections::HashMap, net::Ipv4Addr, num::NonZeroU32, rc::Rc, sync::Arc, time::Duration,
};

use anyhow::{Context, Result};
use authority::{
    discovery_capnp::{connectivity, interfaces, packet, Transport},
    discovery_types::encode_listen_suffix,
    Epoch, EpochGuard, KernelReadyGate,
};
use axum::{extract::Query, http::StatusCode, routing::post, Json, Router};
use capnp::message::ReaderOptions;
use cid::Cid;
use ipfs::HttpClient;
use libp2p::Multiaddr;
use rpc::{
    local_tasks::LocalTaskScope,
    topic::datagram::{DatagramPort, DatagramTopic},
    NetworkState,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use ww::{
    host::{
        discovery::{
            discovery_component_present, DiscoverySink, HostDiscovery, HostDiscoveryActivation,
            HostDiscoveryConfig,
        },
        interfaces::{Assignment, Change, Generation, Interface, Reconciled},
        Net,
    },
    rpc,
};

const KERNEL_WASM_PATH: &str = "std/kernel/bin/main.wasm";
const DISCOVERY_WASM_PATH: &str = "std/discovery/bin/discovery.wasm";
const PACKET_TIMEOUT: Duration = Duration::from_secs(8);

fn required_artifact(path: &str) -> Result<Vec<u8>> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("required WASM artifact {path} is missing; run `make std`"))?;
    anyhow::ensure!(!bytes.is_empty(), "required WASM artifact {path} is empty");
    Ok(bytes)
}

fn required_artifacts() -> Result<(Vec<u8>, Vec<u8>)> {
    Ok((
        required_artifact(KERNEL_WASM_PATH)?,
        required_artifact(DISCOVERY_WASM_PATH)?,
    ))
}

#[derive(Default)]
struct Blocks(HashMap<String, Vec<u8>>);

type Link = (Cid, usize);

fn varint(mut n: usize, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push((n as u8) | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

fn field(tag: u8, data: &[u8], out: &mut Vec<u8>) {
    out.push(tag);
    varint(data.len(), out);
    out.extend(data);
}

impl Blocks {
    fn insert(&mut self, codec: u64, bytes: Vec<u8>) -> Cid {
        let hash = cid::multihash::Multihash::wrap(0x12, &Sha256::digest(&bytes)).unwrap();
        let cid = Cid::new_v1(codec, hash);
        self.0.insert(cid.to_string(), bytes);
        cid
    }

    fn node(&mut self, links: &[(&str, Link)], data: &[u8]) -> Link {
        let mut bytes = vec![];
        let mut children = 0;
        for (name, (cid, size)) in links {
            let mut link = vec![];
            field(10, &cid.to_bytes(), &mut link);
            if !name.is_empty() {
                field(18, name.as_bytes(), &mut link);
            }
            link.push(24);
            varint(*size, &mut link);
            field(18, &link, &mut bytes);
            children += size;
        }
        field(10, data, &mut bytes);
        let size = children + bytes.len();
        (self.insert(0x70, bytes), size)
    }

    fn file(&mut self, bytes: &[u8]) -> Link {
        let mut data = vec![8, 2, 24];
        varint(bytes.len(), &mut data);
        let mut links = vec![];
        for chunk in bytes.chunks(256 * 1024) {
            data.push(32);
            varint(chunk.len(), &mut data);
            links.push(("", (self.insert(0x55, chunk.to_vec()), chunk.len())));
        }
        self.node(&links, &data)
    }
}

struct Image {
    root: Cid,
    backend: HttpClient,
    staging: tempfile::TempDir,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for Image {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[derive(Deserialize)]
struct Request {
    arg: String,
}

enum DiscoveryEntry<'a> {
    File(&'a [u8]),
    Directory,
}

impl Image {
    async fn root(discovery: Option<DiscoveryEntry<'_>>) -> Result<Self> {
        let mut blocks = Blocks::default();
        let mut sizes = Vec::new();
        let root = match discovery {
            Some(DiscoveryEntry::File(discovery)) => {
                let component = blocks.file(discovery);
                let boot = blocks.node(&[("discovery.wasm", component)], &[8, 1]);
                sizes.push((component.0.to_string(), discovery.len()));
                blocks.node(&[("boot", boot)], &[8, 1])
            }
            Some(DiscoveryEntry::Directory) => {
                let directory = blocks.node(&[], &[8, 1]);
                let boot = blocks.node(&[("discovery.wasm", directory)], &[8, 1]);
                blocks.node(&[("boot", boot)], &[8, 1])
            }
            None => blocks.node(&[], &[8, 1]),
        };
        let (root, _) = root;
        let blocks = std::sync::Arc::new(blocks.0);
        let routes = Router::new()
            .route(
                "/api/v0/block/get",
                post(move |Query(req): Query<Request>| async move {
                    blocks.get(&req.arg).cloned().ok_or(StatusCode::NOT_FOUND)
                }),
            )
            .route(
                "/api/v0/files/stat",
                post(move |Query(req): Query<Request>| async move {
                    let cid = req.arg.trim_start_matches("/ipfs/");
                    let (_, size) = sizes
                        .iter()
                        .find(|(id, _)| id == cid)
                        .ok_or(StatusCode::NOT_FOUND)?;
                    Ok::<_, StatusCode>(Json(
                        serde_json::json!({"Hash":cid, "Type":"file", "Size":size}),
                    ))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let backend = HttpClient::new(format!("http://{}", listener.local_addr()?));
        let server = tokio::spawn(async move { axum::serve(listener, routes).await });
        Ok(Self {
            root,
            backend,
            staging: tempfile::tempdir()?,
            server,
        })
    }
}

fn tcp(port: u16) -> Vec<u8> {
    encode_listen_suffix(Transport::Tcp, port).unwrap()
}

fn quic(port: u16) -> Vec<u8> {
    encode_listen_suffix(Transport::QuicV1, port).unwrap()
}

struct WirePacket {
    request: bool,
    distance: u8,
    origin: u32,
    advertisement: Option<(Vec<u8>, Vec<Vec<u8>>)>,
}

fn decode_packet(bytes: &[u8]) -> capnp::Result<WirePacket> {
    let mut input = bytes;
    let mut options = ReaderOptions::new();
    options.traversal_limit_in_words(Some(128));
    options.nesting_limit(4);
    let message = capnp::serialize_packed::read_message(&mut input, options)
        .map_err(|_| capnp::Error::failed("malformed packed discovery packet".into()))?;
    if !input.is_empty() {
        return Err(capnp::Error::failed(
            "trailing discovery packet bytes".into(),
        ));
    }
    let root = message.get_root::<packet::Reader>()?;
    let advertisement = if root.has_advertisement() {
        let advertisement = root.get_advertisement()?;
        let mut transports = Vec::new();
        for suffix in advertisement.get_transports()? {
            transports.push(suffix?.to_vec());
        }
        Some((advertisement.get_peer_id()?.to_vec(), transports))
    } else {
        None
    };
    Ok(WirePacket {
        request: root.get_request(),
        distance: root.get_distance(),
        origin: root.get_origin(),
        advertisement,
    })
}

async fn recv_packet(port: &DatagramPort) -> capnp::Result<WirePacket> {
    let (destination, bytes) = timeout(PACKET_TIMEOUT, port.recv())
        .await
        .map_err(|_| capnp::Error::failed("timed out waiting for Survey publication".into()))??;
    assert_eq!(destination, HostDiscoveryConfig::default().endpoint);
    decode_packet(&bytes)
}

fn row(index: u32, local: Ipv4Addr) -> Assignment {
    Assignment {
        interface: Interface {
            index: NonZeroU32::new(index).unwrap(),
            local,
            prefix_len: 24,
        },
        eligible: true,
    }
}

enum DriverCommand {
    Reconcile(Assignment),
    Retire {
        index: NonZeroU32,
        done: oneshot::Sender<bool>,
    },
}

async fn exercise(kernel: &[u8], discovery: &[u8]) -> Result<()> {
    let image = Image::root(Some(DiscoveryEntry::File(discovery))).await?;
    let signing_key = Arc::new(ed25519_dalek::SigningKey::from_bytes(&[9; 32]));
    let keypair = ww::keys::to_libp2p(&signing_key)?;
    let peer_id = keypair.public().to_peer_id();
    let net = Net::new(vec![], keypair, None, vec![])?;
    let local_peer_id = net.local_peer_id();
    assert_eq!(local_peer_id, peer_id);
    let dialer = net.discovery_dialer();
    let stream_control = net.stream_control();
    let network_state = NetworkState::from_peer_id(peer_id.to_bytes());
    let (swarm_cmd_tx, swarm_cmd_rx) = mpsc::channel(1);
    let net_state = network_state.clone();
    let net_task = tokio::task::spawn_local(async move {
        let result = net.run(net_state, swarm_cmd_rx).await;
        if let Err(error) = result {
            eprintln!("test Host swarm exited: {error:#}");
        }
    });

    assert!(
        network_state
            .add_listen_addr("/ip4/192.0.2.1/tcp/2025".parse::<Multiaddr>()?.to_vec())
            .await
    );
    assert!(
        network_state
            .add_listen_addr(
                "/ip4/0.0.0.0/udp/2026/quic-v1"
                    .parse::<Multiaddr>()?
                    .to_vec()
            )
            .await
    );

    let (epochs, epoch_rx) = watch::channel(Epoch {
        seq: 1,
        head: vec![],
        root: Some(image.root),
    });
    let guard = EpochGuard {
        issued_seq: 1,
        receiver: epoch_rx.clone(),
    };
    let gate = Arc::new(KernelReadyGate::new(epoch_rx.clone()));
    let ticked = ticked_executor::TickedExecutor::new();
    let host = support::filesystem_resources();
    let ownership = support::filesystem_ownership();
    let tree = Arc::new(cell::vfs::CidTree::new(
        image.root,
        image.backend.clone(),
        image.staging.path().to_owned(),
        host.clone(),
        ownership.test_scope().clone(),
    ));
    assert!(discovery_component_present(&tree).await?);

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let (port_tx, mut port_rx) = mpsc::unbounded_channel::<DatagramPort>();
    let driver_epoch = guard.clone();
    let runtime = HostDiscovery::start_with_driver(
        guard.clone(),
        network_state.clone(),
        dialer.clone(),
        HostDiscoveryConfig::default(),
        move |mut manager, stop, view, state, endpoint, limits, dialer, local_peer_id| {
            let epoch = driver_epoch;
            async move {
                let observer = manager.subscribed();
                let grants = manager.grants();
                let mut start = |generation: Arc<Generation>| {
                    let grants = grants.clone();
                    let view = view.clone();
                    let state = state.clone();
                    let dialer = dialer.clone();
                    let port_tx = port_tx.clone();
                    let epoch = epoch.clone();
                    async move {
                        let topic = match DatagramTopic::new("discovery", endpoint, epoch, limits) {
                            Ok(topic) => topic,
                            Err(error) => {
                                eprintln!("test Datagram Topic failed: {error}");
                                return;
                            }
                        };
                        let _ = port_tx.send(topic.port());
                        let sink = Rc::new(DiscoverySink::new(
                            generation.clone(),
                            local_peer_id,
                            dialer,
                        ));
                        if let Err(error) = grants
                            .serve_host(generation, view, &topic, sink, &state)
                            .await
                        {
                            eprintln!("test serve_host exited: {error}");
                        }
                        let _ = topic.shutdown().await;
                    }
                };
                loop {
                    tokio::select! {
                        _ = stop.cancelled() => break,
                        command = cmd_rx.recv() => match command {
                            Some(DriverCommand::Reconcile(row)) => {
                                let Some(scan) = manager.begin_scan(&observer) else { continue };
                                assert_eq!(
                                    manager.reconcile(scan, &[row], &mut start),
                                    Reconciled::Current
                                );
                            }
                            Some(DriverCommand::Retire { index, done }) => {
                                manager.observe(&observer, Change::Link(index));
                                let (_, result) = manager.next_exit().await;
                                let _ = done.send(result.is_ok());
                            }
                            None => break,
                        }
                    }
                }
                if let Err(error) = manager.shutdown().await {
                    eprintln!("test interface manager shutdown failed: {error}");
                }
            }
        },
    )?;
    let extras = runtime.named_capabilities()?;
    assert_eq!(extras.len(), 2);
    let names: Vec<_> = extras.iter().map(|entry| entry.name()).collect();
    assert_eq!(names, ["discovery.interfaces", "discovery.connectivity"]);
    let retained_interfaces = interfaces::Client {
        client: extras
            .iter()
            .find(|entry| entry.name() == "discovery.interfaces")
            .unwrap()
            .capability()
            .clone(),
    };
    let retained_connectivity = connectivity::Client {
        client: extras
            .iter()
            .find(|entry| entry.name() == "discovery.connectivity")
            .unwrap()
            .capability()
            .clone(),
    };

    let cache = cache::PinsetCache::new(
        Arc::new(ww::deployment::RetainedPinner::new(image.backend.clone())),
        1024,
        host.clone(),
    )
    .await?;
    let (builder, mut handles) = cell::Builder::kernel(
        cell::Program::Bytes(kernel.to_vec()),
        tokio::io::empty(),
        tokio::io::sink(),
        tokio::io::stderr(),
        tree,
        gate.clone(),
        ownership,
    );
    let filesystem = builder.filesystem_completion();
    let mut pid0 = builder
        .with_runtime_engine(ticked.runtime_engine())
        .with_cache(cache::CacheMode::Shared(Arc::new(cache)))
        .with_env(vec![
            "PATH=/bin".to_string(),
            format!("WW_ROOT=/ipfs/{}", image.root),
            format!("WW_DISCOVER={}", HostDiscoveryConfig::default().endpoint),
        ])
        .build()
        .await?;
    let (reader, writer) = handles
        .take_host_split()
        .context("missing PID0 transport")?;
    let runtime_client = ww::launcher::create_runtime_client(
        false,
        guard.clone(),
        ticked.runtime_engine(),
        None,
        rpc::CachePolicy::Shared,
        host,
    );
    let (_scope, scope_rx) = watch::channel(());
    let mut rpc = rpc::graft::build_kernel_membrane_rpc(
        reader,
        writer,
        network_state.clone(),
        swarm_cmd_tx,
        epoch_rx,
        gate.clone(),
        Some(signing_key),
        stream_control,
        None,
        runtime_client,
        extras,
        Vec::new(),
        guard.issued_seq,
        scope_rx,
    );
    let mut worker = tokio::task::spawn_local(async move { pid0.run_status_borrowed(|| {}).await });

    // Publish the first observed generation. The production Cell must receive
    // the pair of grants through PID0 and solicit on the Topic.
    let first = row(7, Ipv4Addr::new(192, 0, 2, 1));
    cmd_tx.send(DriverCommand::Reconcile(first))?;
    let old_port = timeout(PACKET_TIMEOUT, port_rx.recv())
        .await
        .context("first generation did not open a Topic")?
        .context("first Topic sender closed")?;
    let initial = recv_packet(&old_port).await?;
    assert!(initial.request);
    assert_eq!(initial.distance, 32);
    let (origin, peer, mut transports) = initial
        .advertisement
        .as_ref()
        .map(|(peer, transports)| (initial.origin, peer.clone(), transports.clone()))
        .context("active solicitation omitted advertisement")?;
    assert_eq!(peer, peer_id.to_bytes());
    transports.sort();
    assert_eq!(transports, sorted(vec![tcp(2025), quic(2026)]));

    // A real Host listener event refreshes metadata without replacing the
    // generation, grant pair or Cell subscription.
    assert!(
        network_state
            .add_listen_addr("/ip4/0.0.0.0/tcp/2027".parse::<Multiaddr>()?.to_vec())
            .await
    );
    let updated = sorted(vec![tcp(2025), tcp(2027), quic(2026)]);
    timeout(PACKET_TIMEOUT, async {
        loop {
            let solicitation = recv_packet(&old_port).await?;
            if solicitation.request {
                if let Some((_, transports)) = &solicitation.advertisement {
                    if sorted(transports.clone()) == updated {
                        break Ok::<_, capnp::Error>(());
                    }
                }
            }
        }
    })
    .await
    .context("timed out waiting for refreshed listener metadata")??;

    // The actual Host connectivity event producer drives ConnectivityView and
    // the production Cell. Passive mode stops active retries.
    network_state.set_connected_compatible(true);
    tokio::time::sleep(Duration::from_millis(150)).await;
    while old_port.try_recv()?.is_some() {}
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        old_port.try_recv()?.is_none(),
        "passive discovery continued active retries"
    );

    // Returning to active solicits immediately with the refreshed suffixes.
    network_state.set_connected_compatible(false);
    let resumed = recv_packet(&old_port).await?;
    assert!(resumed.request);
    let resumed_peer = resumed
        .advertisement
        .as_ref()
        .map(|(peer, transports)| (peer.clone(), transports.clone()))
        .context("resumed solicitation omitted advertisement")?;
    assert_eq!(resumed_peer.0, peer_id.to_bytes());
    assert_eq!(
        sorted(resumed_peer.1),
        updated,
        "Cell did not observe listener metadata update through PID0"
    );
    assert_eq!(resumed.origin, origin);

    // Retiring the generation revokes its grants immediately. A fresh
    // generation at the same interface index gets a new key.
    let (done, done_rx) = oneshot::channel();
    cmd_tx.send(DriverCommand::Retire {
        index: first.interface.index,
        done,
    })?;
    assert!(
        timeout(PACKET_TIMEOUT, done_rx)
            .await
            .context("retired generation did not join")??,
        "retired generation task failed"
    );
    assert!(old_port.check().is_err(), "retired Topic remained usable");
    assert!(old_port.try_recv().is_err());
    cmd_tx.send(DriverCommand::Reconcile(first))?;
    let new_port = timeout(PACKET_TIMEOUT, port_rx.recv())
        .await
        .context("replacement generation did not open a Topic")?
        .context("replacement Topic sender closed")?;
    let fresh = recv_packet(&new_port).await?;
    assert!(fresh.request);
    assert_eq!(
        sorted(
            fresh
                .advertisement
                .as_ref()
                .context("replacement omitted advertisement")?
                .1
                .clone()
        ),
        updated
    );

    // Epoch retirement revokes the capability clients, stops the production
    // Cell and lets PID0 exit. No retained grant survives retirement.
    epochs.send_modify(|epoch| epoch.seq += 1);
    let mut view_call = retained_interfaces.watch_request();
    view_call.get().set_after(0);
    assert!(view_call.send().promise.await.is_err());
    let mut conn_call = retained_connectivity.watch_request();
    conn_call.get().set_after(0);
    assert!(conn_call.send().promise.await.is_err());
    let outcome = timeout(Duration::from_secs(30), &mut worker)
        .await
        .context("PID0 did not exit after epoch retirement")??;
    assert!(
        outcome.is_err() || outcome.unwrap() != 0,
        "PID0 exited successfully after discovery epoch retirement"
    );
    assert!(new_port.check().is_err());

    runtime.shutdown().await;
    drop(cmd_tx);
    let _ = rpc.shutdown_and_join().await?;
    filesystem.wait().await?;
    net_task.abort();
    let _ = net_task.await;
    Ok(())
}

fn sorted(mut values: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    values.sort();
    values
}

#[tokio::test(flavor = "current_thread")]
async fn production_pid0_delivers_host_discovery_to_survey_cell() -> Result<()> {
    let (kernel, discovery) = required_artifacts()?;
    let tasks = LocalTaskScope::enter();
    let result = timeout(
        Duration::from_secs(120),
        tokio::task::LocalSet::new().run_until(exercise(&kernel, &discovery)),
    )
    .await
    .context("discovery delivery qualification timed out")?;
    tasks.shutdown();
    tasks.wait().await;
    result
}

#[tokio::test(flavor = "current_thread")]
async fn component_presence_tracks_discovery_entry_for_opt_out_ordering() -> Result<()> {
    let present = Image::root(Some(DiscoveryEntry::File(b"component"))).await?;
    let backend = present.backend.clone();
    let staging = present.staging.path().to_owned();
    let host = support::filesystem_resources();
    let ownership = support::filesystem_ownership();
    let tree = Arc::new(cell::vfs::CidTree::new(
        present.root,
        backend,
        staging,
        host.clone(),
        ownership.test_scope().clone(),
    ));
    assert!(discovery_component_present(&tree).await?);
    let selected = HostDiscoveryActivation::resolve(&tree, Some("239.1.2.3:1234")).await?;
    assert!(matches!(
        selected,
        HostDiscoveryActivation::Multicast(config)
            if config.endpoint == "239.1.2.3:1234".parse().unwrap()
    ));
    assert_eq!(selected.discovery_env().as_deref(), Some("239.1.2.3:1234"));
    let disabled = HostDiscoveryActivation::resolve(&tree, Some("off")).await?;
    assert!(matches!(disabled, HostDiscoveryActivation::Disabled));
    assert_eq!(disabled.discovery_env().as_deref(), Some("off"));
    assert!(HostDiscoveryActivation::resolve(&tree, Some("invalid"))
        .await
        .is_err());
    drop(tree);
    drop(present);

    let absent = Image::root(None).await?;
    let tree = Arc::new(cell::vfs::CidTree::new(
        absent.root,
        absent.backend.clone(),
        absent.staging.path().to_owned(),
        host,
        ownership.test_scope().clone(),
    ));
    assert!(!discovery_component_present(&tree).await?);
    let absent_activation = HostDiscoveryActivation::resolve(&tree, Some("invalid")).await?;
    assert!(matches!(absent_activation, HostDiscoveryActivation::Absent));
    drop(tree);
    drop(absent);

    let directory = Image::root(Some(DiscoveryEntry::Directory)).await?;
    let directory_ownership = support::filesystem_ownership();
    let tree = Arc::new(cell::vfs::CidTree::new(
        directory.root,
        directory.backend.clone(),
        directory.staging.path().to_owned(),
        support::filesystem_resources(),
        directory_ownership.test_scope().clone(),
    ));
    assert!(discovery_component_present(&tree).await?);
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn production_pid0_opt_out_skips_discovery_without_extras() -> Result<()> {
    let (kernel, _discovery) = required_artifacts()?;
    let tasks = LocalTaskScope::enter();
    let result = timeout(
        Duration::from_secs(120),
        tokio::task::LocalSet::new().run_until(async {
            // A directory at the component path is invalid, but explicit
            // opt-out must disable launch before opening or validating it.
            let image = Image::root(Some(DiscoveryEntry::Directory)).await?;
            let activation =
                ww::host::discovery::HostDiscoveryActivation::for_value(true, Some("off"))?;
            assert!(activation.config().is_none());
            let discover = activation.discovery_env().expect("off is forwarded");
            assert_eq!(discover, "off");

            let signing_key = Arc::new(ed25519_dalek::SigningKey::from_bytes(&[11; 32]));
            let peer_id = ww::keys::to_libp2p(&signing_key)?.public().to_peer_id();
            let network_state = NetworkState::from_peer_id(peer_id.to_bytes());
            let (epochs, epoch_rx) = watch::channel(Epoch {
                seq: 1,
                head: vec![],
                root: Some(image.root),
            });
            let _epochs = epochs;
            let guard = EpochGuard {
                issued_seq: 1,
                receiver: epoch_rx.clone(),
            };
            let gate = Arc::new(KernelReadyGate::new(epoch_rx.clone()));
            let ticked = ticked_executor::TickedExecutor::new();
            let host = support::filesystem_resources();
            let ownership = support::filesystem_ownership();
            let tree = Arc::new(cell::vfs::CidTree::new(
                image.root,
                image.backend.clone(),
                image.staging.path().to_owned(),
                host.clone(),
                ownership.test_scope().clone(),
            ));
            assert!(discovery_component_present(&tree).await?);
            let cache = cache::PinsetCache::new(
                Arc::new(ww::deployment::RetainedPinner::new(image.backend.clone())),
                1024,
                host.clone(),
            )
            .await?;
            let (builder, mut handles) = cell::Builder::kernel(
                cell::Program::Bytes(kernel),
                tokio::io::empty(),
                tokio::io::sink(),
                tokio::io::stderr(),
                tree,
                gate.clone(),
                ownership,
            );
            let filesystem = builder.filesystem_completion();
            let mut pid0 = builder
                .with_runtime_engine(ticked.runtime_engine())
                .with_cache(cache::CacheMode::Shared(Arc::new(cache)))
                .with_env(vec![
                    "PATH=/bin".to_string(),
                    format!("WW_ROOT=/ipfs/{}", image.root),
                    format!("WW_DISCOVER={discover}"),
                ])
                .build()
                .await?;
            let (reader, writer) = handles
                .take_host_split()
                .context("missing PID0 transport")?;
            let runtime = ww::launcher::create_runtime_client(
                false,
                guard.clone(),
                ticked.runtime_engine(),
                None,
                rpc::CachePolicy::Shared,
                host,
            );
            let (_scope, scope_rx) = watch::channel(());
            let mut rpc = rpc::graft::build_kernel_membrane_rpc(
                reader,
                writer,
                network_state,
                mpsc::channel(1).0,
                epoch_rx,
                gate.clone(),
                Some(signing_key),
                libp2p_stream::Behaviour::new().new_control(),
                None,
                runtime,
                rpc::NamedCapabilities::default(),
                Vec::new(),
                guard.issued_seq,
                scope_rx,
            );
            let (initialized_tx, initialized_rx) = oneshot::channel();
            let worker = tokio::task::spawn_local(async move {
                pid0.run_status_borrowed(|| {
                    let _ = initialized_tx.send(());
                })
                .await
            });
            // Opt-out must disable discovery launch before the invalid
            // component is opened: PID0 initializes normally and commits
            // readiness. A daemon PID0 then stays alive, so stop the test
            // worker the same way a generation teardown stops a guest.
            timeout(Duration::from_secs(30), initialized_rx)
                .await
                .context("PID0 did not initialize with discovery opted out")?
                .context("PID0 initialization signal was dropped")?;
            assert!(gate.is_ready(), "opt-out PID0 did not commit readiness");
            worker.abort();
            // The daemon PID0 must still be running when the test stops it;
            // a completed worker would mean PID0 exited on its own.
            match worker.await {
                Ok(Ok(status)) => {
                    panic!("PID0 exited with status {status} before the test stopped it")
                }
                Ok(Err(error)) => {
                    panic!("PID0 failed before the test stopped it: {error}")
                }
                Err(error) => assert!(
                    error.is_cancelled(),
                    "PID0 worker failed before the test stopped it: {error}"
                ),
            }
            let _ = rpc.shutdown_and_join().await?;
            filesystem.wait().await?;
            Ok::<_, anyhow::Error>(())
        }),
    )
    .await
    .context("discovery opt-out qualification timed out")?;
    tasks.shutdown();
    tasks.wait().await;
    result
}
