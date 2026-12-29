//! Exercise the library in isolation and through the statically composed Cell.
use super::pipes;
use glia_shell::{
    transport::{Action, Change, Client, Event},
    Outcome, PasteFraming,
};
use std::{collections::VecDeque, num::NonZeroU64};
use wasmtime::{Config, Engine, Instance, Module, Store};
use ww::system_capnp::{byte_stream, runtime};

#[test]
fn shell_roots_reject_stale_handles_and_retain_aliases() -> wasmtime::Result<()> {
    let engine = Engine::new(Config::new().wasm_gc(true))?;
    let module = Module::new(&engine, include_str!("../../glia/shell-cell/heap.wat"))?;
    let mut store = Store::new(&engine, ());
    let heap = Instance::new(&mut store, &module, &[])?;
    let reserve = heap.get_typed_func::<(), i64>(&mut store, "reserve")?;
    let put = heap.get_typed_func::<(i64, i32), i32>(&mut store, "put")?;
    let alias = heap.get_typed_func::<(i64, i64), i32>(&mut store, "alias")?;
    let read = heap.get_typed_func::<i64, i64>(&mut store, "read")?;
    let release = heap.get_typed_func::<i64, i32>(&mut store, "release")?;

    for invalid in [0, -1] {
        assert_eq!(read.call(&mut store, invalid)?, -1);
        assert_eq!(put.call(&mut store, (invalid, 42))?, 0);
        assert_eq!(release.call(&mut store, invalid)?, 0);
    }

    let mut roots = Vec::new();
    for _ in 0..4096 {
        let handle = reserve.call(&mut store, ())?;
        assert_ne!(handle, 0);
        roots.push(handle);
    }
    assert_eq!(reserve.call(&mut store, ())?, 0);

    store.gc(None)?;
    let original = roots[0];
    let saved = roots[1];
    assert_eq!(read.call(&mut store, original)?, -1);
    assert_eq!(alias.call(&mut store, (saved, original))?, 0);
    assert_eq!(put.call(&mut store, (original, -1))?, 1);
    assert_eq!(put.call(&mut store, (original, 0))?, 0);
    assert_eq!(alias.call(&mut store, (saved, original))?, 1);
    assert_eq!(alias.call(&mut store, (saved, original))?, 0);
    assert_eq!(put.call(&mut store, (saved, 3))?, 0);
    assert_eq!(release.call(&mut store, original)?, 1);
    assert_eq!(release.call(&mut store, original)?, 0);
    assert_eq!(read.call(&mut store, original)?, -1);

    // Reuse the only free slot. No operation on the old handle can touch it.
    let replacement = reserve.call(&mut store, ())?;
    assert_ne!(replacement, 0);
    assert_ne!(replacement, original);
    roots[0] = replacement;
    assert_eq!(put.call(&mut store, (original, 123))?, 0);
    assert_eq!(alias.call(&mut store, (original, saved))?, 0);
    assert_eq!(put.call(&mut store, (replacement, i32::MIN))?, 1);
    assert_eq!(alias.call(&mut store, (roots[2], original))?, 0);
    assert_eq!(put.call(&mut store, (roots[2], 0))?, 1);
    assert_eq!(read.call(&mut store, original)?, -1);
    assert_eq!(release.call(&mut store, original)?, 0);
    assert_eq!(reserve.call(&mut store, ())?, 0);

    store.gc(None)?;
    assert_eq!(read.call(&mut store, saved)?, i64::from(u32::MAX));
    assert_eq!(read.call(&mut store, replacement)?, 1 << 31);
    assert_eq!(read.call(&mut store, roots[2])?, 0);
    for root in roots {
        assert_eq!(release.call(&mut store, root)?, 1);
    }
    Ok(())
}

struct Probe {
    client: Client,
    stdin: byte_stream::Client,
    stdout: byte_stream::Client,
    events: VecDeque<Event>,
}

impl Probe {
    async fn send(&mut self) -> capnp::Result<()> {
        while let Some(frame) = self.client.next_write().unwrap() {
            for part in frame.chunks(13) {
                let mut write = self.stdin.write_request();
                write.get().set_data(part);
                write.send().promise.await?;
            }
        }
        Ok(())
    }
    async fn recv(&mut self) -> capnp::Result<Event> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(event);
            }
            let mut read = self.stdout.read_request();
            read.get().set_max_bytes(7);
            let reply = read.send().promise.await?;
            let mut bytes = reply.get()?.get_data()?;
            assert!(!bytes.is_empty(), "unexpected EOF");
            while !bytes.is_empty() {
                let before = bytes.len();
                if let Some(event) = self.client.receive(&mut bytes).unwrap() {
                    self.events.push_back(event);
                }
                assert!(bytes.len() < before);
            }
        }
    }
    async fn exchange(&mut self) -> capnp::Result<()> {
        self.send().await?;
        assert!(matches!(self.recv().await?, Event::Ready));
        let mut draft = 0;
        for (i, (text, expected)) in [
            ("let x = 21", Some("21")),
            ("let saved = x", Some("21")),
            ("let add n = x + n", Some("<fun>")),
            ("let old = add", Some("<fun>")),
            ("let x = 99", Some("99")),
            ("let add n = n * 2", Some("<fun>")),
            ("let x = x + ()", None),
            ("old saved", Some("42")),
            ("let old = add", Some("<fun>")),
            ("let y = 8", Some("8")),
            ("saved + x", Some("120")),
        ]
        .into_iter()
        .enumerate()
        {
            let ticket = i as u32 + 1;
            self.client
                .request(Action::Edit {
                    range: 0..draft,
                    text,
                })
                .unwrap();
            self.send().await?;
            assert_eq!(self.recv().await?, Event::Draft(Change::Applied));
            self.client.request(Action::Enter(text.len())).unwrap();
            self.send().await?;
            assert_eq!(self.recv().await?, Event::Pending(ticket));
            let outcome = if expected.is_some() {
                Outcome::Consumed
            } else {
                Outcome::Rejected
            };
            assert_eq!(self.recv().await?, Event::Finished(ticket, outcome));
            let display = self.client.take_display().unwrap().text;
            if let Some(result) = expected {
                assert!(
                    display.ends_with(&format!(" = {result}")),
                    "{text}: {display}"
                );
                draft = 0;
            } else {
                assert!(display.contains("error:"), "{display}");
                draft = text.len();
            }
        }
        self.client.request(Action::Eof(0)).unwrap();
        self.send().await?;
        assert!(matches!(self.recv().await?, Event::Closed));
        assert!(self.events.is_empty());
        self.stdin.close_request().send().promise.await?;
        assert!(pipes::collect(self.stdout.clone()).await?.is_empty());
        self.client.eof().unwrap();
        Ok(())
    }
}

pub(super) async fn persistent_cell(runtime: &runtime::Client) -> anyhow::Result<()> {
    let image = super::load(runtime, "shell").await?;
    let (_, epoch) = tokio::sync::watch::channel(authority::Epoch::zero());
    let mut spawn = image.spawn_request();
    spawn
        .get()
        .set_membrane(authority::membrane_client(epoch, b"shell"));
    spawn.get().set_pipe_stderr(true);
    let child = spawn.send().promise.await?.get()?.get_process()?;
    let mut probe = Probe {
        client: Client::new(NonZeroU64::new(1).unwrap(), PasteFraming::Reliable),
        stdin: child.stdin_request().send().pipeline.get_stream(),
        stdout: child.stdout_request().send().pipeline.get_stream(),
        events: VecDeque::new(),
    };
    let stderr = child.stderr_request().send().pipeline.get_stream();
    let ((), errors, waited) = tokio::try_join!(
        probe.exchange(),
        pipes::collect(stderr),
        child.wait_request().send().promise
    )?;
    let code = waited.get()?.get_exit_code();
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&errors));
    assert!(errors.is_empty());
    Ok(())
}
