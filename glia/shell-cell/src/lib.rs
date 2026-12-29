//! One retained shell per authenticated Process. Stdio carries the editor
//! protocol only. No user program inherits the command streams or graft.
use futures::{stream, FutureExt, StreamExt};
use glia_shell::{
    transport::{Endpoint, Fault, PROTOCOL_VERSION},
    Shell,
};
use glia_stdio::{failed, stdio::wasi::cli::stdin, write};
use std::{cell::Cell, rc::Rc};
use system::{
    system_capnp::{byte_stream, membrane},
    Guest,
};
use wit_bindgen::StreamResult;

const WORK: u32 = 1_000_000;
const FUEL: u32 = 1_000_000;
const CHUNK: usize = 4096;

// One slot, armed only between dispatch and settlement. Neither the RPC
// server nor an outstanding write owns a borrow of the running evaluator.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Interrupt {
    #[default]
    Idle,
    Armed([u8; 16]),
    Requested([u8; 16]),
}

#[derive(Clone, Default)]
struct Control(Rc<Cell<Interrupt>>);

impl Control {
    fn request(&self, bytes: &[u8]) -> capnp::Result<()> {
        match self.0.get() {
            Interrupt::Armed(key) if key == bytes => {
                self.0.set(Interrupt::Requested(key));
                Ok(())
            }
            _ => Err(failed("no matching pending shell ticket")),
        }
    }
}

impl byte_stream::Server for Control {
    async fn write(
        self: Rc<Self>,
        params: byte_stream::WriteParams,
        _: byte_stream::WriteResults,
    ) -> capnp::Result<()> {
        // Receipt only. The client must still wait for Finished.
        self.request(params.get()?.get_data()?)
    }
}

async fn flush(shell: &mut Shell) -> capnp::Result<()> {
    while let Some(frame) = shell.next_write().map_err(|_| failed("shell output"))? {
        write(frame, false).await?;
    }
    Ok(())
}

fn control_input(endpoint: &mut Endpoint, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        if !matches!(endpoint.receive(&mut bytes), Ok(None)) {
            endpoint.disconnect();
            return;
        }
    }
}

async fn session(control: Control) -> capnp::Result<()> {
    let (reader, done) = stdin::read_via_stream();
    // Keep the in-flight read across checkpoints. A nonblocking poll of
    // next() must never discard a partial interrupt or cancel the WASI read.
    let chunks = stream::unfold(Some(reader), |reader| async {
        let mut reader = reader?;
        let (status, data) = reader.read(Vec::with_capacity(CHUNK)).await;
        match status {
            StreamResult::Complete(_) => Some((Ok(data), Some(reader))),
            StreamResult::Dropped if data.is_empty() => None,
            StreamResult::Dropped => Some((Ok(data), None)),
            StreamResult::Cancelled => Some((Err(failed("shell input cancelled")), None)),
        }
    })
    .fuse();
    let mut chunks = std::pin::pin!(chunks);
    let mut shell = Shell::accepting();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        let mut bytes = chunk.as_slice();
        while !bytes.is_empty() {
            let pending = shell.receive(&mut bytes).map_err(|fault| match fault {
                Fault::Incompatible(peer) => failed(&format!(
                    "incompatible shell protocol version {peer} (this Cell speaks version {PROTOCOL_VERSION})"
                )),
                _ => failed("invalid shell frame"),
            })?;
            if let Some(key) = shell.interrupt_key() {
                control.0.set(Interrupt::Armed(key));
            }
            flush(&mut shell).await?;
            let Some(ticket) = pending else { continue };
            shell
                .evaluate(ticket, WORK, FUEL, async |endpoint: &mut Endpoint| {
                    wit_bindgen::yield_async().await;
                    if let Interrupt::Requested(key) = control.0.get() {
                        control.0.set(Interrupt::Idle);
                        if endpoint.interrupt_pending(&key).is_err() {
                            endpoint.disconnect();
                            return;
                        }
                    }
                    control_input(endpoint, std::mem::take(&mut bytes));
                    // No next user action is legal until the final disposition.
                    // Bound input work at each checkpoint to one additional read.
                    match chunks.next().now_or_never() {
                        Some(Some(Ok(chunk))) => control_input(endpoint, &chunk),
                        Some(_) => endpoint.disconnect(),
                        None => {}
                    }
                })
                .await
                .map_err(|_| failed("shell submission lost"))?;
            control.0.set(Interrupt::Idle);
            flush(&mut shell).await?;
        }
    }
    done.await.map_err(|_| failed("shell input completion"))?;
    shell.eof().map_err(|_| failed("shell input disconnected"))
}

struct ShellCell;

impl Guest for ShellCell {
    async fn run() -> Result<(), ()> {
        let control = Control::default();
        let exported: byte_stream::Client = capnp_rpc::new_client(control.clone());
        let guard = system::CompletionGuard::new();
        let done = guard.clone();
        let result = system::serve(exported.client, move |_: membrane::Client| async move {
            session(control).await?;
            done.complete();
            Ok(())
        })
        .await
        .and_then(|_| guard.require("shell"));
        result.map_err(|error| eprintln!("{error}"))
    }
}
system::export!(ShellCell);
