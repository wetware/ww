//! Resolve named commands through the authenticated session's policy-selected
//! command path. Only verified UnixFS absence advances the search.
use super::execution::{run_selected, CommandIo};
use super::{is_command_name, RunArgs};
use crate::auth_cmd::{interruptible, UserSession};
use crate::client_transport::SETUP_TIMEOUT;
use anyhow::{bail, ensure, Context, Result};
use cell::executable::{Executable, LoadOutcome};
use std::process::ExitCode;
use tokio::time::{timeout_at, Instant};

pub(super) async fn run(
    session: UserSession<'_>,
    name: &str,
    command: RunArgs,
    io: CommandIo<'_>,
) -> Result<ExitCode> {
    ensure!(is_command_name(name), "invalid command name {name:?}");
    let peer = session.peer;
    ensure!(
        session.grant.has_runtime(),
        "launch denied: session lacks execution authority"
    );
    let runtime = session.grant.get_runtime()?;
    let path = authority::command_path(session.grant)?;
    let mut interrupt = session.interrupt;
    if path.is_empty() {
        bail!("launch denied: command {name} not found; no command path was disclosed");
    }
    let file = format!("{name}.wasm");
    ensure!(
        file.len() <= cell::mount::MAX_MOUNT_ARGUMENT_BYTES,
        "command name exceeds the UnixFS path limit"
    );
    let deadline = Instant::now() + SETUP_TIMEOUT;
    for directory in path {
        let root =
            ipfs::cid_identity::decode_cid(&directory).context("invalid command directory CID")?;
        ensure!(root.codec() == 0x70, "invalid command directory CID");
        let mut load = runtime.load_request();
        {
            let mut executable = load.get().init_executable().init_unixfs();
            executable
                .reborrow()
                .init_root()
                .set_bytes(&root.to_bytes());
            executable.set_path(&file);
        }
        let input = Executable::Unixfs {
            root,
            components: vec![file.clone()],
        };
        let response = interruptible(interrupt.as_mut(), async {
            timeout_at(deadline, load.send().promise)
                .await
                .context("Host timed out loading command component")?
                .context("Host refused to load command component")
        })
        .await
        .context("command not dispatched")?;
        match input.read_outcome(response.get()?)? {
            LoadOutcome::Missing => continue,
            LoadOutcome::Loaded {
                executor,
                bytecode_cid,
                ..
            } => {
                return run_selected(peer, executor, bytecode_cid, command, io, interrupt).await;
            }
            LoadOutcome::Directory(cid) => {
                bail!(
                    "launch denied: command {name} resolves to a directory ({cid}), not an executable file"
                );
            }
        }
    }
    bail!("launch denied: command {name} not found in command path")
}

#[cfg(test)]
mod tests;
