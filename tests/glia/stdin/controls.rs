use super::super::Outcome;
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
    expected: Outcome,
) {
    use Outcome::*;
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

// Require a single-byte response with the writer still open, then gate
// each burst on the preceding echo. No sleeps or close-to-flush dependency.
async fn interactive(engine: &RuntimeEngine, bytes: &[u8]) {
    let image = Arc::new(compile_component(&engine.engine(), bytes).unwrap());
    let rounds = if std::env::var_os("GLIA_STDIN_PROBE").is_some() {
        7
    } else {
        0
    };
    for rep in 0..=rounds {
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
                    println!("echo,Bulk,{rep},{},{ns}", burst.len());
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

fn read_only(body: &str) -> String {
    format!(
        r#"(module
        (import "glia.data.v2" "memory" (memory 1))
        (import "glia.command.v2" "read" (func $read (param i32 i32) (result i32)))
        (func (export "glia_main_v2") (result i32) {body}))"#
    )
}

pub(super) async fn test(
    engine: &RuntimeEngine,
    runtime: &runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    use Outcome::*;
    let compile = async |core: &str| build(driver, assembler, "core", core).await.unwrap();
    let copy = include_str!("../abi/copy-byte.wat");
    let bytes = compile(copy).await;
    super::super::check_interface(
        &bytes,
        &[
            "wasi:cli/types@0.3.0",
            "wasi:cli/stdin@0.3.0",
            "wasi:cli/stdout@0.3.0",
        ],
    );
    fs::write("target/glia/copy-byte.wasm", &bytes).unwrap();
    let image = load(runtime, "copy-byte").await.unwrap();
    // Each invoke spawns first, then writes stdin to the same loaded image.
    for data in [&[0u8][..], &[255], &[]] {
        let (status, out, err) = invoke(&image, None, data, false).await.unwrap();
        assert_eq!((status, out.as_slice(), err.len()), (0, data, 0));
    }
    check(engine, &bytes, &[], true, Failure).await;
    open_pipe(engine, &bytes, false).await;
    let early = instrumented(driver, assembler, copy, Counts(1, 1, 0)).await;
    open_pipe(engine, &early, false).await;

    // Request more than one transfer. Check each positive count and reuse
    // the same destination for bulk output while the input stream is open.
    let pump = r#"(module
        (import "glia.data.v2" "memory" (memory 2 2))
        (import "glia.command.v2" "read" (func $read (param i32 i32) (result i32)))
        (import "glia.command.v2" "write" (func $send (param i32 i32) (result i32)))
        (func (export "glia_main_v2") (result i32) (local $n i32)
          loop $again
            i32.const 32 i32.const 131040 call $read local.tee $n
            i32.eqz if i32.const 0 return end
            local.get $n i32.const 65536 i32.gt_u if unreachable end
            i32.const 32 local.get $n call $send if unreachable end
            br $again
          end unreachable))"#;
    let bytes = compile(pump).await;
    interactive(engine, &bytes).await;
    fs::write("target/glia/stdin-pump.wasm", bytes).unwrap();
    let image = load(runtime, "stdin-pump").await.unwrap();
    let data: Vec<_> = (0..PIPE * 4 + 3)
        .map(|i| (i ^ (i >> 9) ^ (i >> 16)) as u8)
        .collect();
    let (status, out, err) = invoke(&image, None, &data, false).await.unwrap();
    assert_eq!(status, 0);
    assert!(err.is_empty() && out == data);

    let blocked = instrumented(driver, assembler, pump, Blocked(65536)).await;
    open_pipe(engine, &blocked, true).await;

    let empty = read_only("i32.const 65536 i32.const 0 call $read");
    let bytes = instrumented(driver, assembler, &empty, Counts(0, 0, 0)).await;
    check(engine, &bytes, &[], true, Unit).await;

    // An empty request on an active reader must not consume the next byte.
    // Catch the error twice after receiving the final byte.
    let one = read_only(
        "i32.const 16 i32.const 1 call $read i32.const 1 i32.ne if unreachable end
         i32.const 16 i32.load8_u i32.const 42 i32.ne if unreachable end
         i32.const 65536 i32.const 0 call $read if unreachable end
         i32.const 16 i32.const 1 call $read i32.const 1 i32.ne if unreachable end
         i32.const 16 i32.load8_u i32.const 255 i32.ne if unreachable end
         i32.const 16 i32.const 1 call $read i32.const -1 i32.ne if unreachable end
         i32.const 16 i32.const 1 call $read i32.const -1 i32.ne",
    );
    let bytes = instrumented(driver, assembler, &one, Counts(1, 3, 1)).await;
    check(engine, &bytes, &[42, 255], true, Unit).await;

    let data = &[0, 255, 42, 128];
    for fail in [false, true] {
        let terminal = -i32::from(fail);
        let caller = format!(
            include_str!("caller.wat.in"),
            byte = include_str!("byte.wat"),
            terminal = terminal,
        );
        let bytes = compile(&caller).await;
        super::super::check_interface(&bytes, &["wasi:cli/types@0.3.0", "wasi:cli/stdin@0.3.0"]);
        check(engine, &bytes, data, fail, Unit).await;
        let counted = instrumented(driver, assembler, &caller, Counts(1, 2, 1)).await;
        check(engine, &counted, data, fail, Unit).await;

        // A short transfer must leave the unconfirmed suffix untouched.
        let raw = read_only(&format!(
            "i32.const 16 i32.const 77 i32.const 8 memory.fill
            i32.const 16 i32.const 8 call $read i32.const 4 i32.ne if unreachable end
            i32.const 16 i32.load i32.const 0x802aff00 i32.ne if unreachable end
            i32.const 20 i32.load i32.const 0x4d4d4d4d i32.ne if unreachable end
            i32.const 16 i32.const 8 call $read i32.const {terminal} i32.ne if unreachable end
            i32.const 16 i32.const 0 call $read if unreachable end
            i32.const 16 i32.const 8 call $read i32.const {terminal} i32.ne"
        ));
        check(engine, &compile(&raw).await, data, fail, Unit).await;
        let final_count = instrumented(driver, assembler, &raw, FinalCount).await;
        check(engine, &final_count, data, fail, Unit).await;
    }

    for (ptr, len) in [(0, 0), (15, 1), (65535, 2), (65537, 0), (-1, 2), (16, -1)] {
        let core = read_only(&format!("i32.const {ptr} i32.const {len} call $read"));
        check(engine, &compile(&core).await, &[], false, Fault).await;
    }
    // Even an empty request after EOF or ReadError must validate its pointer.
    let invalid = read_only(
        "i32.const 16 i32.const 1 call $read drop
         i32.const 15 i32.const 0 call $read",
    );
    let bytes = compile(&invalid).await;
    for fail in [false, true] {
        check(engine, &bytes, &[], fail, Fault).await;
    }
    println!("stdin controls passed");
}

// Reuse the same host faults and cleanup checks on compiler output.
pub(in crate::core_commands) async fn generated(
    engine: &RuntimeEngine,
    driver: &executor::Client,
    assembler: &executor::Client,
    core: &str,
    echo: &[u8],
    repeated: &[u8],
    repeated_text: &str,
) {
    use super::super::{check_input, Inject::*, Outcome::*};
    open_pipe(engine, echo, false).await;
    let counted = instrumented(driver, assembler, repeated_text, Counts(1, 2, 1)).await;
    for fail in [false, true] {
        let outcome = if fail { Failure } else { Unit };
        check(engine, &counted, &[0, 255], fail, outcome).await;
    }
    let blocked = instrumented(driver, assembler, core, Blocked(4096)).await;
    open_pipe(engine, &blocked, true).await;
    eprintln!("echo blocked read cancelled, pipes closed and filesystem cleanup complete");
    for (image, data, fail, injection, outcome, output) in [
        (echo, &[][..], true, Accept, Failure, &[][..]),
        (echo, &[255][..], false, Write, Failure, &[][..]),
        (echo, &[255][..], false, Flush, Failure, &[255][..]),
        (
            echo,
            &[255][..],
            false,
            BlockCompletion(1),
            Cancelled,
            &[255][..],
        ),
        (echo, &[0, 255][..], true, Accept, Unit, &[0][..]),
        (
            repeated,
            &[0, 255][..],
            true,
            Accept,
            Failure,
            &[0, 255][..],
        ),
        (repeated, &[0, 255][..], false, Accept, Unit, &[0, 255][..]),
    ] {
        let obs = check_input(
            engine.clone(),
            image,
            outcome,
            injection,
            Source { bytes: data, fail },
        )
        .await;
        assert_eq!(obs.bytes, output);
        assert_eq!(
            obs.attempts,
            if injection == Write { 1 } else { output.len() }
        );
        let outcome = match outcome {
            Unit => "success",
            Failure => "WIT error",
            Cancelled => "cancelled",
            Fault => unreachable!(),
        };
        eprintln!("echo host input={data:02x?} fail_read={fail} output={injection:?} bytes={output:02x?} outcome={outcome} attempts={} flushes={}",obs.attempts,obs.flushes);
    }
}
