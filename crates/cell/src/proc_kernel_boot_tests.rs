use super::*;

const SPIN: &str = "(loop $spin (br $spin)) unreachable";
const RETURN_OK: &str = "i32.const 0 call $task_return";

/// Use real component lifts for both entry points. Bind the readiness gate as a
/// successful root graft would, so an early callback could otherwise commit.
fn component(initialize: &str, run: &str) -> Vec<u8> {
    let readiness = KERNEL_READINESS_IMPORT.replace("(instance", "(instance $readiness");
    wat::parse_str(format!(
        r#"(component
            {KERNEL_TRANSPORT_IMPORT}
            {readiness}
            (import "wasi:cli/exit@0.3.0" (instance $exit
                (export "exit-with-code" (func (param "status-code" u8)))))
            (core module $mem (memory (export "memory") 1))
            (core instance $mem (instantiate $mem))
            (core func $ready (canon lower (func $readiness "kernel-ready")
                (memory $mem "memory")))
            (core func $exit (canon lower (func $exit "exit-with-code")))
            (core func $task_return (canon task.return (result (result))))
            (core module $m
                (import "" "memory" (memory 1))
                (import "" "ready" (func $ready (param i32)))
                (import "" "task-return" (func $task_return (param i32)))
                (import "" "exit" (func $exit (param i32)))
                (func (export "initialize") (result i32) {initialize})
                (func (export "run") {run}))
            (core instance $i (instantiate $m (with "" (instance
                (export "memory" (memory $mem "memory"))
                (export "ready" (func $ready))
                (export "task-return" (func $task_return))
                (export "exit" (func $exit))))))
            (func $init (result (result)) (canon lift (core func $i "initialize")))
            (instance (export (interface "wetware:kernel-runtime/boot@1.0.0"))
                (export "initialize" (func $init)))
            (func $run async (result (result)) (canon lift (core func $i "run") async))
            (instance (export (interface "wasi:cli/run@0.3.0"))
                (export "run" (func $run))))"#
    ))
    .unwrap()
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
async fn initialize_error_trap_and_early_exit_are_distinct() {
    // run traps so the return diagnostics also prove it never ran after an initialization failure.
    for (init, run, marker) in [
        ("i32.const 1", "unreachable", "#initialize returned err"),
        ("unreachable", "unreachable", "#initialize trapped"),
        (
            "i32.const 2",
            "unreachable",
            "#initialize invocation failed",
        ),
        (
            "i32.const 9 call $exit unreachable",
            "unreachable",
            "#initialize exited early",
        ),
        (
            "i32.const 0",
            RETURN_OK,
            "kernel exited before kernel_ready",
        ),
        (
            "i32.const 0",
            "i32.const 0 call $exit",
            "before kernel_ready",
        ),
        ("i32.const 0", "unreachable", "trapped"),
    ] {
        let error = failed_boot(init, run).await;
        let failure = error
            .downcast_ref::<KernelStartupFailure>()
            .expect("bounded CLI diagnostic");
        assert!(failure.to_string().contains(marker), "{error:#}");
    }
}

#[tokio::test]
async fn initialize_cannot_commit_readiness_on_a_bound_generation() {
    let error = failed_boot("i32.const 0 call $ready i32.const 1", "unreachable").await;
    assert!(
        error.to_string().contains("#initialize returned err"),
        "{error:#}"
    );
}

#[tokio::test(start_paused = true)]
async fn startup_deadline_covers_initialize_and_wait_for_commit() {
    for (initialize, run) in [(SPIN, "unreachable"), ("i32.const 0", SPIN)] {
        let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
        let (builder, _staging, gate) =
            kernel_test_builder(Program::Bytes(component(initialize, run)));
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
async fn kernel_can_recommit_and_remains_running_after_startup_deadline() {
    let ready = "i32.const 0 call $ready i32.const 0 i32.load8_u if unreachable end";
    let run = format!("{ready} {ready} {SPIN}");
    let (runtime, _clock) = crate::engine::runtime_engine().unwrap();
    let (builder, _staging, gate) =
        kernel_test_builder(Program::Bytes(component("i32.const 0", &run)));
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
