//! Keep one in-flight frame per direction. No stalled writer may own
//! terminal input, bootstrap cancellation, or the interruption deadline.
use super::{editor::Editor, history::History, keys::Keys, protocol, tty::Terminal, CLEANUP};
use anyhow::{bail, ensure, Context, Result};
use futures::{
    future::{Fuse, FusedFuture, LocalBoxFuture},
    FutureExt,
};
use glia_shell::{
    transport::{Client, Control, Event, PROTOCOL_VERSION},
    PasteFraming,
};
use std::num::NonZeroU64;
use std::time::{Duration, Instant};
use tokio::{
    signal::unix::{signal, SignalKind},
    time::{sleep_until, timeout},
};
use ww::system_capnp::{byte_stream, process};

type SendOnce<'a> = Fuse<LocalBoxFuture<'a, Result<()>>>;
const ESCAPE_DELAY: Duration = Duration::from_millis(50);

async fn write(stream: byte_stream::Client, bytes: Vec<u8>) -> Result<()> {
    let mut request = stream.write_request();
    request.get().set_data(&bytes);
    request.send().promise.await?;
    Ok(())
}

async fn read(stream: &byte_stream::Client) -> Result<Vec<u8>> {
    let mut read = stream.read_request();
    read.get().set_max_bytes(8192);
    let response = read.send().promise.await?;
    let data = response.get()?.get_data()?;
    ensure!(data.len() <= 8192, "oversize shell output");
    Ok(data.to_vec())
}

async fn drain(stream: byte_stream::Client) -> Result<()> {
    // All user-facing diagnostics arrive in framed replies. A guest failure
    // must not write arbitrary terminal controls to the prompt.
    let mut budget = 64 * 1024;
    loop {
        let data = read(&stream).await?;
        if data.is_empty() {
            return Ok(());
        }
        ensure!(data.len() <= budget, "shell stderr limit exceeded");
        budget -= data.len();
    }
}

pub(super) async fn run(
    tty: &Terminal<'_>,
    owner: &process::Client,
    mut keys: Keys,
    framing: PasteFraming,
) -> Result<()> {
    let stdin = owner.stdin_request().send().pipeline.get_stream();
    let stdout = owner.stdout_request().send().pipeline.get_stream();
    let stderr = owner.stderr_request().send().pipeline.get_stream();
    let mut winch = signal(SignalKind::window_change())?;
    let mut client = Client::new(
        NonZeroU64::new(rand::random()).unwrap_or(NonZeroU64::MIN),
        framing,
    );
    let mut editor = Editor::with_history(History::open_default());
    let mut input = [0; 4096];
    let mut redraw = false;
    let mut output = String::new();
    if framing == PasteFraming::Unreliable {
        output.push_str("Paste framing unavailable. Use Ctrl-G to submit.\r\n");
    }
    let mut writer: SendOnce<'_> = Fuse::terminated();
    let mut screen: SendOnce<'_> = Fuse::terminated();
    let mut cancel: SendOnce<'_> = Fuse::terminated();
    let mut deadline = None;
    let mut escape: Option<Instant> = None;
    let mut bootstrap = Box::pin(async {
        let reply = owner.bootstrap_request().send().promise.await?;
        reply
            .get()?
            .get_cap()
            .get_as_capability::<byte_stream::Client>()
    })
    .fuse();
    let mut control: Option<byte_stream::Client> = None;
    let mut diagnostics = Box::pin(drain(stderr)).fuse();
    let mut reader = Box::pin(read(&stdout));
    let mut setup = Some(Instant::now() + Duration::from_secs(30));
    loop {
        if writer.is_terminated() {
            if let Some(frame) = protocol(client.next_write())? {
                writer = write(stdin.clone(), frame).boxed_local().fuse();
            }
        }
        if screen.is_terminated() {
            if redraw && client.editing() {
                editor.draw(client.mode(), tty.columns(), &mut output);
                redraw = false;
            }
            if !output.is_empty() {
                let bytes = std::mem::take(&mut output).into_bytes();
                screen = async move {
                    tty.write(&bytes).await?;
                    Ok(())
                }
                .boxed_local()
                .fuse();
            } else if client.editing() {
                if let Some(key) = keys.pop() {
                    editor.key(&mut client, key)?;
                    redraw = true;
                    continue;
                }
            }
        }
        let limit = deadline.or(setup);
        tokio::select! {
            _ = async { if let Some(t) = limit { sleep_until(t.into()).await } }, if limit.is_some() => {
                if deadline.is_some() { bail!("shell cancellation timed out") }
                bail!("shell did not become ready")
            }
            _ = async { if let Some(t) = escape { sleep_until(t.into()).await } }, if escape.is_some() => {
                keys.flush_escape()?;
                escape = None;
            }
            count = tty.read(&mut input) => {
                let received = Instant::now();
                let n = count?;
                ensure!(n != 0, "shell terminal disconnected");
                let interrupts = keys.feed(&input[..n])?;
                escape = keys.lone_escape().then(|| Instant::now() + ESCAPE_DELAY);
                for _ in 0..interrupts {
                    let action = if let Some(stream) = &control {
                        let (action, bytes) = client.interrupt_with_bootstrap(received);
                        if let Some(bytes) = bytes {
                            cancel = write(stream.clone(), bytes).boxed_local().fuse();
                        }
                        action
                    } else {
                        client.interrupt(received)
                    };
                    match action {
                        Control::Deadline(t) => deadline = Some(t),
                        Control::Terminate => bail!("shell interrupted"),
                        Control::Continue => {}
                    }
                }
            }
            _ = winch.recv() => redraw = true,
            result = &mut bootstrap => control = result.ok(),
            // The final disposition owns the race with a late bootstrap
            // call. Never repeat an uncertain RPC on the ordered stream.
            _ = &mut cancel => {}
            result = &mut writer => result.context("write shell input")?,
            result = &mut screen => result.context("write terminal")?,
            result = &mut diagnostics => result.context("drain shell stderr")?,
            result = &mut reader => {
                let data = result?;
                if data.is_empty() && setup.is_some() {
                    // The peer closed during the handshake. A peer speaking
                    // another shell protocol version rejects this client's
                    // Hello frame and closes; report that at connection time.
                    bail!(
                        "incompatible shell protocol: the peer closed during the handshake; this client requires version {PROTOCOL_VERSION}"
                    );
                }
                ensure!(!data.is_empty(), "shell disconnected before Close");
                reader = Box::pin(read(&stdout));
                let mut bytes = &data[..];
                while !bytes.is_empty() {
                    let Some(event) = protocol(client.receive(&mut bytes))? else { continue };
                    let closed = event == Event::Closed;
                    if event == Event::Ready { setup = None; }
                    if matches!(event, Event::Discarded | Event::Finished(..)) {
                        deadline = None;
                        cancel = Fuse::terminated();
                    }
                    editor.event(&mut client, event, tty.columns(), &mut output)?;
                    redraw = true;
                    if closed {
                        ensure!(bytes.is_empty(), "data after shell close");
                        let finish = async {
                            let end_input = async {
                                if !writer.is_terminated() { writer.await?; }
                                stdin.close_request().send().promise.await?;
                                Ok::<_,anyhow::Error>(())
                            };
                            let end_output = async {
                                ensure!(reader.await?.is_empty(), "data after shell close");
                                protocol(client.eof())
                            };
                            let end_diagnostics = async {
                                if !diagnostics.is_terminated() { diagnostics.await?; }
                                Ok(())
                            };
                            let end_screen = async {
                                if !screen.is_terminated() { screen.await?; }
                                tty.write(output.as_bytes()).await?;
                                Ok(())
                            };
                            tokio::try_join!(end_input,end_output,end_diagnostics,end_screen)?;
                            Ok(())
                        };
                        return timeout(CLEANUP,finish).await.context("shell close timed out")?;
                    }
                }
            }
        }
    }
}
