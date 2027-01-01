//! Host owner for one private launcher reservation. The launcher owns VM
//! shutdown. Its control channel is independent of the Cap'n Proto transport.
use super::{Allocation, Job};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use std::{future::Future, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    time::timeout,
};

#[derive(Deserialize)]
struct Event {
    event: String,
    #[serde(default)]
    reason: String,
    code: Option<i32>,
}

struct Control<C>(BufReader<C>);

impl<C: AsyncRead + AsyncWrite + Unpin> Control<C> {
    async fn expect(&mut self, name: &str, reason: &str) -> Result<()> {
        let mut line = Vec::new();
        (&mut self.0)
            .take(4096)
            .read_until(b'\n', &mut line)
            .await?;
        ensure!(
            line.last() == Some(&b'\n'),
            "missing or oversized launcher event"
        );
        let event: Event = serde_json::from_slice(&line)?;
        ensure!(
            event.event == name && event.reason == reason,
            "unexpected launcher transition while awaiting {name}"
        );
        if name == "exited" {
            ensure!(event.code == Some(0), "launcher failed to exit cleanly");
        }
        Ok(())
    }

    async fn command(&mut self, command: u8, reply: &str) -> Result<()> {
        self.0.get_mut().write_u8(command).await?;
        self.0.get_mut().flush().await?;
        self.expect(reply, "").await
    }
}

impl Job {
    /// Reserve a single launcher for one bounded Host transaction. The caller
    /// supplies a private stream and a control relay after the connected event.
    /// The relay forwards launcher events and appends the reaped helper status.
    /// Only success establishes planned shutdown. Errors require quarantine.
    pub async fn run_controlled<C, F>(
        self,
        stream: impl futures::AsyncRead + futures::AsyncWrite + 'static,
        control: C,
        run: impl FnOnce(Allocation) -> F,
    ) -> Result<()>
    where
        C: AsyncRead + AsyncWrite + Unpin,
        F: Future<Output = Result<()>>,
    {
        let mut control = Control(BufReader::new(control));
        let busy = Duration::from_millis(self.limits.wall_millis) + Duration::from_secs(12);
        let vat = self.verify(stream).await?;
        let mut driver = vat.driver;
        let allocation = self.bind(vat.bootstrap, None);

        let transaction = async {
            timeout(Duration::from_secs(5), async {
                control.command(b'R', "ready").await?;
                control.command(b'B', "busy").await
            })
            .await
            .context("launcher reservation timed out")??;
            let outcome = allocation.transaction(busy, run).await?;
            timeout(Duration::from_secs(3), control.command(b'I', "idle"))
                .await
                .context("launcher did not return to idle")??;
            anyhow::Ok(outcome)
        };
        let outcome = tokio::select! {
            biased;
            _ = &mut driver => bail!("supervisor connection lost before planned shutdown"),
            result = transaction => result,
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                // Release exported ownership and join the managed driver even
                // on an uncertain transaction outcome. The original failure
                // keeps its quarantine meaning.
                let _ = driver.shutdown_and_join().await;
                return Err(error);
            }
        };
        // The helper shuts down the forwarding fd before emitting draining.
        // EOF may therefore precede that event, but cannot replace it.
        timeout(Duration::from_secs(18), async {
            control.0.get_mut().write_u8(b'Q').await?;
            control.0.get_mut().flush().await?;
            control.expect("draining", "requested").await?;
            let joined = driver.shutdown_and_join().await?;
            if let Err(error) = joined {
                ensure!(
                    error.kind == capnp::ErrorKind::Disconnected,
                    "supervisor shutdown failed: {error}"
                );
            }
            control.expect("stopped", "guest").await?;
            control.expect("exited", "").await
        })
        .await
        .context("launcher shutdown timed out")??;
        outcome
    }
}

impl Allocation {
    async fn transaction<F>(self, busy: Duration, run: impl FnOnce(Self) -> F) -> Result<Result<()>>
    where
        F: Future<Output = Result<()>>,
    {
        let slot = self.0.permit.clone();
        // Do not infer completion from Terminal disconnect. A clean refusal
        // leaves the permit unused. Dispatch returns it only on private wait.
        let outcome = timeout(busy, async {
            let outcome = run(self).await;
            let permit = slot.acquire().await.context("native cleanup unconfirmed")?;
            slot.close();
            #[cfg(test)]
            super::EVENTS.with(|events| events.borrow_mut().closed = slot.is_closed());
            permit.forget();
            anyhow::Ok(outcome)
        })
        .await
        .context("native cleanup unconfirmed before deadline")??;
        Ok(outcome)
    }
}

impl Job {
    /// Run one bounded transaction on an operator-authenticated Linux stream.
    /// The launcher must still reap the supervisor and check its exit status.
    pub async fn run_supervised<F>(
        self,
        stream: impl futures::AsyncRead + futures::AsyncWrite + 'static,
        run: impl FnOnce(Allocation) -> F,
    ) -> Result<()>
    where
        F: Future<Output = Result<()>>,
    {
        let busy = Duration::from_millis(self.limits.wall_millis) + Duration::from_secs(12);
        let vat = self.verify(stream).await?;
        let mut driver = vat.driver;
        let allocation = self.bind(vat.bootstrap, None);
        let outcome = tokio::select! {
            biased;
            _ = &mut driver => bail!("supervisor connection lost before planned shutdown"),
            result = allocation.transaction(busy, run) => result,
        };
        let shutdown = driver.shutdown_and_join().await;
        match outcome {
            Err(error) => {
                match shutdown {
                    Err(join) => {
                        tracing::warn!(%join, "native RPC worker join failed after transaction error");
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "native RPC disconnect failed after transaction error");
                    }
                    Ok(Ok(())) => {}
                }
                Err(error)
            }
            Ok(outcome) => {
                shutdown??;
                outcome
            }
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl Job {
    /// Start and reap a prepared supervisor under an existing delegation.
    /// The operator must protect these paths and their ancestors throughout
    /// the session. All three SHA-256 pins come from independent approval.
    pub async fn run_linux<F>(
        self,
        config: super::launcher::Config,
        supervisor_sha256: String,
        archive_sha256: String,
        run: impl FnOnce(Allocation) -> F,
    ) -> Result<()>
    where
        F: Future<Output = Result<()>>,
    {
        use sha2::{Digest, Sha256};
        use tokio_util::compat::TokioAsyncReadCompatExt;
        ensure!(config.image == self.reference, "native profile mismatch");
        self.limits.check()?;
        let adapter_sha256 = self.adapter_sha256.clone();
        let receipt = self.receipt.clone();
        with_launcher(
            move || {
                for (file, pin) in [
                    (&config.supervisor, supervisor_sha256),
                    (&config.cell_binary, adapter_sha256),
                ] {
                    let meta = std::fs::symlink_metadata(file)?;
                    ensure!(
                        file.is_absolute() && meta.is_file() && meta.len() <= 128 << 20,
                        "invalid native executable"
                    );
                    let hash = Sha256::digest(std::fs::read(file)?);
                    ensure!(hex::encode(hash) == pin, "native executable pin mismatch");
                }
                let (mut child, diagnostics) = if receipt.is_some() {
                    let (rx, tx) = std::os::unix::net::UnixDatagram::pair()?;
                    rx.set_nonblocking(true)?;
                    (
                        super::launcher::launch_prepared_observed(&config, &archive_sha256, tx)?,
                        Some(rx),
                    )
                } else {
                    (
                        super::launcher::launch_prepared(&config, &archive_sha256)?,
                        None,
                    )
                };
                let stream = child.take_stream()?;
                stream.set_nonblocking(true)?;
                Ok((stream, move || {
                    let exit = child.shutdown();
                    if let (Some(log), Some(socket)) = (receipt, diagnostics) {
                        log.observe(socket);
                    }
                    let exit = exit?;
                    ensure!(exit.success(), "native supervisor cleanup unconfirmed");
                    Ok(())
                }))
            },
            |stream| async move {
                let stream = tokio::net::UnixStream::from_std(stream)?;
                self.run_supervised(stream.compat(), run).await
            },
        )
        .await
    }
}

// Supervisor::drop can block until the shutdown deadline. Keep both the
// handle and its destructor on the same worker, including during cancellation.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
async fn with_launcher<Reap, F>(
    launch: impl FnOnce() -> Result<(std::os::unix::net::UnixStream, Reap)> + Send + 'static,
    run: impl FnOnce(std::os::unix::net::UnixStream) -> F,
) -> Result<()>
where
    Reap: FnOnce() -> Result<()>,
    F: Future<Output = Result<()>>,
{
    let (ready, stream) = tokio::sync::oneshot::channel();
    let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::task::spawn_blocking(move || {
        let (stream, reap) = launch()?;
        if ready.send(stream).is_ok() {
            // Normal completion and loss of the async owner both close stop.
            let _ = shutdown.blocking_recv();
        }
        let result = reap();
        if let Err(error) = &result {
            tracing::warn!(%error, "native supervisor cleanup unconfirmed");
        }
        result
    });
    let outcome = match stream.await {
        Ok(stream) => run(stream).await,
        Err(_) => Err(anyhow::anyhow!("native launcher unavailable")),
    };
    drop(stop);
    worker.await??;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use tokio::sync::oneshot;

    #[tokio::test(flavor = "current_thread")]
    async fn cancelled_launcher_reaps_off_the_rpc_thread() -> Result<()> {
        let (started, running) = oneshot::channel();
        let (reaped, mut done) = oneshot::channel();
        let thread = std::thread::current().id();
        let task = tokio::spawn(with_launcher(
            move || {
                let (stream, _peer) = UnixStream::pair()?;
                let mut child = std::process::Command::new("/bin/sh")
                    .args(["-c", "exit 0"])
                    .spawn()?;
                Ok((stream, move || {
                    assert_ne!(thread, std::thread::current().id());
                    std::thread::sleep(Duration::from_millis(250));
                    ensure!(child.wait()?.success());
                    let _ = reaped.send(());
                    Ok(())
                }))
            },
            move |_stream| async move {
                let _ = started.send(());
                std::future::pending().await
            },
        ));
        running.await?;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(matches!(
            done.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        timeout(Duration::from_secs(5), done).await??;
        Ok(())
    }

    #[tokio::test]
    async fn launcher_failures_survive_handoff_and_reap() {
        let launch = with_launcher::<fn() -> Result<()>, _>(
            || bail!("launcher refused"),
            |_| async { panic!("no stream expected") },
        )
        .await;
        assert_eq!(launch.unwrap_err().to_string(), "launcher refused");
        let reap = with_launcher(
            || Ok((UnixStream::pair()?.0, || bail!("unverified shutdown"))),
            |_| async { Ok(()) },
        )
        .await;
        assert_eq!(reap.unwrap_err().to_string(), "unverified shutdown");
    }
}
