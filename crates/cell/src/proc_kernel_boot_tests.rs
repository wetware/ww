use super::*;

const SPIN: &str = "(loop $spin (br $spin)) unreachable";
const INIT_OK: &str = "i32.const 0 i32.const 0 i32.const 0 i32.const 0 call $init-return";

/// Exercise the Host through both typed component exports.
fn component(initialize: &str, run: &str) -> Vec<u8> {
    let template = include_str!("../tests/fixtures/kernel-command.wat");
    let template = template
        .replace(INIT_OK, initialize)
        .replace("i32.const 0\n      call $task-return", run);
    let template = template.replace("(core module $memory", r#"
        (import "wasi:cli/exit@0.3.0" (instance $exit (export "exit-with-code" (func (param "status-code" u8)))))
        (core func $exit (canon lower (func $exit "exit-with-code")))
        (core module $memory"#)
        .replace("(core module $noop", r#"(core module $noop (import "" "exit" (func $exit (param i32)))"#)
        .replace(r#"(with "" (instance"#, r#"(with "" (instance (export "exit" (func $exit))"#);
    wat::parse_str(template).unwrap()
}

async fn failed_boot(initialize: &str, run: &str) -> anyhow::Error {
    let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
    let (builder, _staging, gate) = kernel_test_builder(Program::Bytes(component(initialize, run)));
    gate.bind_generation(1);
    let completion = builder.filesystem_completion();
    let proc = builder.with_runtime_engine(runtime).build().await.unwrap();
    let error = proc.run().await.expect_err("PID0 startup must fail");
    assert!(!gate.is_ready());
    assert_eq!(completion.wait().await, Ok(()));
    error
}

#[tokio::test]
async fn initialize_reports_typed_errors_and_traps_before_command_entry() {
    // run traps so the return diagnostics also prove it never ran after an initialization failure.
    for (init, run, marker) in [
        (
            "i32.const 1 i32.const 17 i32.const 0 i32.const 6 call $init-return",
            "unreachable",
            r"PID0 #initialize returned err (code 17): route\n",
        ),
        ("unreachable", "unreachable", "#initialize trapped"),
        (
            "i32.const 9 call $exit unreachable",
            "unreachable",
            "#initialize exited early",
        ),
    ] {
        let error = failed_boot(init, run).await;
        let failure = error
            .downcast_ref::<KernelStartupFailure>()
            .expect("bounded CLI diagnostic");
        assert!(failure.to_string().contains(marker), "{error:#}");
    }
}

#[tokio::test(start_paused = true)]
async fn startup_deadline_covers_initialize_and_wait_for_commit() {
    let (initialize, run) = (SPIN, "unreachable");
    let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
    let (builder, _staging, gate) = kernel_test_builder(Program::Bytes(component(initialize, run)));
    let observer = FuelObserver::default();
    let proc = builder
        .with_runtime_engine(runtime)
        .with_fuel_observer(observer.clone())
        .build()
        .await
        .unwrap();
    let task = tokio::spawn(proc.run());
    observer.wait_for_slice_boundaries(2).await;
    tokio::time::advance(KERNEL_STARTUP_TIMEOUT).await;
    let error = task
        .await
        .unwrap()
        .expect_err("uncommitted PID0 must time out");
    assert!(error.to_string().contains("startup timed out"), "{error:#}");
    assert!(!gate.is_ready());
}

#[tokio::test]
async fn cancellation_during_initialize_retains_filesystem_cleanup_owner() {
    let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
    let (mut builder, _staging, gate) =
        kernel_test_builder(Program::Bytes(component(SPIN, "unreachable")));
    gate.bind_generation(1);
    let completion = builder.filesystem_completion();
    let outstanding = builder.filesystem_scope.try_work().unwrap();
    let finalizer = tokio::spawn(builder.take_filesystem_finalizer().unwrap().run());
    let observer = FuelObserver::default();
    let proc = builder
        .with_fuel_observer(observer.clone())
        .with_runtime_engine(runtime)
        .build()
        .await
        .unwrap();
    let run = tokio::spawn(proc.run());
    observer.wait_for_slice_boundaries(2).await;
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert!(!gate.is_ready());
    assert!(matches!(
        futures::poll!(Box::pin(completion.wait())),
        Poll::Pending
    ));
    drop(outstanding);
    finalizer.await.unwrap().unwrap();
    assert_eq!(completion.wait().await, Ok(()));
}

#[tokio::test(start_paused = true)]
async fn kernel_remains_running_after_startup_deadline() {
    let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
    let (builder, _staging, gate) = kernel_test_builder(Program::Bytes(component(INIT_OK, SPIN)));
    gate.bind_generation(1);
    let observer = FuelObserver::default();
    let proc = builder
        .with_runtime_engine(runtime)
        .with_fuel_observer(observer.clone())
        .build()
        .await
        .unwrap();
    let task = tokio::spawn(proc.run());
    observer.wait_for_slice_boundaries(2).await;
    assert!(gate.is_ready());
    tokio::time::advance(KERNEL_STARTUP_TIMEOUT).await;
    let next = observer.slice_boundaries.load(Ordering::Relaxed) + 1;
    observer.wait_for_slice_boundaries(next).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn superseded_graft_rejects_success_before_command_entry() {
    let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
    let (builder, _staging, _) =
        kernel_test_builder(Program::Bytes(component(INIT_OK, "unreachable")));
    let epoch = |seq| authority::Epoch {
        seq,
        head: Vec::new(),
        root: None,
    };
    let (publisher, receiver) = tokio::sync::watch::channel(epoch(1));
    let gate = Arc::new(authority::KernelReadyGate::new(receiver));
    gate.bind_generation(1);
    let mut proc = builder.with_runtime_engine(runtime).build().await.unwrap();
    proc.store.data_mut().kernel_ready_gate = Some(gate.clone());
    // This component has no start function. Its first return from Wasm
    // completes initialize. Publish before the Host can process the result.
    proc.store.call_hook(move |ctx, hook| {
        if matches!(hook, CallHook::ReturningFromWasm) {
            publisher.send_replace(epoch(2));
        }
        observe_call(ctx, hook)
    });
    let error = proc.run().await.unwrap_err();
    assert_eq!(error.to_string(), "PID0 #initialize has no current graft");
    assert!(!gate.is_ready());
}
