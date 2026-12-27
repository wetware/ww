//! One live Host, two FHS roots and independent client swarms.
use super::*;
use authority::{call_failure_code, CallFailureCode};
use fixture_capnp::leaf;
use futures::{future::try_join_all, stream};
use libp2p::PeerId;
use policy_client::{read, write};
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::time::Instant;
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn concurrent_reauthentication() -> Result<()> {
    with_compiler(run).await
}

struct Client {
    control: libp2p_stream::Control,
    seed: u8,
}

struct Session {
    rpc: ManagedRpc,
    membrane: membrane::Client,
}

struct Held {
    session: Session,
    direct: leaf::Client,
    delegated: leaf::Client,
    _relay: [ManagedRpc; 2],
}

// Export only the Leaf over a separate RPC connection. Keep both ends
// running until after the delegate observes retirement.
fn delegate(leaf: &leaf::Client) -> (leaf::Client, [ManagedRpc; 2]) {
    let (a, b) = tokio::io::duplex(4096);
    let network = |stream, side| {
        let (r, w) = tokio::io::split(stream);
        VatNetwork::new(r.compat(), w.compat_write(), side, Default::default())
    };
    let server = ManagedRpcSystem::new(
        Box::new(network(a, Side::Server)),
        Some(leaf.client.clone()),
    );
    let mut client = ManagedRpcSystem::new(Box::new(network(b, Side::Client)), None);
    (
        client.bootstrap(Side::Server),
        [ManagedRpc::spawn(server), ManagedRpc::spawn(client)],
    )
}

impl Session {
    async fn check(self, peer: PeerId, writer: bool) -> Result<Held> {
        let direct = policy_client::open(&self.membrane, writer, &peer.to_bytes()).await?;
        let (delegated, relay) = delegate(&direct);
        for leaf in [&direct, &delegated] {
            ensure!(read(leaf).await? == 7);
            if writer {
                write(leaf, 8).await?;
                ensure!(read(leaf).await? == 8);
                write(leaf, 7).await?;
            } else {
                let error = write(leaf, 99).await.unwrap_err();
                ensure!(call_failure_code(&error) == Some(CallFailureCode::PermissionDenied));
                ensure!(read(leaf).await? == 7);
            }
        }
        Ok(Held {
            session: self,
            direct,
            delegated,
            _relay: relay,
        })
    }
}

impl Held {
    async fn check_retired(&self) -> Result<()> {
        let (session, direct, delegated) = tokio::join!(
            self.session.membrane.graft_request().send().promise,
            read(&self.direct),
            read(&self.delegated)
        );
        ensure!(
            session.is_err() && direct.is_err() && delegated.is_err(),
            "old authority survived epoch advance"
        );
        Ok(())
    }
}

async fn enroll(
    peer: PeerId,
    address: libp2p::Multiaddr,
    seed: u8,
    drivers: &mut tokio::task::JoinSet<()>,
) -> Result<(Client, Held)> {
    let mut control = dial(peer, address, drivers).await?;
    let (rpc, terminal) = connect(&mut control, peer).await?;
    let membrane = policy_client::login(&terminal, peer, seed)
        .await
        .expect("baseline login");
    let held = Session { rpc, membrane }.check(peer, seed != 6).await?;
    Ok((Client { control, seed }, held))
}

async fn replace(
    host: &Host,
    next: &image::Image,
    peer: PeerId,
    client: &mut Client,
    held: &[Held],
) -> Result<Instant> {
    let (rpc, terminal) = connect(&mut client.control, peer).await?;
    let pending = async {
        match policy_client::try_login(&terminal, peer, 4).await {
            Ok(Err(LoginStatus::StaleEpoch | LoginStatus::BackendUnavailable)) => {}
            Err(error)
                if error
                    .downcast_ref::<capnp::Error>()
                    .is_some_and(|e| e.kind == capnp::ErrorKind::Disconnected) => {}
            _ => anyhow::bail!("pending login did not retire"),
        }
        anyhow::Ok(())
    };
    tokio::pin!(pending);
    tokio::select! {
        result = &mut pending => anyhow::bail!("authorization ended before advance: {result:?}"),
        result = async {
            while read(&held[0].direct).await? != 42 {
                tokio::task::yield_now().await;
            }
            capnp::Result::Ok(())
        } => result?,
    }
    let retired = Instant::now();
    host.epoch.send_modify(|epoch| {
        epoch.seq += 1;
        epoch.root = Some(next.root);
    });
    ensure!(!host.gate.is_ready());
    // Probe immediately, before asking PID0 to stop or closing any client.
    timeout(Duration::from_secs(2), async {
        tokio::try_join!(pending, try_join_all(held.iter().map(Held::check_retired)))?;
        let _ = rpc.await?;
        anyhow::Ok(())
    })
    .await
    .context("retirement deadline")??;
    println!("retired_us={}", retired.elapsed().as_micros());
    Ok(retired)
}

#[derive(Debug, PartialEq)]
enum Failure {
    Status(LoginStatus),
    Disconnected,
    ClientTimeout,
}

struct Attempt {
    seed: u8,
    start: Duration,
    end: Duration,
    result: Result<Session, Failure>,
}

async fn attempt(
    client: &mut Client,
    staged: Option<(ManagedRpc, Terminal)>,
    peer: PeerId,
    ready: Instant,
    delay: u64,
) -> Result<Attempt> {
    if delay > 0 {
        tokio::time::sleep_until((ready + Duration::from_millis(delay)).into()).await;
    }
    let start = ready.elapsed();
    let login = async {
        let (rpc, terminal) = match staged {
            Some(pair) => pair,
            None => connect(&mut client.control, peer).await?,
        };
        let reply = policy_client::try_login(&terminal, peer, client.seed).await?;
        anyhow::Ok(reply.map(|membrane| Session { rpc, membrane }))
    };
    let result = timeout(
        rpc::terminal_login_timeout() + Duration::from_secs(1),
        login,
    )
    .await;
    let end = ready.elapsed();
    let result = match result {
        Ok(Ok(reply)) => reply.map_err(Failure::Status),
        Ok(Err(error))
            if error
                .downcast_ref::<capnp::Error>()
                .is_some_and(|e| e.kind == capnp::ErrorKind::Disconnected) =>
        {
            Err(Failure::Disconnected)
        }
        Ok(Err(error)) => return Err(error),
        Err(_) => Err(Failure::ClientTimeout),
    };
    Ok(Attempt {
        seed: client.seed,
        start,
        end,
        result,
    })
}

async fn recover(mut clients: Vec<Client>, peer: PeerId, retired: Instant) -> Result<()> {
    let mode = std::env::var("WW_TEST_RECOVERY").unwrap_or_else(|_| "staged".into());
    let bound = if mode == "bounded" { 2 } else { clients.len() };
    let mut rng = StdRng::seed_from_u64(1113);
    let mut backoff = StdRng::seed_from_u64(2226);
    // Give the first slot to a surviving credential in every schedule.
    clients.rotate_left(1);
    let ready = Instant::now();
    // Diagnostic control. Isolate concurrent logins from concurrent stream
    // negotiation while keeping the same listener, policy and workload.
    let mut streams = Vec::new();
    if mode == "staged" {
        for client in &mut clients {
            streams.push(connect(&mut client.control, peer).await?);
        }
    }
    let mut staged = streams.into_iter();
    println!(
        "mode={mode} ready_ms={}",
        ready.duration_since(retired).as_millis()
    );
    let results = stream::iter(clients.into_iter().enumerate().map(|(i, client)| {
        let delay = match mode.as_str() {
            "sync" | "bounded" | "staged" => 0,
            "demand" => i as u64 * 100,
            "jitter" => rng.random_range(0..=1500),
            _ => panic!("unknown recovery mode {mode}"),
        };
        let stream = staged.next();
        let retry = (mode == "jitter").then(|| backoff.random_range(0..=3000));
        async move {
            let mut client = client;
            let first = attempt(&mut client, stream, peer, ready, delay).await?;
            // At most one additional authentication, on a fresh stream.
            // No policy denial or application operation enters this path.
            let second = match (retry, &first.result) {
                (
                    Some(ms),
                    Err(Failure::Disconnected | Failure::Status(LoginStatus::Overloaded)),
                ) => {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                    Some(attempt(&mut client, None, peer, ready, 0).await?)
                }
                _ => None,
            };
            anyhow::Ok(std::iter::once(first).chain(second))
        }
    }))
    .buffer_unordered(bound)
    .collect::<Vec<_>>()
    .await;
    let attempts = results
        .into_iter()
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    report(&attempts);
    // Validate with new probes only after timing login. No operation replay.
    let mut grants = 0;
    for a in attempts {
        match a.result {
            Ok(session) => {
                ensure!(a.seed != 3, "removed credential admitted");
                let mut held = session.check(peer, a.seed == 6).await?;
                let _ = held.session.rpc.shutdown_and_join().await?;
                grants += 1;
            }
            Err(Failure::Status(LoginStatus::Denied)) => {
                ensure!(a.seed == 3, "valid credential denied")
            }
            Err(
                Failure::Disconnected
                | Failure::ClientTimeout
                | Failure::Status(LoginStatus::Overloaded | LoginStatus::TimedOut),
            ) if mode != "staged" => {}
            Err(other) => anyhow::bail!("unexpected login result {other:?}"),
        }
    }
    ensure!(grants > 0, "no clients recovered");
    Ok(())
}

fn report(attempts: &[Attempt]) {
    for a in attempts {
        println!(
            "seed={} start_us={} end_us={} outcome={}",
            a.seed,
            a.start.as_micros(),
            a.end.as_micros(),
            a.result
                .as_ref()
                .map_or_else(|e| format!("{e:?}"), |_| "Granted".to_owned())
        );
    }
    let peak = |window: Duration| {
        attempts
            .iter()
            .map(|a| {
                attempts
                    .iter()
                    .filter(|b| b.start >= a.start && b.start < a.start + window)
                    .count()
            })
            .max()
            .unwrap()
    };
    let mut latency = attempts
        .iter()
        .filter(|a| a.result.is_ok())
        .map(|a| a.end)
        .collect::<Vec<_>>();
    latency.sort();
    let count = |failure| {
        attempts
            .iter()
            .filter(|a| a.result.as_ref().err() == Some(&failure))
            .count()
    };
    let percentile = |p: usize| {
        latency
            .get((latency.len() * p).div_ceil(100).saturating_sub(1))
            .map(|d| d.as_micros())
    };
    println!(
        "peak_1s={} peak_100ms={} grants={} denied={} overloaded={} disconnected={} \
         timeouts={} p50_us={:?} p95_us={:?} max_us={:?}",
        peak(Duration::from_secs(1)),
        peak(Duration::from_millis(100)),
        latency.len(),
        count(Failure::Status(LoginStatus::Denied)),
        count(Failure::Status(LoginStatus::Overloaded)),
        count(Failure::Disconnected),
        count(Failure::ClientTimeout) + count(Failure::Status(LoginStatus::TimedOut)),
        percentile(50),
        percentile(95),
        percentile(100)
    );
}

// Separate controls require typed decisions even if a burst lost streams
// before reaching Terminal. The fourth credential was pending at retirement.
async fn check_policy(mut control: libp2p_stream::Control, peer: PeerId) -> Result<()> {
    for seed in [3, 5, 6, 4, 3] {
        let (mut rpc, terminal) = connect(&mut control, peer).await?;
        let login = policy_client::login(&terminal, peer, seed).await;
        if seed == 3 {
            ensure!(matches!(login, Err(LoginStatus::Denied)));
            let _ = rpc.shutdown_and_join().await?;
        } else {
            let membrane = login.expect("control login");
            let mut held = Session { rpc, membrane }.check(peer, seed != 5).await?;
            let _ = held.session.rpc.shutdown_and_join().await?;
        }
    }
    Ok(())
}

async fn run(
    ticked: &ticked_executor::TickedExecutor,
    compiler: mpsc::Sender<CompileRequest>,
) -> Result<()> {
    let n: usize = std::env::var("WW_TEST_CLIENTS")
        .unwrap_or_else(|_| "3".into())
        .parse()?;
    let limit = rpc::inbound_connection_budget().capacity();
    ensure!(
        n >= 3 && n < limit,
        "reserve one connection for pending authorization"
    );
    println!(
        "clients={n} capacity={limit} deadline={:?}",
        rpc::terminal_login_timeout()
    );
    let old = image::Image::new("recovery").await?;
    let next = image::Image::new("rotated").await?;
    let mut server = swarm();
    let peer = *server.local_peer_id();
    let address = listen(&mut server).await?;
    let host = Host::new(&server, &old);
    let tasks = LocalTaskScope::enter();
    let mut drivers = tokio::task::JoinSet::new();
    drivers.spawn_local(async move { while server.next().await.is_some() {} });
    let mut first = host.start(&old, ticked, compiler.clone()).await?;
    tokio::select! {
        outcome = &mut first.worker => anyhow::bail!("PID0 stopped before readiness: {:?}",outcome??),
        _ = wait_ready(&host.gate) => {}
    }
    let mut clients = Vec::new();
    let mut held = Vec::new();
    let start = Instant::now();
    for i in 0..n {
        let seed = if i == 0 {
            3
        } else if i % 2 == 1 {
            5
        } else {
            6
        };
        let (client, grant) = enroll(peer, address.clone(), seed, &mut drivers).await?;
        clients.push(client);
        held.push(grant);
    }
    println!("baseline_ms={}", start.elapsed().as_millis());
    let retired = replace(&host, &next, peer, &mut clients[0], &held).await?;
    first.terminate.send(())?;
    ensure!(first.worker.await?? == Outcome::Terminated);
    let mut second = host.start(&next, ticked, compiler).await?;
    tokio::select! {
        outcome = &mut second.worker => anyhow::bail!("PID0 stopped before readiness: {:?}",outcome??),
        _ = wait_ready(&host.gate) => {}
    }
    let control = clients[0].control.clone();
    println!("before_recovery={:?}", host.control.inbound_stats());
    recover(clients, peer, retired).await?;
    println!("after_recovery={:?}", host.control.inbound_stats());
    for grant in held {
        grant.check_retired().await?;
        let _ = grant.session.rpc.await?;
    }
    check_policy(control, peer).await?;
    second.terminate.send(())?;
    ensure!(second.worker.await?? == Outcome::Terminated);
    drivers.shutdown().await;
    tasks.shutdown();
    tasks.wait().await;
    Ok(())
}
