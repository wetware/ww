//! End-to-end production discovery capability delivery.
//!
//! Runs the compiled production PID0 and production Survey v1 Cell against the
//! production Host views, actual NetworkState listener/connectivity events,
//! InterfaceManager generations, multicast Topic and DiscoverySink admission.
//! The in-memory filesystem image is disposable; no stock activation occurs.
mod support;
#[path = "support/ticked_executor.rs"]
mod ticked_executor;

use std::{
    collections::HashMap, net::Ipv4Addr, num::NonZeroU32, rc::Rc, sync::Arc, time::Duration,
};

use anyhow::{Context, Result};
use authority::{
    discovery_capnp::{packet, Transport},
    discovery_types::encode_listen_suffix,
    Epoch, EpochGuard, KernelReadyGate,
};
use axum::{extract::Query, http::StatusCode, routing::post, Json, Router};
use capnp::message::ReaderOptions;
use cid::Cid;
use ipfs::HttpClient;
use libp2p::Multiaddr;
use rpc::{
    discovery::ConnectivityView,
    local_tasks::LocalTaskScope,
    topic::datagram::{DatagramPort, DatagramTopic, InterfaceView},
    NetworkState,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use ww::{
    host::{
        discovery::{DiscoverySink, HostDiscoveryConfig, DISCOVERY_DATAGRAM_LIMITS},
        interfaces::{Assignment, Change, Generation, Interface, InterfaceManager, Reconciled},
        Net,
    },
    rpc,
};

const KERNEL_WASM_PATH: &str = "std/kernel/bin/main.wasm";
const DISCOVERY_WASM_PATH: &str = "std/discovery/bin/discovery.wasm";
const PACKET_TIMEOUT: Duration = Duration::from_secs(8);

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

impl Image {
    async fn discovery(discovery: &[u8]) -> Result<Self> {
        let mut blocks = Blocks::default();
        let component = blocks.file(discovery);
        let boot = blocks.node(&[("discovery.wasm", component)], &[8, 1]);
        let (root, _) = blocks.node(&[("boot", boot)], &[8, 1]);
        let sizes = [(component.0.to_string(), discovery.len())];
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

async fn wait_waiter(
    view: &Rc<InterfaceView>,
    connectivity: &Rc<ConnectivityView>,
) -> capnp::Result<()> {
    timeout(PACKET_TIMEOUT, async {
        while !view.has_waiter() || !connectivity.has_waiter() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| capnp::Error::failed("timed out waiting for discovery watchers".into()))?;
    Ok(())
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

async fn exercise(kernel: &[u8], discovery: &[u8]) -> Result<()> {
    let image = Image::discovery(discovery).await?;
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
    let view = InterfaceView::new(guard.clone(), 2.try_into().unwrap());
    let connectivity = ConnectivityView::new(guard.clone());
    let connection_view = connectivity.clone();
    let connection_state = network_state.clone();
    let connection_task = tokio::task::spawn_local(async move {
        ConnectivityView::drive(Rc::downgrade(&connection_view), connection_state).await;
    });

    let mut manager =
        InterfaceManager::new(guard.clone(), 8.try_into().unwrap(), 2.try_into().unwrap());
    let observer = manager.subscribed();
    let grants = manager.grants();
    let (port_tx, mut port_rx) = mpsc::unbounded_channel::<DatagramPort>();
    let mut start = |generation: Arc<Generation>| {
        let grants = grants.clone();
        let view = view.clone();
        let state = network_state.clone();
        let dialer = dialer.clone();
        let port_tx = port_tx.clone();
        let epoch = guard.clone();
        async move {
            let topic = match DatagramTopic::new(
                "discovery",
                HostDiscoveryConfig::default().endpoint,
                epoch,
                DISCOVERY_DATAGRAM_LIMITS,
            ) {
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

    let host = support::filesystem_resources();
    let ownership = support::filesystem_ownership();
    let tree = Arc::new(cell::vfs::CidTree::new(
        image.root,
        image.backend.clone(),
        image.staging.path().to_owned(),
        host.clone(),
        ownership.test_scope().clone(),
    ));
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
    let extras = rpc::NamedCapabilities::try_from_pairs([
        ("discovery.interfaces", view.client().client),
        ("discovery.connectivity", connectivity.client().client),
    ])?;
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
        runtime,
        extras,
        Vec::new(),
        guard.issued_seq,
        scope_rx,
    );
    let mut worker = tokio::task::spawn_local(async move { pid0.run_status_borrowed(|| {}).await });
    wait_waiter(&view, &connectivity).await?;

    // Publish the first observed generation. The production Cell must receive
    // the pair of grants through PID0 and solicit on the Topic.
    let first = row(7, Ipv4Addr::new(192, 0, 2, 1));
    let scan = manager.begin_scan(&observer).unwrap();
    assert_eq!(
        manager.reconcile(scan, &[first], &mut start),
        Reconciled::Current
    );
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
    // Wait for an active retry advertising the listener-only update. Earlier
    // retries may already have been queued before the metadata refresh arrived.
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
    timeout(PACKET_TIMEOUT, async {
        while !connectivity.connected()? {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, capnp::Error>(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("connectivity view did not observe Host event"))??;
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
    manager.observe(&observer, Change::Link(first.interface.index));
    let (_, joined) = timeout(PACKET_TIMEOUT, manager.next_exit())
        .await
        .context("retired generation did not join")?;
    joined.context("retired generation task failed")?;
    assert!(old_port.check().is_err(), "retired Topic remained usable");
    assert!(old_port.try_recv().is_err());
    let scan = manager.begin_scan(&observer).unwrap();
    assert_eq!(
        manager.reconcile(scan, &[first], &mut start),
        Reconciled::Current
    );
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
    assert!(view.client().watch_request().send().promise.await.is_err());
    assert!(connectivity
        .client()
        .watch_request()
        .send()
        .promise
        .await
        .is_err());
    let outcome = timeout(Duration::from_secs(30), &mut worker)
        .await
        .context("PID0 did not exit after epoch retirement")??;
    assert!(
        outcome.is_err() || outcome.unwrap() != 0,
        "PID0 exited successfully after discovery epoch retirement"
    );
    assert!(new_port.check().is_err());

    manager.shutdown().await?;
    drop(view);
    drop(connectivity);
    let _ = timeout(PACKET_TIMEOUT, connection_task).await?;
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
    if !std::path::Path::new(KERNEL_WASM_PATH).exists()
        || !std::path::Path::new(DISCOVERY_WASM_PATH).exists()
    {
        eprintln!(
            "skipping: build {KERNEL_WASM_PATH} and {DISCOVERY_WASM_PATH} with `make std discovery-cell`"
        );
        return Ok(());
    }
    let kernel = std::fs::read(KERNEL_WASM_PATH)?;
    let discovery = std::fs::read(DISCOVERY_WASM_PATH)?;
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
