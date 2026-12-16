//! ABI v2 operation counts in ordinary Cells. Only repeated timing runs are opt-in.
use super::{build, executor, fs, timeout, Arc, Builder, Duration, Program, RuntimeEngine};
use cell::{engine::compile_component, proc::FuelScheduler};
use std::time::Instant;
use tokio::io::AsyncReadExt;

mod controls;

const PIPE: usize = 65536;
const ALEMBIC: &[u8] = "⚗️".as_bytes();

fn core(pages: usize, data: &str, body: &str) -> String {
    format!(
        include_str!("range.wat.in"),
        pages = pages,
        data = data,
        body = body
    )
}

pub(super) fn control(body: &str) -> String {
    core(1, "⚗️", body)
}

pub(super) fn fixture(n: usize) -> String {
    match n {
        0 => return control("i32.const 65536 i32.const 0 call $send"),
        1 => {
            return core(
                1,
                "",
                "i32.const 16 i32.const 255 i32.store8 i32.const 16 i32.const 1 call $send",
            )
        }
        6 => return include_str!("../abi/alembic.wat").into(),
        _ => {}
    }
    // Double the initialized prefix to avoid megabytes of escape sequences.
    let pages = (n + 16).div_ceil(PIPE);
    let data: String = (0..256).map(|i| format!("\\{i:02x}")).collect();
    let mut setup = String::new();
    let mut used = 256;
    while used < n {
        let count = used.min(n - used);
        setup.push_str(&format!(
            "i32.const {} i32.const 16 i32.const {count} memory.copy\n",
            used + 16
        ));
        used += count;
    }
    core(
        pages,
        &data,
        &format!("{setup} i32.const 16 i32.const {n} call $send"),
    )
}

// Insert counters into a separate replay. Neither timings nor size include them.
fn counted(wat: &str, calls: usize, transfers: usize) -> String {
    let (prefix, adapter) = wat.split_once("(func $complete ").unwrap();
    let mut source = adapter.to_owned();
    let mut fields = String::new();
    let mut checks = String::new();
    for (name, count) in [
        ("new", calls),
        ("open", calls),
        ("write", transfers),
        ("close", calls),
        ("read", calls),
        ("release", calls),
    ] {
        let site = format!("call ${name}");
        assert_eq!(source.matches(&site).count(), 1);
        let counter = format!("$count_{name}");
        fields.push_str(&format!("(global {counter} (mut i32) (i32.const 0))\n"));
        checks.push_str(&format!(
            "global.get {counter} i32.const {count} i32.ne if unreachable end\n"
        ));
        source = source.replace(
            &site,
            &format!("global.get {counter} i32.const 1 i32.add global.set {counter} {site}"),
        );
    }
    assert_eq!(prefix.matches("call $main").count(), 1);
    format!(
        r#"{prefix}{fields}(func (export "check") {checks})
    (func $complete {source}"#
    )
    .replace(
        "(func (export \"run\")",
        r#"(import "" "check" (func $check))
        (func (export "run")"#,
    )
    .replace("call $main", "call $main call $check")
    .replace(
        r#"(export "done" (func $done))"#,
        r#"(export "check" (func $io "check")) (export "done" (func $done))"#,
    )
}

async fn measure(engine: &RuntimeEngine, bytes: &[u8], expected: &[u8], rounds: usize) {
    let start = Instant::now();
    let image = Arc::new(compile_component(&engine.engine(), bytes).unwrap());
    let compile_ns = start.elapsed().as_nanos();
    let metrics = engine.fuel_metrics();
    for rep in 0..=rounds {
        let (tx, mut rx) = tokio::io::duplex(PIPE);
        let mut output = Vec::with_capacity(expected.len());
        let before = metrics.snapshot().oneshot_settled_units;
        let start = Instant::now();
        let (builder, _handles) = Builder::ordinary(
            Program::Precompiled(image.clone()),
            tokio::io::empty(),
            tx,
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
        let run = async {
            let mut entered = None;
            let status = proc
                .run_status_borrowed(|| entered = Some(Instant::now()))
                .await
                .unwrap();
            let entered = entered.unwrap();
            let elapsed = entered.elapsed();
            assert_eq!(status, 0);
            let terminal = proc.terminal_fuel().unwrap();
            drop(proc);
            (entered.duration_since(start), elapsed, terminal)
        };
        let ((startup, execution, terminal), read) = timeout(Duration::from_secs(90), async {
            tokio::join!(biased; run, rx.read_to_end(&mut output))
        })
        .await
        .expect("stdout timeout");
        assert_eq!(read.unwrap(), expected.len());
        assert!(output == expected);
        timeout(Duration::from_secs(5), cleanup.wait())
            .await
            .unwrap()
            .unwrap();
        let fuel = metrics.snapshot().oneshot_settled_units - before;
        if rep > 0 {
            println!(
                "sample,{rep},{compile_ns},{},{},{fuel},{terminal:?}",
                startup.as_nanos(),
                execution.as_nanos()
            );
        }
    }
}

pub(super) async fn test(
    engine: RuntimeEngine,
    driver: &executor::Client,
    assembler: &executor::Client,
) {
    controls::test(engine.clone(), driver, assembler).await;
    let timing = std::env::var_os("GLIA_BULK_PROBE").is_some();
    for n in [0, 1, 6, 256, 4096, PIPE, PIPE + 1, 1024 * 1024] {
        let expected = match n {
            1 => vec![255],
            6 => ALEMBIC.to_vec(),
            _ => (0..=255u8).cycle().take(n).collect(),
        };
        for path in ["bulk", "byte-loop"] {
            let source = if path == "byte-loop" {
                if n != 4096 {
                    continue;
                }
                // Preserve all 4096 independent calls and failure boundaries.
                core(
                    1,
                    "",
                    r#"(local $i i32)
                    loop $more
                      i32.const 16 local.get $i i32.store8
                      i32.const 16 i32.const 1 call $send if i32.const 1 return end
                      local.get $i i32.const 1 i32.add local.tee $i i32.const 4096 i32.lt_u br_if $more
                    end i32.const 0"#,
                )
            } else {
                fixture(n)
            };
            let wat = String::from_utf8(build(driver, assembler, "wrap", &source).await.unwrap())
                .unwrap();
            let bytes = build(driver, assembler, "core", &source).await.unwrap();
            assert_eq!(wat::parse_str(&wat).unwrap(), bytes);
            fs::write(format!("target/glia/{path}-{n}.wat"), &wat).unwrap();
            fs::write(format!("target/glia/{path}-{n}.wasm"), &bytes).unwrap();
            let calls = if path == "bulk" {
                usize::from(n != 0)
            } else {
                n
            };
            let transfers = if path == "bulk" { n.div_ceil(PIPE) } else { n };
            println!(
                "case,{path},{n},{},{calls},{transfers},{calls}",
                bytes.len()
            );
            let rounds = match n {
                1 | 6 => 51,
                256 | 4096 => 11,
                1048576 => 3,
                _ => 5,
            };
            measure(&engine, &bytes, &expected, if timing { rounds } else { 0 }).await;
            let instrumented = wat::parse_str(counted(&wat, calls, transfers)).unwrap();
            measure(&engine, &instrumented, &expected, 0).await;
        }
    }
}
