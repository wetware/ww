//! Production TCP, Noise and Yamux on loopback with an isolated policy Cell.
use super::*;
use futures::{future::try_join_all, AsyncWriteExt};
use libp2p::{swarm::DialError, Multiaddr, PeerId};
use libp2p_stream::Control;
use std::time::Instant;
use ww::services::{SwarmService, SwarmServiceParams};

#[path = "../../src/cli/client_transport.rs"]
mod cli;

const BURST: usize = 48;
// Keep this independent of the pending application stream bound.
const PENDING_CONNECTIONS: usize = 16;

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn tcp_inbound_stream_admission() -> Result<()> {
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
                listen: vec!["/ip4/127.0.0.1/tcp/0".parse()?],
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
        ensure!(address.to_string().starts_with("/ip4/127.0.0.1/tcp/"));
        let host = Host::with_network(&image, init.network_state, init.stream_control);
        let tasks = LocalTaskScope::enter();
        let mut running = host.start(&image, ticked, compiler).await?;
        tokio::select! {
            outcome = &mut running.worker => anyhow::bail!("PID0 stopped before readiness: {:?}",outcome??),
            _ = wait_ready(&host.gate) => {}
        }

        let mut dial_errors = 0;
        for (schedule, n) in [
            (Schedule::Staged, BURST),
            (Schedule::Established, BURST),
            (Schedule::Fresh, 12),
            (Schedule::Fresh, BURST),
        ] {
            dial_errors += burst(&host, peer, &address, schedule, n).await
                .with_context(|| format!("{schedule:?} clients={n}"))?;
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
            } else if (116..=120).contains(&code) {
                *discarded.entry(code).or_insert(0) += fields["count"].as_u64().context("missing count")?;
            }
        }
        println!("dial_errors={dial_errors} host_connection_limited={limited}");
        ensure!(limited == dial_errors as u64);
        let limit = ww::host::PENDING_PER_REGISTRATION as u64;
        ensure!(discarded == [(116, 1), (117, 1), (118, limit), (119, limit)].into(), "{discarded:?}");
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

    // A second unpolled service can consume the remaining Host capacity.
    // Send payloads while both registrations hold transport resources.
    let second = rpc::vat_protocol("slow")?;
    let _slow = host.control.clone().accept(second.clone())?;
    let start = Instant::now();
    let mut second_queue =
        try_join_all(clients.iter().cycle().take(LIMIT).cloned().map(|mut c| {
            let second = second.clone();
            async move {
                let mut stream = c.open_stream(peer, second).await?;
                stream.write_all(&[1; 16 * 1024]).await?;
                stream.flush().await?;
                anyhow::Ok(stream)
            }
        }))
        .await?;
    while host.control.inbound_stats().pending < 2 * LIMIT {
        ensure!(host.control.inbound_stats().expired == before.expired);
        tokio::task::yield_now().await;
    }
    let third = rpc::stream_protocol("other")?;
    let _other = host.control.clone().accept(third.clone())?;
    let _full = clients[0].open_stream(peer, third).await;
    while host.control.inbound_stats().aggregate_full == before.aggregate_full {
        ensure!(host.control.inbound_stats().expired == before.expired);
        tokio::task::yield_now().await;
    }
    println!(
        "full fill_us={} cumulative={:?}",
        start.elapsed().as_micros(),
        host.control.inbound_stats()
    );
    drop(stalled);
    let drained = host.control.inbound_stats();
    ensure!(drained.pending == LIMIT && drained.closed == before.closed + LIMIT as u64);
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
    ensure!(end.pending == 0 && end.expired == before.expired + LIMIT as u64);
    ensure!(end.accepted == end.delivered + end.expired + end.closed);
    Ok(())
}
