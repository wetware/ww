//! One authenticated shell invocation. The private owner stays inside the
//! Terminal callback through Process cleanup, even after an interrupt.
mod editor;
mod history;
mod keys;
mod pump;
mod tty;

use crate::auth_cmd::{LocalHost, UserSession};
use anyhow::{anyhow, bail, ensure, Context, Result};
use glia_shell::transport::{Fault, PROTOCOL_VERSION};
use std::io;
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tokio::time::timeout;
use tty::Terminal;
use ww::system_capnp::{executor, process};

const CLEANUP: Duration = Duration::from_secs(5);

fn protocol<T>(result: Result<T, Fault>) -> Result<T> {
    result.map_err(|e| match e {
        Fault::Incompatible(peer) => anyhow!(
            "incompatible shell protocol: the peer speaks version {peer}; this client requires version {PROTOCOL_VERSION}"
        ),
        e => anyhow!("shell transport: {e:?}"),
    })
}

pub(super) async fn run(host: LocalHost) -> Result<()> {
    // Install signal watchers before changing the line discipline. Ctrl-C
    // typed in raw mode is a byte handled separately by the session.
    let mut hup = signal(SignalKind::hangup())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut quit = signal(SignalKind::quit())?;
    let mut suspend = signal(SignalKind::from_raw(libc::SIGTSTP))?;
    let stop = async {
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = hup.recv() => Ok(()),
            _ = term.recv() => Ok(()),
            _ = quit.recv() => Ok(()),
            _ = suspend.recv() => Ok(()),
        }
    };
    host.with_session(stop, invoke).await
}

async fn invoke(mut session: UserSession<'_>) -> Result<()> {
    let mut shell = None;
    for entry in session.grant.get_extras()?.iter() {
        if entry.get_name()?.to_str()? == "glia.shell" {
            ensure!(shell.is_none(), "ambiguous installed shell grant");
            shell = Some(entry.get_cap().get_as_capability::<executor::Client>()?);
        }
    }
    let executor = shell.context("session lacks installed shell grant")?;
    let mut tty = Terminal::open()?;
    let mut keys = keys::Keys::default();
    let framing = tokio::select! {
        biased;
        _ = session.interrupt.as_mut() => bail!("shell setup interrupted"),
        framing = timeout(CLEANUP, keys.negotiate(&tty)) => framing.context("terminal negotiation timed out")??,
    };
    let mut request = executor.spawn_request();
    request.get().set_pipe_stderr(true);
    let mut spawn = std::pin::pin!(request.send().promise);
    // Raw mode routes Ctrl-C through the terminal even during spawn.
    let mut buffer = [0; 4096];
    let deadline = tokio::time::sleep(Duration::from_secs(30));
    tokio::pin!(deadline);
    let response = loop {
        tokio::select! {
            reply = &mut spawn => break Ok(reply),
            _ = session.interrupt.as_mut() => break Err(anyhow!("interrupted during spawn")),
            _ = &mut deadline => break Err(anyhow!("shell spawn timed out")),
            read = tty.read(&mut buffer) => match read {
                Err(e) => break Err(e.into()),
                Ok(0) => break Err(anyhow!("terminal closed during spawn")),
                Ok(n) => match keys.feed(&buffer[..n]) {
                    Ok(0) => {}
                    Ok(_) => break Err(anyhow!("interrupted during spawn")),
                    Err(e) => break Err(e),
                }
            }
        }
    };
    let owner = match response {
        Ok(reply) => reply.context("shell spawn failed")?.get()?.get_process()?,
        Err(reason) => {
            // Keep observing the original dispatch. A late Process still
            // needs independent termination, even with no prompt displayed.
            let restored = tty.restore();
            let cleanup = async {
                let owner = spawn.await?.get()?.get_process()?;
                terminate(&owner, owner.wait_request().send().promise).await
            };
            let confirmed = matches!(timeout(CLEANUP, cleanup).await, Ok(Ok(_)));
            return failed(&reason.to_string(), restored, confirmed);
        }
    };
    let mut wait = std::pin::pin!(owner.wait_request().send().promise);
    let exchange = pump::run(&tty, &owner, keys, framing);
    let mut exchange = Box::pin(exchange);
    // Keep ownership, wait and both drains live independently. Once either
    // half completes, bound the time left for its peer.
    let mut waited = None;
    let interaction = tokio::select! {
        _ = session.interrupt.as_mut() => Err(anyhow!("shell interrupted")),
        result = &mut exchange => result,
        reply = &mut wait => {
            waited = Some(reply);
            timeout(CLEANUP, &mut exchange).await.context("shell output did not close").and_then(|r| r)
        }
    };
    drop(exchange);
    let restored = tty.restore();
    if let Err(error) = interaction {
        let confirmed = match waited {
            Some(reply) => reply.is_ok(),
            None => matches!(timeout(CLEANUP, terminate(&owner, wait)).await, Ok(Ok(_))),
        };
        return failed(&format!("{error:#}"), restored, confirmed);
    }
    let reply = match waited {
        Some(reply) => reply,
        None => match timeout(CLEANUP, &mut wait).await {
            Ok(reply) => reply,
            Err(_) => {
                let confirmed =
                    matches!(timeout(CLEANUP, terminate(&owner, wait)).await, Ok(Ok(_)));
                return failed("shell did not exit", restored, confirmed);
            }
        },
    };
    restored.context("restore terminal")?;
    let status = reply
        .context("shell cleanup unconfirmed")?
        .get()?
        .get_exit_code();
    ensure!(status == 0, "shell exited with status {status}");
    Ok(())
}

fn failed(reason: &str, restored: io::Result<()>, confirmed: bool) -> Result<()> {
    let cleanup = if confirmed {
        "confirmed"
    } else {
        "unconfirmed"
    };
    match restored {
        Ok(()) => bail!("{reason} (shell cleanup {cleanup})"),
        Err(e) => bail!("{reason} (shell cleanup {cleanup}, terminal restoration failed: {e})"),
    }
}

async fn terminate<T>(
    owner: &process::Client,
    wait: impl std::future::Future<Output = capnp::Result<T>>,
) -> capnp::Result<T> {
    let kill = owner.kill_request().send().promise;
    tokio::pin!(wait);
    tokio::select! {
        _ = kill => wait.await,
        response = &mut wait => response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incompatible_protocol_is_reported_clearly() {
        let error = protocol::<()>(Err(Fault::Incompatible(1))).unwrap_err();
        assert_eq!(
            error.to_string(),
            "incompatible shell protocol: the peer speaks version 1; this client requires version 3"
        );
        let error = protocol::<()>(Err(Fault::Protocol)).unwrap_err();
        assert_eq!(error.to_string(), "shell transport: Protocol");
    }
}
