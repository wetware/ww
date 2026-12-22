//! Source-only invocation. The installed compiler supplies the one-shot
//! operation. Do not select a compiler from argv or a filesystem path.
use super::input::CompileArgs;
use super::output::{native, AcceptedArtifact, Failure};
use crate::auth_cmd::{Interrupt, LocalHost, UserSession};
use anyhow::{anyhow, ensure, Context, Result};
use futures::{future::FusedFuture, FutureExt};
use std::io;
use std::os::fd::AsFd;
use ww::system_capnp::membrane;

const DIAGNOSTIC_LIMIT: usize = 16 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cleanup {
    NotDispatched,
    Confirmed,
    Unconfirmed,
}

/// The scoped operation returns only owned data, after all private waits.
pub(super) struct Report<A> {
    pub(super) result: Result<A>,
    pub(super) diagnostics: Vec<u8>,
    pub(super) truncated: bool,
    pub(super) stage: &'static str,
    pub(super) exit: Option<i32>,
    pub(super) cleanup: Cleanup,
}

/// The caller must await this operation through session teardown and commit.
/// Only the explicit compile route has access to compiler stdin and output.
pub(super) async fn source<A: AcceptedArtifact + Send + 'static>(
    host: LocalHost,
    args: CompileArgs,
    compile: impl AsyncFnOnce(membrane::graft_results::Reader<'_>, Vec<u8>, Interrupt<'_>) -> Report<A>,
) -> Result<()> {
    ensure!(!args.from_wat, "source dispatch cannot compile WAT");
    ensure!(
        std::env::var_os("WW_EXECUTOR_FD").is_none(),
        "an inherited command grant cannot authorize compilation"
    );
    let mut interrupt = std::pin::pin!(tokio::signal::ctrl_c().fuse());
    let report = host
        .with_session(interrupt.as_mut(), async |session| {
            invoke(&args, session, compile).await
        })
        .await?;
    // The operation may have consumed the interrupt during supervision.
    // Never poll a completed listener again or hand its artifact to delivery.
    if interrupt.is_terminated() {
        report.accepted()?;
        anyhow::bail!("compilation interrupted");
    }
    finish(
        &args,
        report,
        &io::stdout(),
        &io::stderr(),
        interrupt.as_mut(),
    )
    .await
}

async fn invoke<A>(
    args: &CompileArgs,
    mut session: UserSession<'_>,
    compile: impl AsyncFnOnce(membrane::graft_results::Reader<'_>, Vec<u8>, Interrupt<'_>) -> Report<A>,
) -> Result<Report<A>> {
    let input = args
        .read_native(&io::stdin(), session.interrupt.as_mut())
        .await?;
    // Supervision owns interruption from here through cleanup. Racing the
    // callback with select! would drop its Process handles before observation.
    Ok(compile(session.grant, input, session.interrupt.as_mut()).await)
}

impl<A> Report<A> {
    fn accepted(self) -> Result<A> {
        let status = || {
            format!(
                "compilation failed at {} (exit {}, cleanup {:?})",
                self.stage,
                self.exit
                    .map_or_else(|| "unknown".into(), |code| code.to_string()),
                self.cleanup
            )
        };
        let artifact = self.result.with_context(status)?;
        ensure!(
            self.cleanup == Cleanup::Confirmed && self.exit == Some(0),
            "{}",
            status()
        );
        Ok(artifact)
    }
}

async fn finish(
    args: &CompileArgs,
    mut report: Report<impl AcceptedArtifact + Send + 'static>,
    stdout: &impl AsFd,
    stderr: &impl AsFd,
    mut interrupt: Interrupt<'_>,
) -> Result<()> {
    let mut diagnostics = std::mem::take(&mut report.diagnostics);
    ensure!(
        diagnostics.len() <= DIAGNOSTIC_LIMIT,
        "compiler diagnostics exceed the retention limit"
    );
    if report.truncated {
        diagnostics.extend_from_slice(b"\n[truncated]\n");
    }
    let diagnostic_result = native::stream(stderr, diagnostics, interrupt.as_mut())
        .await
        .map_err(delivery_error);
    let artifact = match (report.accepted(), diagnostic_result) {
        (Err(build), Err(write)) => {
            return Err(build.context(format!("write compiler diagnostics failed: {write:#}")))
        }
        (result, write) => {
            write.context("write compiler diagnostics")?;
            result?
        }
    };
    native::deliver(artifact, args.destination(stdout), interrupt)
        .await
        .map_err(delivery_error)
}

fn delivery_error(failure: Failure) -> anyhow::Error {
    match failure {
        Failure::Compilation(error) => error.context("compilation failed"),
        Failure::Transfer(error) => anyhow!(error).context("transfer compiler output"),
        Failure::Commit(error) => anyhow!(error).context("commit compiler output"),
        Failure::Cancelled => anyhow!("compiler output cancelled"),
    }
}

#[cfg(test)]
mod tests;
