use super::super::{build, Inject, Observed, Outcome, Writer};
use super::{control, executor, ALEMBIC};
use cell::{engine::RuntimeEngine, Builder, Program};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use tokio::{io::AsyncWrite, sync::Notify, time::timeout};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sink {
    Accept,
    Short,
    FailSuffix,
    BlockSuffix,
    FailFlush,
    BlockFlush,
}

struct Output(Sink, Writer);

impl AsyncWrite for Output {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Self(mode, writer) = self.get_mut();
        if matches!(mode, Sink::Short | Sink::FailSuffix | Sink::BlockSuffix) {
            let mut observed = writer.observed.lock().unwrap();
            if observed.attempts == 1 {
                assert_eq!(bytes, &ALEMBIC[2..]);
                match mode {
                    Sink::FailSuffix => {
                        observed.attempts += 1;
                        return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
                    }
                    Sink::BlockSuffix => {
                        writer.blocked.notify_one();
                        return Poll::Pending;
                    }
                    _ => {}
                }
            }
            drop(observed);
            return Pin::new(writer).poll_write(cx, &bytes[..bytes.len().min(2)]);
        }
        Pin::new(writer).poll_write(cx, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().1).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().1).poll_shutdown(cx)
    }
}

async fn check(
    engine: &RuntimeEngine,
    bytes: &[u8],
    mode: Sink,
    expected: Outcome,
    output: &[u8],
    attempts: usize,
) {
    let observed = Arc::new(Mutex::new(Observed::default()));
    let blocked = Arc::new(Notify::new());
    let writer = Writer {
        injection: match mode {
            Sink::FailFlush => Inject::Flush,
            Sink::BlockFlush => Inject::Block,
            _ => Inject::Accept,
        },
        observed: observed.clone(),
        blocked: blocked.clone(),
    };
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(bytes.to_vec()),
        tokio::io::empty(),
        Output(mode, writer),
        tokio::io::sink(),
        crate::support::filesystem_ownership(),
    );
    let completion = builder.filesystem_completion();
    let result = timeout(Duration::from_secs(30), async {
        let proc = builder
            .with_runtime_engine(engine.clone())
            .build()
            .await
            .unwrap();
        let result = tokio::select! {
            result = proc.run() => Some(result),
            () = blocked.notified() => None,
        };
        completion.wait().await.unwrap();
        result
    })
    .await
    .expect("bulk command or cleanup timed out");
    let observed = Arc::into_inner(observed)
        .expect("Cell retained stdout")
        .into_inner()
        .unwrap();
    assert_eq!(observed.bytes, output, "{mode:?}");
    assert_eq!(observed.attempts, attempts, "{mode:?}");
    match expected {
        Outcome::Cancelled => assert!(result.is_none()),
        Outcome::Unit => result.unwrap().unwrap(),
        Outcome::Failure => assert_eq!(
            result.unwrap().unwrap_err().to_string(),
            "guest returned non-zero exit status"
        ),
        Outcome::Fault => assert_eq!(
            result
                .unwrap()
                .unwrap_err()
                .downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        ),
    }
}

pub(super) async fn test(
    engine: RuntimeEngine,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    use Outcome::*;
    use Sink::*;
    let assemble = async |wat: String| build(driver, assembler, "assemble", &wat).await.unwrap();
    let send = "i32.const 16 i32.const 6 call $send";
    let wat = control(send);
    let command = assemble(wat.clone()).await;
    for (mode, outcome, len, attempts) in [
        (Short, Unit, 6, 3),
        (FailSuffix, Failure, 2, 2),
        (BlockSuffix, Cancelled, 2, 1),
        (FailFlush, Failure, 6, 1),
        (BlockFlush, Cancelled, 6, 1),
    ] {
        check(&engine, &command, mode, outcome, &ALEMBIC[..len], attempts).await;
    }

    // The second write is explicit and runs only after catching tag 1.
    let catch = assemble(control(&format!(
        "{send} i32.const 1 i32.ne if unreachable end
         i32.const 21 i32.const 1 call $send"
    )))
    .await;
    check(&engine, &catch, FailSuffix, Unit, &[0xe2, 0x9a, 0x8f], 3).await;

    let byte = assemble(control(
        "i32.const 16 i32.const 1 call $send i32.const 1 i32.ne",
    ))
    .await;
    check(&engine, &byte, FailFlush, Unit, &ALEMBIC[..1], 1).await;

    // Isolate zero progress with successful completion, then full transfer
    // with failed completion. Wasmtime normally reports flush failure twice.
    let transfer = "local.get $writer call $complete";
    assert_eq!(wat.matches(transfer).count(), 1);
    for (status, mode) in [(0, Accept), (6 << 4, FailFlush)] {
        let bytes =
            assemble(wat.replace(transfer, &format!("{transfer} drop i32.const {status}"))).await;
        check(&engine, &bytes, mode, Failure, ALEMBIC, 1).await;
    }

    let ordered = assemble(control(
        "i32.const 16 i32.const 1 call $send if unreachable end
         i32.const 65536 i32.const 0 call $send if unreachable end
         i32.const 17 i32.const 5 call $send",
    ))
    .await;
    check(&engine, &ordered, Accept, Unit, ALEMBIC, 2).await;
    for (ptr, len) in [(15, 1), (65535, 2), (65537, 0), (-1, 2), (16, -1)] {
        let bytes = assemble(control(&format!(
            "i32.const {ptr} i32.const {len} call $send"
        )))
        .await;
        check(&engine, &bytes, Accept, Fault, &[], 0).await;
    }
}
