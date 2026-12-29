//! Named command resolution through WW_PATH and the authenticated session.
use super::execution::{CommandIo, Execution};
use super::explicit::kubo_client;
use super::search::{PathPattern, SearchPath};
use super::{is_command_name, RunArgs};
use crate::auth_cmd::{interruptible, UserSession};
use crate::client_transport::SETUP_TIMEOUT;
use anyhow::{bail, ensure, Context, Result};
use cell::executable::{Executable, LoadOutcome};
use cid::Cid;
use std::path::PathBuf;
use std::process::ExitCode;
use tokio::time::Instant;
use ww::system_capnp::membrane;

enum Entry {
    Local(PathBuf),
    Immutable {
        root: Cid,
        components: Vec<String>,
    },
    Named {
        name: String,
        components: Vec<String>,
    },
}

fn host_paths(grant: membrane::graft_results::Reader<'_>) -> Result<Vec<Cid>> {
    authority::command_path(grant)?
        .into_iter()
        .map(|directory| {
            let root = ipfs::cid_identity::decode_cid(&directory)
                .context("invalid command directory CID")?;
            ensure!(root.codec() == 0x70, "invalid command directory CID");
            Ok(root)
        })
        .collect()
}

pub(super) async fn run(
    session: UserSession<'_>,
    name: &str,
    command: RunArgs,
    io: CommandIo<'_>,
    path: SearchPath,
) -> Result<ExitCode> {
    ensure!(is_command_name(name), "invalid command name {name:?}");
    let patterns = match path {
        SearchPath::Disabled => {
            bail!("launch denied: named command search is disabled by empty WW_PATH")
        }
        SearchPath::Patterns(patterns) => patterns,
    };
    let host = if patterns
        .iter()
        .any(|pattern| matches!(pattern, PathPattern::Host))
    {
        Some(host_paths(session.grant)?)
    } else {
        None
    };
    let mut entries = Vec::new();
    for pattern in patterns {
        match pattern {
            PathPattern::Host => {
                entries.extend(
                    host.as_ref()
                        .expect("host paths were read")
                        .iter()
                        .copied()
                        .map(|root| Entry::Immutable {
                            root,
                            components: Vec::new(),
                        }),
                );
            }
            PathPattern::Local(directory) => entries.push(Entry::Local(directory)),
            PathPattern::Immutable { root, components } => {
                entries.push(Entry::Immutable { root, components });
            }
            PathPattern::Named { name, components } => {
                entries.push(Entry::Named { name, components });
            }
        }
    }
    let mut execution = Execution::try_from(session)?;
    if entries.is_empty() {
        bail!("launch denied: command {name} not found; no search directories were disclosed");
    }
    let file = format!("{name}.wasm");
    ensure!(
        file.len() <= cell::mount::MAX_MOUNT_ARGUMENT_BYTES,
        "command name exceeds the UnixFS path limit"
    );
    let deadline = Instant::now() + SETUP_TIMEOUT;
    for entry in entries {
        match entry {
            Entry::Local(directory) => {
                let found = interruptible(
                    execution.interrupt(),
                    cell::resource::read_local_command(directory, name),
                )
                .await
                .with_context(|| format!("inspect WW_PATH entry for command {name:?}"))?;
                if let Some(bytes) = found {
                    return execution.run_exact(&bytes, command, io).await;
                }
            }
            Entry::Immutable { root, components } => {
                let mut components = components;
                components.push(file.clone());
                let input = Executable::Unixfs { root, components };
                match execution.load(&input, deadline).await? {
                    LoadOutcome::Missing => continue,
                    LoadOutcome::Loaded {
                        executor,
                        bytecode_cid,
                        ..
                    } => return execution.run_loaded(executor, bytecode_cid, command, io).await,
                    LoadOutcome::Directory(cid) => bail!(
                        "launch denied: command {name} resolves to a directory ({cid}), not an executable file"
                    ),
                }
            }
            Entry::Named {
                name: ipns,
                components,
            } => {
                if !execution.has_runtime() {
                    bail!("launch denied: session lacks Runtime for immutable command search");
                }
                let kubo = kubo_client(&command.host.ipfs_url);
                let resolved = interruptible(execution.interrupt(), kubo.name_resolve(&ipns))
                    .await
                    .with_context(|| format!("resolving IPNS name {ipns:?}"))?;
                let (root, mut components) =
                    cell::resource::resolve_named_path(&resolved, components)?;
                components.push(file.clone());
                let input = Executable::Unixfs { root, components };
                match execution.load(&input, deadline).await? {
                    LoadOutcome::Missing => continue,
                    LoadOutcome::Loaded {
                        executor,
                        bytecode_cid,
                        ..
                    } => return execution.run_loaded(executor, bytecode_cid, command, io).await,
                    LoadOutcome::Directory(cid) => bail!(
                        "launch denied: command {name} resolves to a directory ({cid}), not an executable file"
                    ),
                }
            }
        }
    }
    bail!("launch denied: command {name} not found in WW_PATH")
}

#[cfg(test)]
mod tests;
