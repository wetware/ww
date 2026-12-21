//! One ordinary process per source, with no tool grants or test framing.
use super::{timeout, Duration, TickedExecutor, STAGE_LIMIT};
use ::cell::{
    engine::{compile_component, RuntimeEngine},
    proc::{FuelScheduler, TerminalFuel},
    sched::MAX_COMPONENT_BYTES,
    Builder, Program,
};
use std::{
    fs, io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Instant,
};
use tokio::{
    io::{duplex, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf},
    sync::{oneshot, Notify},
};
use wasmparser::{Parser, Payload};

const DIAGNOSTICS: usize = 16 * 1024;
const FUEL: u64 = 2_000_000_000;

pub(super) struct Frontend {
    engine: RuntimeEngine,
    image: Arc<wasmtime::component::Component>,
    metered: bool,
}

pub(super) struct Sample {
    pub output: Result<String, String>,
    pub fuel: u64,
    pub exact: bool,
    pub metrics: String,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    Input,
    Output,
    CaptureLimit,
    Prefix,
    Flush,
    Cancel,
    Diagnostics,
    Fuel,
}

// A rejected, interrupted or incomplete transfer has no artifact, even if
// stdout happens to contain a complete module when the final flush fails.
struct Capture {
    status: Option<anyhow::Result<i32>>,
    sent: io::Result<()>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    overflow: bool,
    settled: u64,
    terminal: Option<TerminalFuel>,
}

impl Capture {
    fn accepted(&self) -> bool {
        matches!(self.status, Some(Ok(0))) && self.sent.is_ok() && !self.overflow
    }

    fn assert_rejected(&self) {
        let error = self.status.as_ref().unwrap().as_ref().unwrap_err();
        assert_eq!(error.to_string(), "guest returned non-zero exit status");
    }
}

impl Frontend {
    pub(super) fn new(pool: &TickedExecutor, name: &str) -> Self {
        let start = Instant::now();
        let bytes = fs::read(format!("target/glia/{name}.wasm")).unwrap();
        assert!(bytes.len() <= MAX_COMPONENT_BYTES);
        let mut memories = vec![];
        for p in Parser::new(0).parse_all(&bytes) {
            if let Payload::MemorySection(section) = p.unwrap() {
                for memory in section {
                    let memory = memory.unwrap();
                    assert_eq!(memory.maximum, Some(2048));
                    memories.push(memory.initial);
                }
            }
        }
        assert_eq!(memories.len(), 1);
        let engine = pool.runtime_engine();
        let image = Arc::new(compile_component(&engine.engine(), &bytes).unwrap());
        eprintln!(
            "{name} bytes={} min_pages={} max_pages=2048 prepare_us={}",
            bytes.len(),
            memories[0],
            start.elapsed().as_micros()
        );
        Self {
            engine,
            image,
            metered: name == "frontend-meter",
        }
    }

    pub(super) async fn run(&self, source: &[u8]) -> Sample {
        let r = self.capture(source, Fault::None).await;
        let (fuel, exact) = match r.terminal {
            // Exact retirements already contribute to the settled counter.
            Some(TerminalFuel::LowerBound(x)) => (r.settled + x, false),
            Some(TerminalFuel::Exact(_) | TerminalFuel::NoLiveGrant) => (r.settled, true),
            _ => panic!("missing frontend fuel evidence"),
        };
        let success = r.accepted();
        assert!(!r.overflow, "frontend stream exceeded its capture limit");
        if !success {
            r.assert_rejected();
            assert!(
                r.stdout.is_empty(),
                "frontend rejected after publishing bytes"
            );
            assert!(
                !r.stderr.is_empty(),
                "frontend rejected without a diagnostic"
            );
        }
        let stderr = String::from_utf8(r.stderr).unwrap();
        let (output, metrics) = if success {
            assert!(!r.stdout.is_empty());
            if self.metered {
                assert_eq!(stderr.lines().count(), 1, "{stderr}");
            } else {
                assert!(stderr.is_empty(), "{stderr}");
            }
            (Ok(String::from_utf8(r.stdout).unwrap()), stderr)
        } else {
            (Err(stderr), String::new())
        };
        Sample {
            output,
            fuel,
            exact,
            metrics,
        }
    }

    async fn capture(&self, source: &[u8], fault: Fault) -> Capture {
        let (mut tx, rx) = duplex(65536);
        let (out, reply) = duplex(4096);
        let (err, diagnostics) = duplex(4096);
        let diagnostics = (fault != Fault::Diagnostics).then_some(diagnostics);
        let blocked = Arc::new(Notify::new());
        let (builder, _handles) = Builder::ordinary(
            Program::Precompiled(self.image.clone()),
            rx.chain(End(fault == Fault::Input)),
            Destination {
                pipe: out,
                fault,
                blocked: blocked.clone(),
            },
            err,
            crate::support::filesystem_ownership(),
        );
        let cleanup = builder.filesystem_completion();
        let metrics = self.engine.fuel_metrics();
        let before = metrics.snapshot().oneshot_settled_units;
        let budget = if fault == Fault::Fuel { 1_337 } else { FUEL };
        let (ready, admitted) = oneshot::channel();
        let execute = async {
            let mut proc = builder
                .with_runtime_engine(self.engine.clone())
                .with_fuel_scheduler(FuelScheduler::new_oneshot(budget, 10_000_000, 0))
                .build()
                .await
                .unwrap();
            let status = tokio::select! {
                result = proc.run_status_borrowed(|| ready.send(()).unwrap()) => Some(result),
                () = blocked.notified() => None,
            };
            let terminal = proc.terminal_fuel();
            drop(proc);
            timeout(Duration::from_secs(5), cleanup.wait())
                .await
                .unwrap()
                .unwrap();
            (status, terminal)
        };
        let send = async {
            if admitted.await.is_err() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            tx.write_all(source).await?;
            tx.shutdown().await
        };
        let errors = async {
            match diagnostics {
                Some(pipe) => collect(pipe, DIAGNOSTICS).await,
                None => (Vec::new(), false),
            }
        };
        // A large core can fill the pipe long before the guest returns.
        let limit = if fault == Fault::CaptureLimit {
            4
        } else {
            STAGE_LIMIT
        };
        let ((status, terminal), sent, (stdout, out_over), (stderr, err_over)) =
            timeout(Duration::from_secs(30), async {
                tokio::join!(execute, send, collect(reply, limit), errors)
            })
            .await
            .expect("frontend transfer or cleanup timed out");
        let settled = metrics.snapshot().oneshot_settled_units - before;
        Capture {
            status,
            sent,
            stdout,
            stderr,
            overflow: out_over || err_over,
            settled,
            terminal,
        }
    }

    pub(super) async fn faults(&self) {
        for source in [
            b"let main () = ()".as_slice(),
            super::arithmetic::NESTED.as_bytes(),
        ] {
            self.transfer_faults(source).await;
        }
    }

    async fn transfer_faults(&self, input: &[u8]) {
        let expected = self.run(input).await.output.unwrap();
        for fault in [
            Fault::Input,
            Fault::Output,
            Fault::CaptureLimit,
            Fault::Prefix,
            Fault::Flush,
            Fault::Cancel,
            Fault::Diagnostics,
            Fault::Fuel,
        ] {
            let source = if fault == Fault::Diagnostics {
                b"let"
            } else {
                input
            };
            let r = self.capture(source, fault).await;
            assert!(!r.accepted(), "{fault:?}");
            assert_eq!(r.overflow, fault == Fault::CaptureLimit);
            match fault {
                Fault::CaptureLimit => assert!(matches!(r.status, Some(Ok(0)))),
                Fault::Cancel => assert!(r.status.is_none()),
                Fault::Fuel => {
                    let error = r.status.unwrap().unwrap_err();
                    assert!(
                        format!("{error:#}").contains("one-shot total fuel authority exhausted")
                    );
                }
                _ => r.assert_rejected(),
            }
            match fault {
                Fault::CaptureLimit | Fault::Prefix => {
                    assert_eq!(r.stdout, &expected.as_bytes()[..4])
                }
                Fault::Flush | Fault::Cancel => assert_eq!(r.stdout, expected.as_bytes()),
                _ => assert!(r.stdout.is_empty()),
            }
            if fault == Fault::Input {
                assert!(r.sent.is_ok());
                assert!(String::from_utf8_lossy(&r.stderr).contains("stdin Completion"));
            }
            eprintln!(
                "frontend rejected {fault:?} retained_bytes={}",
                r.stdout.len()
            );
        }
        assert_eq!(self.run(input).await.output.unwrap(), expected);
    }
}

async fn collect(mut pipe: DuplexStream, limit: usize) -> (Vec<u8>, bool) {
    let mut bytes = vec![];
    (&mut pipe)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .unwrap();
    let overflow = bytes.len() > limit;
    if overflow {
        bytes.truncate(limit);
        // Keep the producer live through its terminal flush and cleanup.
        tokio::io::copy(&mut pipe, &mut tokio::io::sink())
            .await
            .unwrap();
    }
    (bytes, overflow)
}

// After valid bytes, report either EOF or a terminal transport failure.
struct End(bool);
impl AsyncRead for End {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        _: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if std::mem::take(&mut self.0) {
            Poll::Ready(Err(io::Error::other("failed stdin completion")))
        } else {
            Poll::Ready(Ok(()))
        }
    }
}

struct Destination {
    pipe: DuplexStream,
    fault: Fault,
    blocked: Arc<Notify>,
}

impl AsyncWrite for Destination {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.fault {
            Fault::Output => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            Fault::Prefix => {
                let sent = Pin::new(&mut self.pipe).poll_write(cx, &data[..data.len().min(4)]);
                if sent.is_ready() {
                    self.fault = Fault::Output;
                }
                sent
            }
            _ => Pin::new(&mut self.pipe).poll_write(cx, data),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.fault {
            Fault::Flush => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
            Fault::Cancel => {
                self.blocked.notify_one();
                Poll::Pending
            }
            _ => Pin::new(&mut self.pipe).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}
