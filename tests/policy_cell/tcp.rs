//! Production TCP and QUIC on loopback with an isolated policy Cell.
use super::*;
use futures::{future::try_join_all, AsyncWriteExt};
use libp2p::{swarm::DialError, Multiaddr, PeerId};
use libp2p_stream::Control;
use std::time::Instant;
use ww::services::{SwarmService, SwarmServiceParams};

#[path = "../../src/cli/client_transport.rs"]
mod cli;

const BURST: usize = 48;
const APPLICATION_PENDING: usize = 2 * ww::host::PENDING_PER_REGISTRATION - 1;
// Keep this independent of the pending application stream bound.
const PENDING_CONNECTIONS: usize = 16;

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn tcp_inbound_stream_admission() -> Result<()> {
    run_host("/ip4/127.0.0.1/tcp/0", false).await
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn sustained_stream_contention() -> Result<()> {
    for listen in ["/ip4/127.0.0.1/tcp/0", "/ip4/127.0.0.1/udp/0/quic-v1"] {
        run_host(listen, true).await.with_context(|| listen)?;
    }
    Ok(())
}

async fn run_host(listen: &'static str, contention: bool) -> Result<()> {
    with_compiler(async |ticked, compiler| {
        let image = image::Image::new("rotated").await?;
        let keypair = libp2p::identity::Keypair::generate_ed25519();
        let peer = keypair.public().to_peer_id();
        let (_commands, cmd_rx) = mpsc::channel(4);
        let (ready_tx, ready) = oneshot::channel();
        let (shutdown, shutdown_rx) = watch::channel(());
        let swarm = SwarmService {
            params: SwarmServiceParams {
                keypair,
                listen: vec![listen.parse()?],
                kubo_bootstrap: None,
                kubo_peers: vec![],
            },
            cmd_rx,
            ready_tx,
            network_state: rpc::NetworkState::from_peer_id(peer.to_bytes()),
        };
        let output = tempfile::NamedTempFile::new()?;
        let writer = std::sync::Mutex::new(output.reopen()?);
        let service = tokio::task::spawn_blocking(move || {
            let logs = tracing_subscriber::fmt()
                .json()
                .with_env_filter("ww::host=warn")
                .with_writer(writer)
                .finish();
            tracing::subscriber::with_default(logs, || swarm.run(shutdown_rx))
        });
        let init = ready.await??;
        let address = Multiaddr::try_from(init.network_state.wait_for_listen_addr().await)?;
        let bound = address.to_string();
        if listen.ends_with("/quic-v1") {
            ensure!(bound.starts_with("/ip4/127.0.0.1/udp/") && bound.ends_with("/quic-v1"));
        } else {
            ensure!(bound.starts_with("/ip4/127.0.0.1/tcp/"));
        }
        let host = Host::with_network(&image, init.network_state, init.stream_control);
        let tasks = LocalTaskScope::enter();
        let mut running = host.start(&image, ticked, compiler).await?;
        tokio::select! {
            outcome = &mut running.worker => anyhow::bail!("PID0 stopped before readiness: {:?}",outcome??),
            _ = wait_ready(&host.gate) => {}
        }

        let mut dial_errors = 0;
        if contention {
            ensure!(rpc::inbound_connection_budget().capacity() == rpc::DEFAULT_MAX_INBOUND_CONNECTIONS,
                "contention qualification requires the default live connection ceiling");
            timeout(Duration::from_secs(30), contend(&host, peer, &address)).await??;
        } else {
            for (schedule, n) in [
                (Schedule::Staged, BURST),
                (Schedule::Established, BURST),
                (Schedule::Fresh, 12),
                (Schedule::Fresh, BURST),
            ] {
                dial_errors += burst(&host, peer, &address, schedule, n).await
                    .with_context(|| format!("{schedule:?} clients={n}"))?;
            }
        }
        running.terminate.send(())?;
        ensure!(running.worker.await?? == Outcome::Terminated);
        tasks.shutdown();
        tasks.wait().await;
        shutdown.send(())?;
        service.await??;
        // The Host flushes the last deltas at shutdown. Every failed dial must
        // have a matching connection-limit event in this isolated fixture.
        let mut limited = 0;
        let mut discarded = std::collections::BTreeMap::new();
        for line in std::fs::read_to_string(output.path())?.lines() {
            let event: serde_json::Value = serde_json::from_str(line)?;
            let fields = &event["fields"];
            let Some(code) = fields["event_code"].as_u64() else {continue};
            if code == rpc::observability::EventCode::InboundConnectionLimited as u64 {
                ensure!(fields["capacity"] == PENDING_CONNECTIONS);
                limited += fields["count"].as_u64().context("missing count")?;
            } else if (116..=120).contains(&code) || code == 122 || code == 123 {
                *discarded.entry(code).or_insert(0) += fields["count"].as_u64().context("missing count")?;
            }
        }
        println!("dial_errors={dial_errors} host_connection_limited={limited}");
        ensure!(limited == dial_errors as u64);
        // Include all periodic samples and the final flush. An eviction must
        // be reported once, even if its listener or connection later closes.
        let totals = host.control.inbound_stats();
        ensure!(totals.pending == 0 && totals.evicted > 0);
        ensure!(totals.accepted == totals.delivered + totals.expired + totals.closed + totals.evicted);
        for (code, count) in [
            (116, totals.registration_full),
            (117, totals.aggregate_full),
            (118, totals.expired),
            (119, totals.closed),
            (120, totals.stale),
            (122, totals.evicted),
            (123, totals.reserved_full),
        ] {
            ensure!(discarded.get(&code).copied().unwrap_or(0) == count,
                "event {code} disagrees with Host counters: {discarded:?} {totals:?}");
        }
        if contention {
            return Ok(());
        }
        let share = (APPLICATION_PENDING / 3) as u64;
        let remaining = (APPLICATION_PENDING as u64 - share) / 2;
        ensure!(discarded == [(116, 1), (118, remaining), (119, remaining + share), (122, share), (123, 2)].into(), "{discarded:?}");
        Ok(())
    }).await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Schedule {
    Staged,      // Establish connections and open Terminal streams serially.
    Established, // Establish connections serially, then open streams together.
    Fresh,       // Dial together, then open one stream per successful dial.
}

async fn burst(
    host: &Host,
    peer: PeerId,
    address: &Multiaddr,
    schedule: Schedule,
    n: usize,
) -> Result<usize> {
    let before = host.control.inbound_stats();
    let mut drivers = tokio::task::JoinSet::new();
    let mut clients = Vec::new();
    let mut attach = |mut client: Swarm<libp2p_stream::Behaviour>| {
        clients.push(client.behaviour().new_control());
        drivers.spawn_local(async move { while client.next().await.is_some() {} });
    };
    let dial_start = Instant::now();
    if schedule == Schedule::Fresh {
        let attempts = (0..n).map(|_| cli::dial(address.clone(), peer));
        for result in timeout(cli::SETUP_TIMEOUT, futures::future::join_all(attempts)).await? {
            match result {
                Ok(client) => attach(client),
                // The production Host allows 16 pending inbound connections.
                // A transport error alone cannot identify the Host's reason.
                Err(e)
                    if n > PENDING_CONNECTIONS
                        && matches!(
                            e.downcast_ref::<DialError>(),
                            Some(DialError::Transport(_))
                        ) => {}
                Err(e) => return Err(e),
            }
        }
    } else {
        for _ in 0..n {
            attach(timeout(cli::SETUP_TIMEOUT, cli::dial(address.clone(), peer)).await??);
        }
    }
    let count = clients.len();
    println!(
        "{schedule:?} clients={n} dial_errors={} dial_ms={}",
        n - count,
        dial_start.elapsed().as_millis()
    );
    ensure!(count >= n.min(PENDING_CONNECTIONS));
    let mut ready = Vec::new();
    for control in &mut clients {
        ready.push(if schedule == Schedule::Staged {
            Some(connect(control, peer).await?)
        } else {
            None
        });
    }
    // One signed login per stream. An open, RPC or login failure fails the test.
    let start = Instant::now();
    let attempts =
        clients
            .iter_mut()
            .zip(ready)
            .enumerate()
            .map(|(i, (control, staged))| async move {
                let (mut rpc, terminal) = match staged {
                    Some(pair) => pair,
                    None => connect(control, peer).await?,
                };
                let seed = if i == 0 {
                    3
                } else if i % 2 == 1 {
                    5
                } else {
                    6
                };
                let decision = policy_client::try_login(&terminal, peer, seed).await?;
                let elapsed = start.elapsed().as_micros();
                check_decision(decision, peer, seed).await?;
                let _ = rpc.shutdown_and_join().await?;
                anyhow::Ok(elapsed)
            });
    let mut us = timeout(cli::SETUP_TIMEOUT, try_join_all(attempts)).await??;
    us.sort_unstable();
    let after = host.control.inbound_stats();
    println!(
        "{schedule:?} granted={} denied=1 p50_us={} p95_us={} max_us={} cumulative={after:?}",
        count - 1,
        us[count.div_ceil(2) - 1],
        us[(count * 95).div_ceil(100) - 1],
        us[count - 1]
    );
    ensure!(after.accepted - before.accepted == count as u64);
    ensure!(after.delivered - before.delivered == count as u64 && after.pending == 0);
    ensure!(
        after.registration_full == before.registration_full
            && after.aggregate_full == before.aggregate_full
            && after.reserved_full == before.reserved_full
    );
    ensure!(
        after.closed == before.closed
            && after.expired == before.expired
            && after.stale == before.stale
    );
    if schedule == Schedule::Established {
        timeout(
            cli::SETUP_TIMEOUT,
            stalled_sibling(host, peer, &mut clients),
        )
        .await??;
    }
    drivers.shutdown().await;
    timeout(cli::SETUP_TIMEOUT, async {
        while host.network.snapshot().await.connected_peer_count != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    Ok(n - count)
}

async fn check_decision(
    decision: Result<membrane::Client, LoginStatus>,
    peer: PeerId,
    seed: u8,
) -> Result<()> {
    match decision {
        Err(LoginStatus::Denied) if seed == 3 => Ok(()),
        Ok(session) if seed != 3 => {
            let leaf = policy_client::open(&session, seed == 6, &peer.to_bytes()).await?;
            ensure!(policy_client::read(&leaf).await? == 7);
            Ok(())
        }
        Err(status) => anyhow::bail!("unexpected login status {status:?} for seed {seed}"),
        Ok(_) => anyhow::bail!("removed credential granted"),
    }
}

async fn stalled_sibling(host: &Host, peer: PeerId, clients: &mut [Control]) -> Result<()> {
    use ww::host::PENDING_PER_REGISTRATION as LIMIT;
    let before = host.control.inbound_stats();
    let protocol = rpc::stream_protocol("stalled")?;
    let stalled = host.control.clone().accept(protocol.clone())?;
    let queued = try_join_all(clients.iter().cycle().take(LIMIT).cloned().map(|mut c| {
        let protocol = protocol.clone();
        async move { c.open_stream(peer, protocol).await }
    }))
    .await?;
    // Negotiation can complete at the client before the Host enqueues.
    while host.control.inbound_stats().accepted < before.accepted + LIMIT as u64 {
        tokio::task::yield_now().await;
    }
    ensure!(host.control.inbound_stats().pending == LIMIT);
    let overflow = clients[0].open_stream(peer, protocol.clone()).await;
    while host.control.inbound_stats().registration_full == before.registration_full {
        ensure!(host.control.inbound_stats().expired == before.expired);
        tokio::task::yield_now().await;
    }
    let start = Instant::now();
    let (mut rpc, terminal) = connect(&mut clients[0], peer).await?;
    let login = policy_client::try_login(&terminal, peer, 6).await?;
    check_decision(login, peer, 6).await?;
    let after = host.control.inbound_stats();
    println!(
        "stalled sibling login_and_grant_us={} cumulative={after:?}",
        start.elapsed().as_micros()
    );
    ensure!(after.pending == LIMIT && after.registration_full == before.registration_full + 1);
    ensure!(after.delivered == before.delivered + 1);
    let _ = rpc.shutdown_and_join().await?;

    // A second stalled service can consume only the remaining ordinary slots.
    // Send payloads while both registrations hold transport resources.
    let second = rpc::vat_protocol("slow")?;
    let _slow = host.control.clone().accept(second.clone())?;
    let start = Instant::now();
    let mut second_queue = try_join_all(
        clients
            .iter()
            .take(APPLICATION_PENDING - LIMIT)
            .cloned()
            .map(|mut c| {
                let second = second.clone();
                async move {
                    let mut stream = c.open_stream(peer, second).await?;
                    stream.write_all(&[1; 16 * 1024]).await?;
                    stream.flush().await?;
                    anyhow::Ok(stream)
                }
            }),
    )
    .await?;
    // Only the 47 admitted streams carry payloads. A refused negotiation
    // can close before the client writes its first byte.
    while host.control.inbound_stats().pending < APPLICATION_PENDING {
        ensure!(host.control.inbound_stats().expired == before.expired);
        tokio::task::yield_now().await;
    }
    let _excess = clients[0].open_stream(peer, second).await;
    while host.control.inbound_stats().reserved_full == before.reserved_full {
        ensure!(host.control.inbound_stats().expired == before.expired);
        tokio::task::yield_now().await;
    }
    ensure!(host.control.inbound_stats().pending == APPLICATION_PENDING);
    let third = rpc::stream_protocol("other")?;
    let other = host.control.clone().accept(third.clone())?;
    // The depths settle at 32, 32, 31. No remaining difference exceeds one.
    let share = APPLICATION_PENDING / 3;
    let remaining = (APPLICATION_PENDING - share) / 2;
    let _third_queue = try_join_all(clients.iter().take(share).cloned().map(|mut c| {
        let third = third.clone();
        async move { c.open_stream(peer, third).await }
    }))
    .await?;
    let _full = clients[0].open_stream(peer, third).await;
    while host.control.inbound_stats().reserved_full < before.reserved_full + 2 {
        ensure!(host.control.inbound_stats().expired == before.expired);
        tokio::task::yield_now().await;
    }
    println!(
        "full fill_us={} cumulative={:?}",
        start.elapsed().as_micros(),
        host.control.inbound_stats()
    );
    drop((stalled, other));
    let drained = host.control.inbound_stats();
    ensure!(
        drained.pending == remaining
            && drained.closed == before.closed + (remaining + share) as u64
    );
    ensure!(drained.evicted == before.evicted + share as u64);
    drop((queued, overflow));

    // Rebind the first protocol while the second queue still holds streams.
    let mut replacement = host.control.clone().accept(protocol.clone())?;
    let mut fresh = clients[0].open_stream(peer, protocol).await?;
    let (_, mut received) = replacement.next().await.context("replacement closed")?;
    received.write_all(b"X").await?;
    received.flush().await?;
    let mut byte = [0];
    fresh.read_exact(&mut byte).await?;
    ensure!(&byte == b"X");
    for stream in &mut second_queue {
        ensure!(!matches!(stream.read(&mut byte).await, Ok(1)));
    }
    let end = host.control.inbound_stats();
    println!(
        "expiry elapsed_ms={} cumulative={end:?}",
        start.elapsed().as_millis()
    );
    ensure!(end.pending == 0 && end.expired == before.expired + remaining as u64);
    ensure!(end.accepted == end.delivered + end.expired + end.closed + end.evicted);
    Ok(())
}

// Publish a real raw VAT through the same root graft and NetworkState as PID0.
// Its name deliberately resembles the user Terminal.
async fn fill_applications(
    host: &Host,
    peer: PeerId,
    clients: &[Control],
) -> Result<Vec<libp2p::Stream>> {
    struct UnusedRuntime;
    impl runtime::Server for UnusedRuntime {}
    let builder = rpc::graft::RootMembraneBuilder::new(
        host.network.clone(),
        mpsc::channel(1).0,
        None,
        host.control.clone(),
        rpc::http_client::HttpDialGrants::default(),
        capnp_rpc::new_client(UnusedRuntime),
    );
    let root: membrane::Client = capnp_rpc::new_client(authority::MembraneServer::new(
        host.epoch.subscribe(),
        builder,
    ));
    let graft = root.graft_request().send().promise.await?;
    let listener = graft.get()?.get_network()?.get_vat().get_listener()?;
    let mut serve = listener.serve_raw_request();
    serve.get().set_protocol("terminal");
    let app = authority::membrane_client(host.epoch.subscribe(), b"ordinary");
    serve.get().init_cap().set_as_capability(app.client.hook);
    serve.send().promise.await?;

    let protocol = rpc::vat_protocol("terminal")?;
    let n = rpc::DEFAULT_MAX_INBOUND_CONNECTIONS - 2;
    let mut held = Vec::new();
    for mut c in clients.iter().cycle().take(n).cloned() {
        held.push(c.open_stream(peer, protocol.clone()).await?);
    }
    wait_usage(host, (n, n)).await?;
    let mut excess = clients[0].clone().open_stream(peer, protocol).await?;
    ensure!(!matches!(excess.read(&mut [0]).await, Ok(1)));
    ensure!(host.network.vat_usage() == (n, n));
    Ok(held)
}

async fn wait_usage(host: &Host, expected: (usize, usize)) -> Result<()> {
    timeout(cli::SETUP_TIMEOUT, async {
        while host.network.vat_usage() != expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .with_context(|| {
        format!(
            "VAT usage {:?}, expected {expected:?}",
            host.network.vat_usage()
        )
    })?;
    Ok(())
}

// Keep two listeners stalled across several expiry cycles. Every probe
// represents new work on an already authenticated connection.
async fn contend(host: &Host, peer: PeerId, address: &Multiaddr) -> Result<()> {
    use ww::host::PENDING_PER_REGISTRATION as LIMIT;
    let mut server = host.control.clone();
    let a = rpc::stream_protocol("stalled")?;
    let b = rpc::vat_protocol("stalled")?;
    let stalled = [server.accept(a.clone())?, server.accept(b.clone())?];
    let other = rpc::stream_protocol("echo")?;
    let mut echo = server.accept(other.clone())?;
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn_local(async move {
        while let Some((_, mut stream)) = echo.next().await {
            stream.write_all(b"X").await.unwrap();
            stream.flush().await.unwrap();
        }
    });
    let mut clients = Vec::new();
    for _ in 0..12 {
        let mut client = cli::dial(address.clone(), peer).await?;
        clients.push(client.behaviour().new_control());
        tasks.spawn_local(async move { while client.next().await.is_some() {} });
    }

    let applications = fill_applications(host, peer, &clients).await?;
    let n = applications.len();
    let (owner, terminal) = connect(&mut clients[0], peer).await?;
    let session = policy_client::try_login(&terminal, peer, 5)
        .await?
        .map_err(|status| anyhow::anyhow!("first Terminal login: {status:?}"))?;
    let leaf = policy_client::open(&session, false, &peer.to_bytes()).await?;
    ensure!(policy_client::read(&leaf).await? == 7);
    wait_usage(host, (n, n + 1)).await?;
    // A removed credential can enter the second slot but cannot get a grant.
    let (mut denied, terminal) = connect(&mut clients[1], peer).await?;
    check_decision(policy_client::try_login(&terminal, peer, 3).await?, peer, 3).await?;
    let _ = denied.shutdown_and_join().await?;
    wait_usage(host, (n, n + 1)).await?;
    let initial = server.inbound_stats();
    let start = Instant::now();
    let mut times = Vec::new();
    let mut held = std::collections::VecDeque::new();
    let mut full = 0;
    let mut rounds = 0;
    while start.elapsed() < Duration::from_millis(3300) {
        let before = server.inbound_stats();
        let outcomes = |s: libp2p_stream::InboundStats| {
            s.accepted + s.registration_full + s.aggregate_full + s.reserved_full + s.stale
        };
        let offers = clients
            .iter()
            .cycle()
            .take(2 * LIMIT)
            .enumerate()
            .map(|(i, c)| {
                let mut c = c.clone();
                let protocol = if i < LIMIT { a.clone() } else { b.clone() };
                async move { c.open_stream(peer, protocol).await }
            });
        // Retain client endpoints beyond the Host deadline. A client close
        // must not be what frees a pending slot.
        let streams = try_join_all(offers).await?;
        held.push_back((Instant::now(), streams));
        while held
            .front()
            .is_some_and(|(at, _)| at.elapsed() > Duration::from_secs(1))
        {
            held.pop_front();
        }
        while outcomes(server.inbound_stats()) < outcomes(before) + 2 * LIMIT as u64 {
            tokio::task::yield_now().await;
        }
        let filled = server.inbound_stats();
        full += usize::from(filled.pending == APPLICATION_PENDING);
        let mut probe = clients[0].clone();
        let mut user = clients[1].clone();
        let sent = Instant::now();
        let (ack, login) = tokio::join!(
            async {
                let mut stream = probe.open_stream(peer, other.clone()).await?;
                let mut byte = [0];
                stream.read_exact(&mut byte).await?;
                ensure!(&byte == b"X");
                anyhow::Ok(())
            },
            async {
                let (mut driver, terminal) = connect(&mut user, peer).await?;
                let login = policy_client::try_login(&terminal, peer, 6).await?;
                check_decision(login, peer, 6).await?;
                ensure!(host.network.vat_usage() == (n, n + 2));
                let _ = driver.shutdown_and_join().await?;
                anyhow::Ok(())
            }
        );
        ack.context("raw service lost progress")?;
        login.context("Terminal lost progress")?;
        times.push(sent.elapsed().as_micros());
        wait_usage(host, (n, n + 1)).await?;
        rounds += 1;
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    times.sort_unstable();
    println!("transport={address} rounds={rounds} full={full} elapsed_ms={} pair_us={times:?} stats={:?}", start.elapsed().as_millis(),server.inbound_stats());
    drop(stalled);
    let end = server.inbound_stats();
    println!("cleanup={end:?}");
    ensure!(full > 1 && end.evicted > 0 && end.expired > 0);
    ensure!(end.pending == 0 && end.delivered - initial.delivered == 2 * rounds);
    ensure!(end.accepted == end.delivered + end.expired + end.closed + end.evicted);
    ensure!(policy_client::read(&leaf).await? == 7);
    // Advance before disconnecting any of the held clients. Authority must
    // retire immediately. The raw drivers still own their live charges.
    host.epoch.send_modify(|epoch| epoch.seq += 1);
    ensure!(!host.gate.is_ready());
    ensure!(policy_client::read(&leaf).await.is_err());
    let _ = owner.await?;
    wait_usage(host, (n, n)).await?;
    // Observe both registrations becoming available before Swarm shutdown.
    while server.accept(rpc::vat_protocol("terminal")?).is_err() {
        tokio::task::yield_now().await;
    }
    let successor =
        server.accept_reserved(libp2p::StreamProtocol::new(rpc::user_terminal::PROTOCOL))?;
    drop(successor);
    drop(applications);
    wait_usage(host, (0, 0)).await?;
    println!(
        "ordinary={n} peak_live={} final_usage={:?}",
        n + 2,
        host.network.vat_usage()
    );
    tasks.shutdown().await;
    Ok(())
}
