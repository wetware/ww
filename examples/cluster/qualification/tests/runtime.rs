//! Build both guests with `bash examples/cluster/qualification/build.sh`, then
//! run `cargo test --locked -p membership-qualification --test runtime -- --ignored --nocapture`.
#![cfg(not(target_arch = "wasm32"))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cell::engine::{compile_component, runtime_engine, RuntimeEngine};
use cell::proc::{FuelLimits, TerminalFuel};
use cell::{Builder, FilesystemOwnership, Program};
use membership_qualification::exercise;
use tokio::io::AsyncReadExt;
use wasmtime::component::Component;

struct Runner {
    runtime: RuntimeEngine,
    resources: Arc<cache::HostResources>,
}

struct Sample {
    result: u64,
    pages: u64,
    live: u64,
    peak: u64,
    fuel: u64,
}

impl Runner {
    async fn run(
        &self,
        component: &Arc<Component>,
        rows: usize,
        retain: bool,
        stop: usize,
        lifetime: Option<u64>,
    ) -> Option<Sample> {
        let resources =
            cache::CellResources::new(self.resources.clone(), cache::CellLimits::default());
        let (output, mut capture) = tokio::io::duplex(128);
        let (builder, _handles) = Builder::ordinary(
            Program::Precompiled(component.clone()),
            tokio::io::empty(),
            output,
            tokio::io::stderr(),
            FilesystemOwnership::try_new(resources).unwrap(),
        );
        let args = vec![
            "qualification".to_owned(),
            rows.to_string(),
            u8::from(retain).to_string(),
            format!("{stop:02}"),
        ];
        let builder = builder
            .with_args(args)
            .with_runtime_engine(self.runtime.clone())
            .with_fuel_scheduler(
                FuelLimits {
                    lifetime,
                    per_epoch: None,
                }
                .scheduled(),
            );
        let done = builder.filesystem_completion();
        let mut process = builder.build().await.unwrap();
        let metrics = self.runtime.fuel_metrics();
        let before = metrics.snapshot();
        let result = process.run_status_borrowed(|| {}).await;
        let terminal = process.terminal_fuel();
        drop(process);
        done.wait().await.expect("filesystem cleanup");
        let after = metrics.snapshot();
        let mut bytes = Vec::new();
        capture.read_to_end(&mut bytes).await.unwrap();
        let fuel = if lifetime.is_some() {
            after.oneshot_settled_units - before.oneshot_settled_units
        } else {
            after.scheduled_settled_units - before.scheduled_settled_units
        };
        match result {
            Err(error) => {
                let budget = lifetime.expect("unexpected failure in an unlimited run");
                assert!(
                    format!("{error:#}").contains("total fuel authority exhausted"),
                    "{error:#}"
                );
                assert_eq!(after.oneshot.exhausted, before.oneshot.exhausted + 1);
                assert!((budget..budget + cell::sched::YIELD_RESERVE).contains(&fuel));
                assert!(bytes.is_empty());
                println!("exhausted,{budget},{fuel}");
                return None;
            }
            Ok(status) => assert_eq!(status, 0),
        }
        assert!(
            matches!(terminal, Some(TerminalFuel::Exact(_))),
            "{terminal:?}"
        );
        assert_eq!(bytes.len(), 32);
        let mut values = bytes
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(u64::from_le_bytes);
        Some(Sample {
            result: values.next().unwrap(),
            pages: values.next().unwrap(),
            live: values.next().unwrap(),
            peak: values.next().unwrap(),
            fuel,
        })
    }

    async fn qualify(&self, dir: PathBuf) {
        for mode in ["ordinary", "allocator-metrics"] {
            let bytes = std::fs::read(dir.join(format!("{mode}.wasm"))).unwrap();
            assert!(bytes.len() <= cell::sched::MAX_COMPONENT_BYTES);
            println!("component,{mode},{}", bytes.len());
            let component = Arc::new(compile_component(&self.runtime.engine(), &bytes).unwrap());
            // Replay each complete ordinary workload with a finite lifetime.
            for (rows, budget) in [(32, 40_000_000), (256, 400_000_000), (1024, 2_000_000_000)] {
                for retain in [false, true] {
                    let mut reference = Vec::new();
                    exercise(rows, retain, |phase, result| {
                        reference.push((phase.to_owned(), result))
                    });
                    let mut previous = 0;
                    let mut previous_pages = 0;
                    for (stop, (phase, expected)) in reference.iter().enumerate() {
                        let sample = self
                            .run(&component, rows, retain, stop, None)
                            .await
                            .unwrap();
                        assert_eq!(sample.result, *expected, "{mode} {rows} {phase}");
                        assert!(sample.pages >= previous_pages);
                        assert!(sample.peak >= sample.live);
                        assert_eq!(sample.peak > 0, mode == "allocator-metrics");
                        assert!(sample.peak <= sample.pages * 65536);
                        let delta = sample.fuel.checked_sub(previous).unwrap();
                        println!(
                            "sample,{mode},{rows},{},{phase},{},{delta},{},{},{}",
                            if retain { 16 } else { 0 },
                            sample.fuel,
                            sample.pages,
                            sample.live,
                            sample.peak,
                        );
                        previous = sample.fuel;
                        previous_pages = sample.pages;
                        if mode == "ordinary" && rows == 32 && !retain && phase == "insert" {
                            let exhausted = self
                                .run(&component, rows, retain, stop, Some(sample.fuel / 2))
                                .await;
                            assert!(exhausted.is_none());
                        }
                        if mode == "ordinary" && phase == "verified" {
                            let bounded = self
                                .run(&component, rows, retain, stop, Some(budget))
                                .await
                                .expect("full qualification exceeded its provisional lifetime");
                            assert_eq!(bounded.result, *expected);
                            assert!(bounded.fuel < budget);
                            println!("bounded,{rows},{retain},{budget},{}", bounded.fuel);
                        }
                    }
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires both built P3 membership qualification components"]
async fn membership_cell() {
    let dir = std::env::var_os("WW_MEMBERSHIP_COMPONENTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../target/membership-qualification")
        });
    let (runtime, _publisher) = runtime_engine().unwrap();
    // A single cleanup slot forces every subsequent Store to reuse capacity.
    let (owner, resources) = cache::HostFsOwner::start(
        tokio::runtime::Handle::current(),
        cache::HostLimits::new(16, 2, 1).unwrap(),
    )
    .unwrap();
    let runner = Runner { runtime, resources };
    tokio::time::timeout(Duration::from_secs(300), runner.qualify(dir))
        .await
        .expect("membership qualification deadline");
    owner.shutdown().await.unwrap();
}
