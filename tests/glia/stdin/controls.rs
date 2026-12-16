use super::*;
use crate::{invoke, load, runtime};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, ReadBuf};

// Supply all bytes in one host read, followed by either EOF or a real
// AsyncRead error. Host read-ahead can observe the error before the Cell.
struct Source {
    bytes: &'static [u8],
    fail: bool,
}

impl AsyncRead for Source {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.bytes.is_empty() && std::mem::take(&mut self.fail) {
            return Poll::Ready(Err(io::Error::other("stdin probe")));
        }
        buf.put_slice(std::mem::take(&mut self.bytes));
        Poll::Ready(Ok(()))
    }
}

async fn check(
    engine: &RuntimeEngine,
    bytes: &[u8],
    data: &'static [u8],
    fail: bool,
    expected: super::super::Outcome,
) {
    use super::super::Outcome::*;
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(bytes.to_vec()),
        Source { bytes: data, fail },
        tokio::io::sink(),
        tokio::io::sink(),
        crate::support::filesystem_ownership(),
    );
    let cleanup = builder.filesystem_completion();
    let result = builder
        .with_runtime_engine(engine.clone())
        .build()
        .await
        .unwrap()
        .run()
        .await;
    cleanup.wait().await.unwrap();
    match expected {
        Unit => result.unwrap(),
        Failure => assert_eq!(
            result.unwrap_err().to_string(),
            "guest returned non-zero exit status"
        ),
        Fault => assert_eq!(
            result.unwrap_err().downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        ),
        Cancelled => unreachable!(),
    }
}

const BYTE: &str = "call $byte";
const RANGE: &str = "i32.const 4112 i32.const 4096 call $some";

// Require a single-byte response with the writer still open, then gate
// each burst on the preceding echo. No sleeps or close-to-flush dependency.
async fn interactive(engine: &RuntimeEngine, path: Path, bytes: &[u8]) {
    let image = Arc::new(compile_component(&engine.engine(), bytes).unwrap());
    for rep in 0..=7 {
        let (mut tx, rx) = tokio::io::duplex(PIPE);
        let (out, mut reply) = tokio::io::duplex(PIPE);
        let (builder, _handles) = Builder::ordinary(
            Program::Precompiled(image.clone()),
            rx,
            out,
            tokio::io::sink(),
            crate::support::filesystem_ownership(),
        );
        let cleanup = builder.filesystem_completion();
        let mut proc = builder
            .with_runtime_engine(engine.clone())
            .build()
            .await
            .unwrap();
        let ready = tokio::sync::Notify::new();
        let run = proc.run_status_borrowed(|| ready.notify_one());
        let client = async {
            ready.notified().await;
            for burst in [&[0u8][..], &[255, 0, 1], &[128, 42]] {
                let sent = Instant::now();
                tx.write_all(burst).await.unwrap();
                let mut echo = vec![0; burst.len()];
                reply.read_exact(&mut echo).await.unwrap();
                let ns = sent.elapsed().as_nanos();
                assert_eq!(echo, burst);
                if rep > 0 {
                    println!("echo,{path:?},{rep},{},{ns}", burst.len());
                }
            }
            tx.shutdown().await.unwrap();
        };
        let (result, ()) = tokio::join!(biased; run, client);
        assert_eq!(result.unwrap(), 0);
        drop(proc);
        let mut extra = vec![];
        assert_eq!(reply.read_to_end(&mut extra).await.unwrap(), 0);
        cleanup.wait().await.unwrap();
    }
}

async fn open_pipe(engine: &RuntimeEngine, bytes: &[u8], cancel: bool) {
    let (mut tx, rx) = tokio::io::duplex(PIPE);
    let (out, mut reply) = tokio::io::duplex(PIPE);
    let (builder, _handles) = Builder::ordinary(
        Program::Bytes(bytes.to_vec()),
        rx,
        out,
        tokio::io::sink(),
        crate::support::filesystem_ownership(),
    );
    let cleanup = builder.filesystem_completion();
    let proc = builder
        .with_runtime_engine(engine.clone())
        .build()
        .await
        .unwrap();
    if cancel {
        // Only a BLOCKED stream.read emits the marker. Dropping run tears
        // down the Store with both handles outstanding.
        tokio::select! {
            biased;
            result = proc.run() => panic!("read did not block: {result:?}"),
            marker = reply.read_u8() => assert_eq!(marker.unwrap(), 0),
        }
    } else {
        tx.write_all(&[255, 1, 2]).await.unwrap();
        proc.run().await.unwrap();
        assert_eq!(reply.read_u8().await.unwrap(), 255);
    }
    cleanup.wait().await.unwrap();
    // Allow the host's aborted background reader task to finish dropping.
    while tx.write(&[1]).await.is_ok() {
        tokio::task::yield_now().await;
    }
    assert_eq!(reply.read_to_end(&mut vec![]).await.unwrap(), 0);
}

pub(super) async fn test(
    engine: &RuntimeEngine,
    runtime: &runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    use super::super::Outcome::*;
    let compile = async |wat: String| assemble(driver, assembler, &wat).await;
    let copy = component(
        Library,
        r#"
      (local $v i32)
      call $byte local.tee $v i32.const -1 i32.eq if i32.const 0 return end
      local.get $v i32.const -2 i32.eq if i32.const 1 return end
      i32.const 4112 local.get $v i32.store8
      i32.const 4112 i32.const 1 call $send"#,
    );
    let bytes = compile(copy).await;
    fs::write("target/glia/stdin-copy.wasm", &bytes).unwrap();
    let image = load(runtime, "stdin-copy").await.unwrap();
    for data in [&[0u8][..], &[255], &[]] {
        let (status, out, err) = invoke(&image, None, data, false).await.unwrap();
        assert_eq!((status, out.as_slice(), err.len()), (0, data, 0));
    }
    check(engine, &bytes, &[], true, Failure).await;
    open_pipe(engine, &bytes, false).await;

    for path in PATHS {
        let step = if path == Bulk {
            format!("{RANGE} local.set $n")
        } else {
            "i32.const 4112 call $byte local.tee $v i32.store8
             local.get $v i32.const -2 i32.eq if unreachable end
             local.get $v i32.const -1 i32.ne local.set $n"
                .into()
        };
        let echo = component(
            path,
            &format!(
                "(local $n i32) (local $v i32)
            loop $again {step}
              local.get $n i32.eqz if i32.const 0 return end
              i32.const 4112 local.get $n call $send if unreachable end
              br $again end unreachable"
            ),
        );
        interactive(engine, path, &compile(echo).await).await;

        // A nonempty suffix must be visible even when the producer has failed.
        for fail in [false, true] {
            let prefix = match path {
                Bulk => format!(
                    "{RANGE} i32.const 3 i32.ne if unreachable end
                    i32.const 4112 i32.load16_u i32.const 65280 i32.ne if unreachable end
                    i32.const 4114 i32.load8_u i32.const 42 i32.ne if unreachable end"
                ),
                Mixed => format!(
                    "{BYTE} if unreachable end
                    i32.const 4112 i32.const 1 call $some i32.const 1 i32.ne if unreachable end
                    i32.const 4112 i32.load8_u i32.const 255 i32.ne if unreachable end
                    {BYTE} i32.const 42 i32.ne if unreachable end"
                ),
                _ => format!(
                    "{BYTE} if unreachable end
                    {BYTE} i32.const 255 i32.ne if unreachable end
                    {BYTE} i32.const 42 i32.ne if unreachable end"
                ),
            };
            let terminal = if path == Bulk { RANGE } else { BYTE };
            let tag = -i32::from(fail) - i32::from(path != Bulk);
            let sticky = format!("{terminal} i32.const {tag} i32.ne if unreachable end");
            let empty = if matches!(path, Mixed | Bulk) {
                "i32.const 65536 i32.const 0 call $some if unreachable end"
            } else {
                ""
            };
            let body = format!(
                "{prefix} {sticky} {empty} {sticky}
                call $stats i32.const 8216 i32.load i32.const 2 i32.ne"
            );
            check(
                engine,
                &compile(component(path, &body)).await,
                &[0, 255, 42],
                fail,
                Unit,
            )
            .await;
        }
    }

    // A one-byte final chunk followed by a typed failure, caught twice.
    let one = component(
        Library,
        "call $byte i32.const 255 i32.ne if unreachable end
        call $byte i32.const -2 i32.ne if unreachable end
        call $byte i32.const -2 i32.ne",
    );
    check(engine, &compile(one).await, &[255], true, Unit).await;

    let empty = component(
        Bulk,
        "i32.const 65536 i32.const 0 call $some
         call $stats i32.const 8212 i32.load i32.or",
    );
    check(engine, &compile(empty).await, &[], true, Unit).await;
    for (ptr, len) in [(0, 0), (15, 1), (65535, 2), (65537, 0), (-1, 2), (16, -1)] {
        let body = format!("i32.const {ptr} i32.const {len} call $some");
        check(
            engine,
            &compile(component(Bulk, &body)).await,
            &[],
            false,
            Fault,
        )
        .await;
    }

    let blocked = component(Bulk, RANGE)
        .replace("(func (export \"write\")", "(func $emit (export \"write\")")
        .replace(
            "call $take",
            "call $take local.tee $status i32.const -1 i32.eq
            if i32.const 16 i32.const 1 call $emit if unreachable end end local.get $status",
        );
    open_pipe(engine, &compile(blocked).await, true).await;

    let pump = component(
        Bulk,
        &format!(
            "(local $n i32)
        loop $again {RANGE} local.tee $n i32.eqz if i32.const 0 return end
          i32.const 4112 local.get $n call $send if unreachable end
          br $again end unreachable"
        ),
    );
    fs::write("target/glia/stdin-pump.wasm", compile(pump).await).unwrap();
    let image = load(runtime, "stdin-pump").await.unwrap();
    let data: Vec<_> = (0..PIPE * 4 + 3)
        .map(|i| (i ^ (i >> 9) ^ (i >> 16)) as u8)
        .collect();
    let (status, out, err) = invoke(&image, None, &data, false).await.unwrap();
    assert_eq!(status, 0);
    assert!(err.is_empty() && out == data);
    println!("stdin controls passed");
}
