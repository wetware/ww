use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{anyhow, ensure, Context, Result};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::{mpsc, watch},
    task::LocalSet,
    time::timeout,
};
use tracing::{field, span, Event, Subscriber};
use tracing_subscriber::{layer, layer::SubscriberExt, registry::LookupSpan, Layer};
use ww::{ipfs, kernel};

use super::{client_image, fixture_backend, image, run_host, start_publisher, Endpoint};
use rpc::observability::EventCode;

const CHILD_CONFIG: &str = "WW_TEST_REMOTE_EXECUTOR_CHILD";
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
enum Boundary {
    Spawned { vat: u64 },
    TerminationRequested,
    Cleanup(i32),
    CleanupFailure(u64),
    VatClosed,
}

#[derive(Clone, Copy)]
struct ServingVat;

#[derive(Clone, Copy)]
struct RemoteWorker;

struct Observe(mpsc::UnboundedSender<(u64, Boundary)>);

impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Observe {
    fn on_follows_from(&self, id: &span::Id, cause: &span::Id, ctx: layer::Context<'_, S>) {
        let (Some(span), Some(cause)) = (ctx.span(id), ctx.span(cause)) else {
            return;
        };
        if span.name() == "rpc" && cause.name() == "vat.authenticated.handle" {
            span.extensions_mut().insert(ServingVat);
        }
        if span.name() == "cell"
            && span.metadata().target() == "ww::launcher"
            && cause.extensions().get::<ServingVat>().is_some()
        {
            span.extensions_mut().insert(RemoteWorker);
            let _ = self.0.send((
                id.into_u64(),
                Boundary::Spawned {
                    vat: cause.id().into_u64(),
                },
            ));
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: layer::Context<'_, S>) {
        let Some(span) = ctx.event_span(event) else {
            return;
        };
        if span.extensions().get::<RemoteWorker>().is_none() {
            return;
        }
        let mut fields = LifecycleFields::default();
        event.record(&mut fields);
        let boundary = match fields.event_code {
            Some(code) if code == EventCode::CellTerminationRequested as u64 => {
                Boundary::TerminationRequested
            }
            Some(code) if code == EventCode::CellExited as u64 => {
                Boundary::Cleanup(fields.exit_code.expect("CellExited carries exit_code"))
            }
            Some(code)
                if [
                    EventCode::CellCleanupFailed,
                    EventCode::CellStderrWorkerLost,
                    EventCode::CellStderrCancelled,
                    EventCode::RpcCleanupFailed,
                ]
                .iter()
                .any(|failure| *failure as u64 == code) =>
            {
                Boundary::CleanupFailure(code)
            }
            _ => return,
        };
        let _ = self.0.send((span.id().into_u64(), boundary));
    }

    fn on_close(&self, id: span::Id, ctx: layer::Context<'_, S>) {
        if ctx
            .span(&id)
            .is_some_and(|span| span.extensions().get::<ServingVat>().is_some())
        {
            let _ = self.0.send((id.into_u64(), Boundary::VatClosed));
        }
    }
}

#[derive(Default)]
struct LifecycleFields {
    event_code: Option<u64>,
    exit_code: Option<i32>,
}

impl field::Visit for LifecycleFields {
    fn record_u64(&mut self, field: &field::Field, value: u64) {
        if field.name() == "event_code" {
            self.event_code = Some(value);
        }
    }

    fn record_i64(&mut self, field: &field::Field, value: i64) {
        if field.name() == "exit_code" {
            self.exit_code = Some(i32::try_from(value).expect("exit code is i32"));
        }
    }

    fn record_debug(&mut self, _: &field::Field, _: &dyn std::fmt::Debug) {}
}

#[derive(Serialize, Deserialize)]
struct Client {
    peer: String,
    address: String,
    cid: String,
}

impl Client {
    fn new(endpoint: &Endpoint, cid: String) -> Self {
        Self {
            peer: endpoint.peer.to_string(),
            address: endpoint.address.to_string(),
            cid,
        }
    }

    async fn run(self, backend: ipfs::HttpClient, case: &str) -> Result<kernel::Outcome> {
        let endpoint = Endpoint {
            peer: self.peer.parse()?,
            address: self.address.parse()?,
        };
        let client = client_image(&endpoint, &self.cid, case, None)?;
        let (_stop, terminate) = watch::channel(());
        run_host(
            recipient(),
            client.path(),
            backend,
            Some(endpoint),
            terminate,
            None,
        )
        .await
    }
}

fn recipient() -> SigningKey {
    SigningKey::from_bytes(&[24; 32])
}

async fn read_event(
    events: &mut mpsc::UnboundedReceiver<(u64, Boundary)>,
) -> Result<(u64, Boundary)> {
    timeout(DEADLINE, events.recv())
        .await
        .context("waiting for Host A lifecycle evidence")?
        .context("Host A lifecycle observer closed")
}

async fn collect(
    events: &mut mpsc::UnboundedReceiver<(u64, Boundary)>,
    workers: usize,
) -> Result<Vec<(u64, Boundary)>> {
    let mut trace = Vec::new();
    let mut exits = 0;
    let mut closed = false;
    while exits < workers || !closed {
        let event = read_event(events).await?;
        ensure!(
            !matches!(event.1, Boundary::CleanupFailure(_)),
            "Host A cleanup failed: {event:?}"
        );
        exits += usize::from(matches!(event.1, Boundary::Cleanup(_)));
        closed |= event.1 == Boundary::VatClosed;
        trace.push(event);
    }
    Ok(trace)
}

fn check_graceful(trace: &[(u64, Boundary)]) -> Result<()> {
    let vat_closed = trace
        .iter()
        .position(|(_, event)| *event == Boundary::VatClosed)
        .unwrap();
    let vat = trace[vat_closed].0;
    let spawned = Boundary::Spawned { vat };
    let ids: Vec<_> = trace
        .iter()
        .filter_map(|(id, event)| (*event == spawned).then_some(*id))
        .collect();
    ensure!(
        ids.len() == 3,
        "expected three workers on the closed vat, got {trace:?}"
    );
    for (index, id) in ids.into_iter().enumerate() {
        let events: Vec<_> = trace
            .iter()
            .enumerate()
            .filter(|(_, (cell, event))| *cell == id && *event != Boundary::VatClosed)
            .collect();
        let actual: Vec<_> = events.iter().map(|(_, (_, event))| event).collect();
        let expected = if index == 0 {
            vec![Boundary::Spawned { vat }, Boundary::Cleanup(0)]
        } else {
            vec![
                Boundary::Spawned { vat },
                Boundary::TerminationRequested,
                Boundary::Cleanup(137),
            ]
        };
        ensure!(
            actual.into_iter().eq(&expected),
            "unexpected graceful trace: {trace:?}"
        );
        let boundary = if index < 2 {
            events.last().unwrap().0
        } else {
            events[1].0
        };
        ensure!(
            boundary < vat_closed,
            "worker may have depended on RPC disconnection: {trace:?}"
        );
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
enum ChildRun {
    Graceful(Client),
    Disconnect(Client),
}

fn host_b(run: ChildRun, scratch: &Path) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args([
            "--ignored",
            "--exact",
            "lifetimes::distributed_process_ownership",
            "--nocapture",
        ])
        .env(CHILD_CONFIG, serde_json::to_string(&run)?)
        .env("TMPDIR", scratch)
        .kill_on_drop(true);
    Ok(command)
}

async fn disconnect(
    client: Client,
    events: &mut mpsc::UnboundedReceiver<(u64, Boundary)>,
) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let mut child = host_b(ChildRun::Disconnect(client), scratch.path())?
        .stdout(Stdio::piped())
        .spawn()?;
    let ready = async {
        let mut output =
            BufReader::new(child.stdout.take().context("missing Host B stdout")?).lines();
        timeout(DEADLINE, async {
            while let Some(line) = output.next_line().await? {
                if line == "disconnect ready" {
                    return Ok(());
                }
                println!("Host B subprocess: {line}");
            }
            Err(anyhow!("Host B exited before retaining a running Process"))
        })
        .await
        .context("waiting for Host B to confirm worker start")??;
        let (id, started) = read_event(events).await?;
        let Boundary::Spawned { vat } = started else {
            return Err(anyhow!("missing remote spawn: {started:?}"));
        };
        ensure!(
            events.try_recv().is_err(),
            "worker or RPC stopped before Host B was killed"
        );
        Ok((id, vat))
    }
    .await;

    // Reap the subprocess even when its readiness signal or the A trace fails.
    // Keep kill_on_drop for cancellation of the enclosing test.
    let killed = child.start_kill();
    let reaped = timeout(DEADLINE, child.wait()).await;
    let (id, vat) = ready?;
    killed.context("interrupting Host B with an owning Process")?;
    let status = reaped.context("reaping Host B")??;
    #[cfg(unix)]
    ensure!(
        std::os::unix::process::ExitStatusExt::signal(&status) == Some(libc::SIGKILL),
        "Host B exited without SIGKILL: {status}"
    );
    #[cfg(not(unix))]
    ensure!(
        !status.success(),
        "Host B exited without interruption: {status}"
    );
    println!("disconnect: Host B killed with Process retained");
    let trace = collect(events, 1).await?;
    ensure!(
        trace.contains(&(vat, Boundary::VatClosed)),
        "worker's vat did not close: {trace:?}"
    );
    let worker: Vec<_> = trace
        .iter()
        .filter(|(cell, event)| *cell == id && *event != Boundary::VatClosed)
        .map(|(_, event)| event)
        .collect();
    ensure!(
        worker
            .into_iter()
            .eq([&Boundary::TerminationRequested, &Boundary::Cleanup(137)]),
        "unexpected disconnect trace: {trace:?}"
    );
    println!("disconnect: Host A observed {trace:?}");
    Ok(())
}

async fn checkpoint() -> Result<()> {
    let backend = fixture_backend()?;
    if let Some(config) = std::env::var_os(CHILD_CONFIG) {
        let run: ChildRun =
            serde_json::from_str(config.to_str().context("invalid Host B config")?)?;
        return match run {
            ChildRun::Graceful(client) => {
                let outcome = client.run(backend, "lifetimes").await?;
                ensure!(
                    outcome == kernel::Outcome::Exited(0),
                    "Host B failed: {outcome:?}"
                );
                Ok(())
            }
            ChildRun::Disconnect(client) => {
                let outcome = client.run(backend, "disconnect").await?;
                Err(anyhow!(
                    "disconnect client ended before interruption: {outcome:?}"
                ))
            }
        };
    }

    let (send, mut events) = mpsc::unbounded_channel();
    let subscriber = tracing_subscriber::registry().with(Observe(send));
    let _trace = tracing::subscriber::set_default(subscriber);
    let worker = std::fs::read(Path::new("target/remote-executor/lifetime-worker.wasm"))
        .context("run make remote-executor-probes first")?;
    let cid = hex::encode(kernel::runtime_cid(&worker).to_bytes());
    let publisher = image(
        json!({
            "role": "publish",
            "recipient": hex::encode(SigningKey::from_bytes(&[22; 32]).verifying_key().as_bytes()),
            "spawn_recipient": hex::encode(recipient().verifying_key().as_bytes()),
            "lifetime_io": true,
        }),
        Some(&worker),
    )?;
    let (endpoint, stop_a, host_a) = start_publisher(publisher, backend.clone()).await?;

    let result = async {
        let outcome = Client::new(&endpoint, cid.clone())
            .run(backend, "lifetimes")
            .await?;
        ensure!(
            outcome == kernel::Outcome::Exited(0),
            "graceful client failed: {outcome:?}"
        );
        let trace = collect(&mut events, 3).await?;
        check_graceful(&trace)?;
        println!("graceful: Host A observed {trace:?}");

        // Repeat the same assertions with no shared executor or process state.
        let scratch = tempfile::tempdir()?;
        let status = host_b(
            ChildRun::Graceful(Client::new(&endpoint, cid.clone())),
            scratch.path(),
        )?
        .status()
        .await?;
        ensure!(status.success(), "Host B subprocess failed: {status}");
        let trace = collect(&mut events, 3).await?;
        check_graceful(&trace)?;
        println!("graceful subprocess: Host A observed {trace:?}");
        disconnect(Client::new(&endpoint, cid), &mut events).await
    }
    .await;
    let _ = stop_a.send(());
    let outcome = host_a.await??;
    ensure!(
        outcome == kernel::Outcome::Terminated,
        "Host A exited early: {outcome:?}"
    );
    result
}

#[tokio::test]
#[ignore = "requires make remote-executor-probes and a disposable Kubo API; see tests/fixtures/remote-executor/README.md"]
async fn distributed_process_ownership() {
    timeout(
        Duration::from_secs(150),
        LocalSet::new().run_until(checkpoint()),
    )
    .await
    .expect("distributed Process ownership checkpoint timed out")
    .expect("distributed Process ownership checkpoint failed");
}
