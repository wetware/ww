//! One explicitly granted tool invocation. Staged bytes are not validated Wasm.
use futures::{FutureExt, TryFutureExt};
use std::future::Future;
use system::system_capnp::{byte_stream, executor, membrane};

// Match cell::sched::MAX_COMPONENT_BYTES without linking the Host into the Cell.
pub const STAGE_LIMIT: usize = 8 * 1024 * 1024;
pub const DIAGNOSTIC_LIMIT: usize = 16 * 1024;
const CHUNK: usize = 16 * 1024;

#[derive(Debug)]
pub enum Failure {
    InputTooLarge,
    Spawn(capnp::Error),
    Cancelled,
    CancelledAfterSpawn(i32),
    Transport(capnp::Error),
    OutputTooLarge,
    DiagnosticsTooLarge,
    Exit(i32),
    Cleanup(capnp::Error),
}

/// Only a zero exit and three successful transfers yield output.
/// A cleanup error means the child’s terminal state is unknown.
pub struct Stage {
    pub output: Result<Vec<u8>, Failure>,
    pub diagnostics: Vec<u8>,
    pub truncated: bool,
}

async fn pump(stdin: &byte_stream::Client, input: &[u8]) -> capnp::Result<()> {
    for chunk in input.chunks(CHUNK) {
        let mut write = stdin.write_request();
        write.get().set_data(chunk);
        write.send().promise.await?;
    }
    stdin.close_request().send().promise.await?;
    Ok(())
}

async fn drain(
    stream: &byte_stream::Client,
    bytes: &mut Vec<u8>,
    mut truncated: Option<&mut bool>,
) -> Result<(), Failure> {
    let mut total = 0;
    let limit = if truncated.is_some() {
        DIAGNOSTIC_LIMIT
    } else {
        STAGE_LIMIT
    };
    loop {
        let mut read = stream.read_request();
        read.get().set_max_bytes(CHUNK as u32);
        let reply = read.send().promise.await.map_err(Failure::Transport)?;
        let chunk = reply
            .get()
            .and_then(|r| r.get_data())
            .map_err(Failure::Transport)?;
        if chunk.is_empty() {
            return Ok(());
        }
        total += chunk.len();
        if let Some(flag) = truncated.as_deref_mut() {
            *flag = total > limit;
        }
        if total > STAGE_LIMIT {
            return Err(if truncated.is_some() {
                Failure::DiagnosticsTooLarge
            } else {
                Failure::OutputTooLarge
            });
        }
        bytes.extend_from_slice(&chunk[..chunk.len().min(limit - bytes.len())]);
    }
}

/// Supply a cancellation future and keep polling through cleanup. Only the
/// caller's scoped membrane and arguments cross into the tool. No kill grant
/// is required. Each direction has at most one outstanding chunk.
pub async fn run(
    tool: executor::Client,
    grants: membrane::Client,
    args: &[&str],
    input: &[u8],
    cancel: impl Future<Output = ()>,
) -> Stage {
    let mut diagnostics = Vec::new();
    let mut truncated = false;
    let output = async {
        if input.len() > STAGE_LIMIT {
            return Err(Failure::InputTooLarge);
        }
        let cancel = cancel.fuse();
        futures::pin_mut!(cancel);
        if (&mut cancel).now_or_never().is_some() {
            return Err(Failure::Cancelled);
        }

        let mut spawn = tool.spawn_request();
        spawn.get().set_membrane(grants);
        spawn.get().set_pipe_stderr(true);
        let mut argv = spawn.get().init_args(args.len() as u32);
        for (i, arg) in args.iter().enumerate() {
            argv.set(i as u32, arg);
        }
        // Finish admission even if cancellation arrives during spawn. Release
        // the response immediately so only this Process owns execution.
        let process = spawn
            .send()
            .promise
            .await
            .and_then(|r| r.get()?.get_process())
            .map_err(Failure::Spawn)?;
        let wait = process
            .wait_request()
            .send()
            .promise
            .map(|r| r.and_then(|r| Ok(r.get()?.get_exit_code())))
            .shared();
        let stdin = process.stdin_request().send().pipeline.get_stream();
        let stdout = process.stdout_request().send().pipeline.get_stream();
        let stderr = process.stderr_request().send().pipeline.get_stream();
        let mut owner = Some(process);
        let mut staged = Vec::new();
        let result = {
            // A rejecting tool can break stdin before its diagnostic and exit
            // reach us. Keep both drains and wait alive. Release the owner on
            // input failure so a tool that only closed stdin cannot hang us.
            let send = async {
                let sent = pump(&stdin, input).await;
                if sent.is_err() {
                    drop(owner.take());
                }
                Ok(sent)
            };
            let transfer = futures::future::try_join4(
                send,
                drain(&stdout, &mut staged, None),
                drain(&stderr, &mut diagnostics, Some(&mut truncated)),
                wait.clone().map_err(Failure::Cleanup),
            )
            .fuse();
            futures::pin_mut!(transfer);
            futures::select_biased! {
                () = cancel => Err(Failure::Cancelled),
                result = transfer => result,
            }
        };
        match result {
            Ok((Ok(()), _, _, 0)) => Ok(staged),
            // Owner release can cause status 137. Preserve the transport
            // error when the tool succeeded or we requested termination.
            Ok((Err(error), _, _, 0 | 137)) => Err(Failure::Transport(error)),
            Ok((_, _, _, code)) => Err(Failure::Exit(code)),
            Err(reason) => {
                // Release all pipelines and the final owner before waiting.
                // A dispatched wait observes cleanup without keeping the tool alive.
                let closes = [stdin, stdout, stderr].map(|s| s.close_request().send().promise);
                drop(owner);
                // Drive best-effort close calls, but never let a stalled close
                // hide a terminal wait result (including a lost connection).
                let close = futures::future::join_all(closes).fuse();
                futures::pin_mut!(close);
                let status = futures::select! {
                    status = wait.clone().fuse() => status,
                    _ = close => wait.await,
                }
                .map_err(Failure::Cleanup)?;
                Err(match reason {
                    Failure::Cancelled => Failure::CancelledAfterSpawn(status),
                    other => other,
                })
            }
        }
    }
    .await;
    Stage {
        output,
        diagnostics,
        truncated,
    }
}
