//! Exercise the production reader. Instrument only separate replays of builder output.
use super::{build, executor, fs, timeout, Arc, Builder, Duration, Program, RuntimeEngine};
use cell::{engine::compile_component, proc::FuelScheduler};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod controls;
pub(super) use controls::generated;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Path {
    Library,
    Bulk,
}
use Path::*;

const PIPE: usize = 65536;

enum Probe {
    Blocked(usize),
    FinalCount,
    // Input stream opens, transfers (including EOF), and completion reads.
    Counts(usize, usize, usize),
}
use Probe::*;

async fn instrumented(
    driver: &executor::Client,
    assembler: &executor::Client,
    core: &str,
    probe: Probe,
) -> Vec<u8> {
    let wat = String::from_utf8(build(driver, assembler, "wrap", core).await.unwrap()).unwrap();
    let source = match probe {
        Blocked(capacity) => wat
            .replace(
                r#"(func (export "write")"#,
                r#"(func $emit (export "write")"#,
            )
            .replace(
                "local.get $len call $take",
                &format!(
                    "local.get $len i32.const {capacity} i32.ne if unreachable end
            local.get $len call $take local.tee $status i32.const -1 i32.eq
            if i32.const 16 i32.const 1 call $emit if unreachable end end local.get $status"
                ),
            ),
        // Present the last four bytes and DROPPED in one status. The host
        // must actually observe end before its completion future can resolve.
        FinalCount => {
            let site = "global.get $reader call $complete";
            assert_eq!(wat.matches(site).count(), 1);
            let counted = super::counted(
                &wat,
                "call $finish",
                &[
                    ("call $take", 1),
                    ("global.get $future i32.const 1 call $read", 1),
                ],
            );
            counted.replace(
                site,
                &format!(
                    "{site}
                global.get $reader i32.const 32 i32.const 1 call $take
                global.get $reader call $complete local.tee $status
                i32.const 1 i32.ne if unreachable end
                local.get $status i32.or"
                ),
            )
        }
        // The input future is global. Stdout uses a local future.
        Counts(opens, reads, completions) => super::counted(
            &wat,
            "call $finish",
            &[
                ("call $input", opens),
                ("call $take", reads),
                ("call $stop", opens),
                ("global.get $future call $release", opens),
                ("global.get $future i32.const 1 call $read", completions),
            ],
        ),
    };
    let bytes = build(driver, assembler, "assemble", &source).await.unwrap();
    assert_eq!(bytes, wat::parse_str(&source).unwrap());
    bytes
}

// Both consumers check every byte and report the total in one record.
fn benchmark(path: Path) -> String {
    let byte = r#"
      call $byte local.tee $b i32.const -1 i32.eq br_if $done
      local.get $b local.get $total i32.const 255 i32.and i32.ne if unreachable end
      local.get $total i32.const 1 i32.add local.set $total"#;
    let range = r#"
      i32.const 4112 i32.const 4096 call $some local.tee $n i32.eqz br_if $done
      local.get $n i32.const 4096 i32.gt_u if unreachable end
      i32.const 0 local.set $i
      loop $check
        local.get $i i32.load8_u offset=4112
        local.get $total i32.const 255 i32.and i32.ne if unreachable end
        local.get $total i32.const 1 i32.add local.set $total
        local.get $i i32.const 1 i32.add local.tee $i local.get $n i32.lt_u br_if $check
      end"#;
    let (helpers, step) = match path {
        Library => (include_str!("byte.wat"), byte),
        Bulk => ("", range),
    };
    format!(
        r#"(module
      (import "glia.data.v2" "memory" (memory 1))
      (import "glia.command.v2" "read" (func $some (param i32 i32) (result i32)))
      (import "glia.command.v2" "write" (func $send (param i32 i32) (result i32)))
      {helpers}
      (func (export "glia_main_v2") (result i32)
      (local $total i32) (local $n i32) (local $i i32) (local $b i32)
      block $done loop $more {step} br $more end end
      i32.const 8208 local.get $total i32.store
      i32.const 8208 i32.const 4 call $send))"#
    )
}

pub(super) async fn test(
    engine: RuntimeEngine,
    runtime: &crate::runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    timeout(
        Duration::from_secs(300),
        controls::test(&engine, runtime, driver, assembler),
    )
    .await
    .unwrap();
    let timing = std::env::var_os("GLIA_STDIN_PROBE").is_some();
    for path in [Library, Bulk] {
        let core = benchmark(path);
        let bytes = instrumented(driver, assembler, &core, Counts(1, 257, 1)).await;
        measure(&engine, path, &bytes, &[1024 * 1024], 0).await;
        println!("stdin,{path:?},1048576,opens=1,reads=257,completions=1");
        if timing {
            let bytes = build(driver, assembler, "core", &core).await.unwrap();
            fs::write(format!("target/glia/stdin-{path:?}.wasm"), &bytes).unwrap();
            measure(
                &engine,
                path,
                &bytes,
                &[1, 256, 4096, PIPE, PIPE + 1, 1024 * 1024],
                7,
            )
            .await;
        }
    }
}

async fn measure(engine: &RuntimeEngine, path: Path, bytes: &[u8], sizes: &[usize], rounds: usize) {
    let start = Instant::now();
    let image = Arc::new(compile_component(&engine.engine(), bytes).unwrap());
    if rounds > 0 {
        println!(
            "image,{path:?},{},{}",
            bytes.len(),
            start.elapsed().as_nanos()
        );
    }
    let metrics = engine.fuel_metrics();
    for &n in sizes {
        let input: Vec<_> = (0..=255u8).cycle().take(n).collect();
        for rep in 0..=rounds {
            let (mut tx, rx) = tokio::io::duplex(PIPE);
            let (out, mut reply) = tokio::io::duplex(64);
            let before = metrics.snapshot().oneshot_settled_units;
            let start = Instant::now();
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
                .with_fuel_scheduler(FuelScheduler::new_oneshot(1_000_000_000, 10_000_000, 0))
                .build()
                .await
                .unwrap();
            let mut entered = None;
            let ready = tokio::sync::Notify::new();
            let run = async {
                let status = proc
                    .run_status_borrowed(|| {
                        entered = Some(Instant::now());
                        ready.notify_one();
                    })
                    .await
                    .unwrap();
                assert_eq!(status, 0);
                Instant::now()
            };
            let send = async {
                ready.notified().await;
                tx.write_all(&input).await.unwrap();
                tx.shutdown().await.unwrap();
            };
            let (end, ()) = timeout(Duration::from_secs(30), async {
                tokio::join!(biased; run, send)
            })
            .await
            .unwrap();
            let terminal = proc.terminal_fuel().unwrap();
            drop(proc);
            let mut record = Vec::new();
            timeout(Duration::from_secs(5), reply.read_to_end(&mut record))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(record, (n as u32).to_le_bytes());
            timeout(Duration::from_secs(5), cleanup.wait())
                .await
                .unwrap()
                .unwrap();
            let settled = metrics.snapshot().oneshot_settled_units - before;
            let entered = entered.unwrap();
            if rep > 0 {
                println!(
                    "stdin,{path:?},{n},{rep},{},{},{settled},{terminal:?}",
                    (entered - start).as_nanos(),
                    (end - entered).as_nanos()
                );
            }
        }
    }
}
