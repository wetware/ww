//! Opt-in measurement of the existing Store-owner mailbox used by the socket.
mod support;

use std::{sync::Arc, time::Instant};

use cell::{
    engine::{compile_component, runtime_engine},
    Builder, Program,
};

const COMPUTE: &str = r#"(component
  (core func $done (canon task.return (result (result))))
  (core module $guest
    (import "" "done" (func $done (param i32)))
    (func (export "run") (local $left i32)
      i32.const 4000000 local.set $left
      (loop $loop
        local.get $left i32.const 1 i32.sub local.tee $left br_if $loop)
      i32.const 0 call $done))
  (core instance $instance (instantiate $guest
    (with "" (instance (export "done" (func $done))))))
  (func $run async (result (result))
    (canon lift (core func $instance "run") async))
  (instance (export (interface "wasi:cli/run@0.3.0"))
    (export "run" (func $run))))"#;

const WARMUPS: usize = 3;
const SAMPLES: usize = 31;

/// Compare enrollment and sustained owner requests on the same scheduled guest.
/// Timers exclude compilation, Store construction and filesystem cleanup.
#[tokio::test]
#[ignore = "opt-in Cell inspection measurement"]
async fn measure_selected_store_inspection() {
    use cell::fuel_inspector::{InspectError, MAX_INSPECTION_TIMEOUT};

    let (runtime, _publisher) = runtime_engine().unwrap();
    let bytes = wat::parse_str(COMPUTE).unwrap();
    let component = Arc::new(compile_component(&runtime.engine(), &bytes).unwrap());
    // Rotate order to distribute warmup and drift across modes.
    for round in 0..(WARMUPS + SAMPLES) {
        let modes = ["disabled", "dormant", "selected_idle", "querying"];
        for offset in 0..modes.len() {
            let mode = modes[(round + offset) % modes.len()];
            let (builder, _handles) = Builder::ordinary(
                Program::Precompiled(Arc::clone(&component)),
                tokio::io::empty(),
                tokio::io::sink(),
                tokio::io::sink(),
                support::filesystem_ownership(),
            );
            let completion = builder.filesystem_completion();
            let mut proc = builder
                .with_runtime_engine(runtime.clone())
                .build()
                .await
                .unwrap();
            let route = (mode != "disabled").then(|| proc.late_fuel_inspector().unwrap());
            let inspector = matches!(mode, "selected_idle" | "querying")
                .then(|| route.as_ref().unwrap().select().unwrap());
            let mut replies = 0;
            let started = Instant::now();
            let run = proc.run();
            tokio::pin!(run);
            if mode == "querying" {
                let inspector = inspector.as_ref().unwrap();
                loop {
                    tokio::select! {
                        biased;
                        snapshot = inspector.inspect(MAX_INSPECTION_TIMEOUT) => match snapshot {
                            Ok(_) => replies += 1,
                            Err(InspectError::OwnerStopped) => {
                                run.await.unwrap();
                                break;
                            }
                            Err(error) => panic!("inspection failed: {error}"),
                        },
                        result = &mut run => {
                            result.unwrap();
                            break;
                        }
                    }
                }
                assert!(replies > 0);
            } else {
                run.await.unwrap();
            }
            let elapsed = started.elapsed();
            completion.wait().await.unwrap();
            if round >= WARMUPS {
                println!(
                    "{}",
                    serde_json::json!({
                        "mode": mode, "elapsed_ns": elapsed.as_nanos() as u64,
                        "replies": replies, "iterations": 4_000_000
                    })
                );
            }
        }
    }
}
