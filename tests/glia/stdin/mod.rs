//! Test-only complete components. The production builder never accepts these imports.
use super::{build, executor, fs, timeout, Arc, Builder, Duration, Program, RuntimeEngine};
use cell::{engine::compile_component, proc::FuelScheduler};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod controls;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Path {
    Scalar,
    Library,
    Bulk,
    Mixed,
}
use Path::*;
const PATHS: [Path; 4] = [Scalar, Library, Bulk, Mixed];
const PIPE: usize = 65536;

fn insert(wat: &mut String, before: &str, extra: &str) {
    assert_eq!(wat.matches(before).count(), 1, "{before}");
    wat.insert_str(wat.find(before).unwrap(), extra);
}

fn component(path: Path, body: &str) -> String {
    // Share production stdout, memory, completion and wait code verbatim.
    let mut io = format!(
        include_str!("../../../glia/driver/src/stdout.wat.in"),
        pages = 1
    );
    insert(
        &mut io,
        "(core func $new",
        r#"
      (import "wasi:cli/stdin@0.3.0" (instance $stdin
        (export "error-code" (type $err (eq $error)))
        (export "read-via-stream" (func
          (result (tuple (stream u8) (future (result (error $err)))))))))
      (core func $input (canon lower (func $stdin "read-via-stream") (memory $mem)))
      (core func $take (canon stream.read $bytes async (memory $mem)))
      (core func $stop (canon stream.drop-readable $bytes))
    "#,
    );
    insert(
        &mut io,
        "(import \"\" \"set\"",
        r#"
      (import "" "input" (func $input (param i32)))
      (import "" "take" (func $take (param i32 i32 i32) (result i32)))
      (import "" "stop" (func $stop (param i32)))
    "#,
    );
    insert(
        &mut io,
        "(export \"set\"",
        r#"
      (export "input" (func $input)) (export "take" (func $take)) (export "stop" (func $stop))
    "#,
    );
    let mut adapter = include_str!("input.wat").to_owned();
    let mut imports = String::new();
    if matches!(path, Scalar | Mixed) {
        adapter.push_str(include_str!("byte.wat"));
        adapter.push_str(r#"(export "read_byte" (func $byte))"#);
        imports.push_str(r#"(import "glia.command.v2" "read_byte" (func $byte (result i32)))"#);
    }
    if path != Scalar {
        adapter.push_str(if path == Mixed {
            include_str!("mixed.wat")
        } else {
            r#"(export "read" (func $some))"#
        });
        imports.push_str(
            r#"(import "glia.command.v2" "read" (func $some (param i32 i32) (result i32)))"#,
        );
    }
    insert(&mut io, "(func $complete ", &adapter);
    let library = if path == Library {
        include_str!("byte.wat")
    } else {
        ""
    };
    let mut command = format!(
        include_str!("../../../glia/driver/src/command.wat.in"),
        app = io
    );
    insert(
        &mut command,
        "(func (export \"run\")",
        r#"(import "" "finish" (func $finish))"#,
    );
    insert(&mut command, "local.tee $tag", "call $finish ");
    insert(
        &mut command,
        "(export \"done\"",
        r#"(export "finish" (func $io "finish"))"#,
    );
    format!(
        r#"(component (core module
      (import "glia.data.v2" "memory" (memory 1))
      (import "glia.command.v2" "write" (func $send (param i32 i32) (result i32)))
      (import "glia.command.v2" "stats" (func $stats))
      {imports} {library}
      (func (export "glia_main_v2") (result i32) {body}))
      {command}"#
    )
}

async fn assemble(driver: &executor::Client, assembler: &executor::Client, wat: &str) -> Vec<u8> {
    let encoded = wat::parse_str(wat).unwrap();
    let bytes = build(driver, assembler, "assemble", wat).await.unwrap();
    assert_eq!(bytes, encoded);
    bytes
}

// Check the same repeating binary sequence on all paths. Return consumed
// length, opens and stream reads in one fixed-size stdout record.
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
    let step = match path {
        Scalar | Library => byte.into(),
        Bulk => range.into(),
        Mixed => format!("{byte} {range}"),
    };
    component(
        path,
        &format!(
            r#"
      (local $total i32) (local $n i32) (local $i i32) (local $b i32)
      block $done loop $more {step} br $more end end
      i32.const 8208 local.get $total i32.store
      call $stats i32.const 8208 i32.const 12 call $send"#
        ),
    )
}

pub(super) async fn test(
    engine: RuntimeEngine,
    runtime: &crate::runtime::Client,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    timeout(
        Duration::from_secs(120),
        controls::test(&engine, runtime, driver, assembler),
    )
    .await
    .unwrap();
    for path in PATHS {
        let wat = benchmark(path);
        fs::write(format!("target/glia/stdin-{path:?}.wat"), &wat).unwrap();
        let bytes = assemble(driver, assembler, &wat).await;
        fs::write(format!("target/glia/stdin-{path:?}.wasm"), &bytes).unwrap();
        let start = Instant::now();
        let image = Arc::new(compile_component(&engine.engine(), &bytes).unwrap());
        println!(
            "image,{path:?},{},{}",
            bytes.len(),
            start.elapsed().as_nanos()
        );
        let metrics = engine.fuel_metrics();
        for n in [1, 256, 4096, PIPE, PIPE + 1, 1024 * 1024] {
            let input: Vec<_> = (0..=255u8).cycle().take(n).collect();
            for rep in 0..=7 {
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
                assert_eq!(record.len(), 12);
                let words = record.as_chunks::<4>().0;
                let [total, opens, reads] =
                    std::array::from_fn(|i| u32::from_le_bytes(words[i]) as usize);
                assert_eq!(total, n);
                assert_eq!(opens, 1);
                assert_eq!(reads, n.div_ceil(4096) + 1);
                timeout(Duration::from_secs(5), cleanup.wait())
                    .await
                    .unwrap()
                    .unwrap();
                let settled = metrics.snapshot().oneshot_settled_units - before;
                let entered = entered.unwrap();
                if rep > 0 {
                    println!(
                        "stdin,{path:?},{n},{rep},{reads},{},{},{settled},{terminal:?}",
                        (entered - start).as_nanos(),
                        (end - entered).as_nanos()
                    );
                }
            }
        }
    }
}
