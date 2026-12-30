//! Authenticated explicit operand execution through the user Terminal.
use super::execution::{CommandIo, Execution};
use super::RunArgs;
use crate::auth_cmd::{interruptible, UserSession};
use crate::client_transport::SETUP_TIMEOUT;
use anyhow::{Context, Result};
use cell::resource::ComponentSource;
use std::process::ExitCode;

pub(super) fn kubo_client(ipfs_url: &str) -> ipfs::BootClient {
    ipfs::BootClient::one_attempt(ipfs::HttpClient::new(ipfs_url.to_owned()), SETUP_TIMEOUT)
}

pub(super) async fn run(
    session: UserSession<'_>,
    mut command: RunArgs,
    manifest: Option<cid::Cid>,
    io: CommandIo<'_>,
) -> Result<ExitCode> {
    let mut execution = Execution::try_from(session)?;
    if let Some(manifest) = manifest {
        #[cfg(native_cells)]
        return execution.run_container(manifest, command, io).await;
        #[cfg(not(native_cells))]
        anyhow::bail!("container execution is unavailable for {manifest}");
    }
    let ipfs_url = command.host.ipfs_url.clone();
    let source = command
        .argv
        .first()
        .cloned()
        .context("missing command source")?;
    let kind = cell::resource::classify_operand(&source)
        .with_context(|| format!("resolve command source {source:?}"))?;
    match kind {
        ComponentSource::Local(path) => {
            let bytes = interruptible(
                execution.interrupt(),
                cell::resource::read_local_component(path),
            )
            .await
            .with_context(|| format!("resolve command source {source:?}"))?;
            execution.run_exact(&bytes, command, io).await
        }
        ComponentSource::Immutable { root, components } => {
            if execution.has_runtime() {
                execution
                    .run_immutable(&source, root, components, command, io)
                    .await
            } else {
                let kubo = kubo_client(&ipfs_url);
                let resolved = interruptible(
                    execution.interrupt(),
                    cell::resource::resolve_component(&source, &kubo),
                )
                .await
                .with_context(|| format!("resolve command source {source:?}"))?;
                command.argv[0] = resolved.argv0;
                execution.run_exact(&resolved.bytes, command, io).await
            }
        }
        ComponentSource::Named { name, components } => {
            if execution.has_runtime() {
                let kubo = kubo_client(&ipfs_url);
                let resolved = interruptible(execution.interrupt(), kubo.name_resolve(&name))
                    .await
                    .with_context(|| format!("resolving IPNS name {name:?}"))?;
                let (root, components) = cell::resource::resolve_named_path(&resolved, components)?;
                execution
                    .run_immutable(&source, root, components, command, io)
                    .await
            } else {
                let kubo = kubo_client(&ipfs_url);
                let resolved = interruptible(
                    execution.interrupt(),
                    cell::resource::resolve_component(&source, &kubo),
                )
                .await
                .with_context(|| format!("resolve command source {source:?}"))?;
                command.argv[0] = resolved.argv0;
                execution.run_exact(&resolved.bytes, command, io).await
            }
        }
    }
}

#[cfg(test)]
mod tests;
