// Included inside proc::tests. These tests execute the production P3 linker,
// settlement hooks, and consuming Proc::run ownership path.

const P3_PENDING_PUBLICATION_COMMAND: &str =
    include_str!("../../../tests/fixtures/fuel-publication-component.wat");

#[tokio::test]
async fn fuel_publication_store_moves_keep_one_pending_owner_until_drop() {
    let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
    let metrics = runtime.fuel_metrics();
    let mut store = fuel_metrics_store(&runtime, FuelScheduler::new(INITIAL_FUEL));
    install_fuel_slice(&mut store.as_context_mut(), INITIAL_FUEL).unwrap();
    let remaining = store.get_fuel().unwrap() - 37;
    store.set_fuel(remaining).unwrap();
    settle_and_apply_fuel_boundary(&mut store.as_context_mut(), remaining, FuelBoundary::Slice)
        .await
        .unwrap();
    assert_eq!(metrics.snapshot().scheduled_settled_units, 0);

    let store = std::thread::spawn(move || store).join().unwrap();
    assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
    std::thread::spawn(move || drop(store)).join().unwrap();
    assert_eq!(metrics.snapshot().scheduled_settled_units, 37);
    assert_eq!(metrics.snapshot().oneshot_settled_units, 0);
    drop(runtime);
    assert_eq!(metrics.snapshot().scheduled_settled_units, 37);
}

#[tokio::test]
async fn fuel_publication_pending_p3_store_flushes_only_on_owner_cancellation() {
    for oneshot in [false, true] {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let observer = FuelObserver::default();
        // The 53-unit prefix retires one 32-unit grant before the timer wait.
        let scheduler = if oneshot {
            FuelScheduler::with_limits(32, Some(100_000), NonZeroU64::new(100_000))
        } else {
            FuelScheduler::new(32)
        };
        let proc = fuel_metrics_process(
            runtime,
            scheduler,
            P3_PENDING_PUBLICATION_COMMAND,
            observer.clone(),
        )
        .await;
        let mut run = Box::pin(proc.run());
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                result = &mut run => panic!("pending P3 command returned: {result:?}"),
                () = async {
                    while observer.updates().is_empty() {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
        })
        .await
        .expect("first grant retirement before the pending P3 wait");

        let updates = observer.updates();
        assert_eq!(updates.len(), 1);
        let charged = updates[0].consumed;
        assert!((32..=38).contains(&charged));
        let active = metrics.snapshot();
        assert_eq!(active.scheduled_settled_units, 0);
        assert_eq!(active.oneshot_settled_units, 0);
        assert_eq!(
            if oneshot {
                active.oneshot.grant
            } else {
                active.scheduled.grant
            },
            2
        );

        // This future owns Proc and its Store. Dropping an arbitrary borrowed
        // guest-call future would not establish the same destruction boundary.
        drop(run);
        let terminal = metrics.snapshot();
        assert_eq!(
            terminal.scheduled_settled_units,
            if oneshot { 0 } else { charged }
        );
        assert_eq!(
            terminal.oneshot_settled_units,
            if oneshot { charged } else { 0 }
        );
        assert_eq!(terminal.scheduled, active.scheduled);
        assert_eq!(terminal.oneshot, active.oneshot);
    }
}

#[tokio::test]
async fn fuel_publication_successful_p3_completion_publishes_partial_batch_once() {
    let command = P3_PENDING_PUBLICATION_COMMAND.replace("i64.const 60000000000 call $wait", "");
    let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
    let metrics = runtime.fuel_metrics();
    let observer = FuelObserver::default();
    let mut proc =
        fuel_metrics_process(runtime, FuelScheduler::new(24), &command, observer.clone()).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), proc.run_borrowed())
        .await
        .expect("finite P3 command deadline")
        .expect("finite P3 command");
    let updates = observer.updates();
    assert_eq!(updates.len(), 2);
    let charged: u64 = updates.iter().map(|update| update.consumed).sum();
    assert!(updates
        .iter()
        .all(|update| (24..=30).contains(&update.consumed)));
    let terminal = metrics.snapshot();
    // Eight ready calls and the command suffix cost 53 units in this fixture.
    assert_eq!(
        proc.terminal_fuel(),
        Some(TerminalFuel::Exact(53 - charged))
    );
    assert_eq!(terminal.scheduled_settled_units, 53);
    assert_eq!(terminal.oneshot_settled_units, 0);
    assert_eq!(terminal.scheduled.grant, 3);
}

#[tokio::test]
async fn fuel_publication_failed_p3_instantiation_flushes_committed_settlements() {
    for start in [false, true] {
        let mut command = P3_PENDING_PUBLICATION_COMMAND
            .replace("i64.const 60000000000 call $wait", "unreachable");
        if start {
            command = command.replace(";; START_HOOK", "(start $run)");
        }
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let observer = FuelObserver::default();
        let proc =
            fuel_metrics_process(runtime, FuelScheduler::new(32), &command, observer.clone()).await;
        let error = tokio::time::timeout(std::time::Duration::from_secs(5), proc.run())
            .await
            .expect("trapping P3 command deadline")
            .expect_err("guest must trap after the first grant retirement");
        assert_eq!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        );
        assert!(format!("{error:#}").contains("unreachable"));
        let updates = observer.updates();
        assert_eq!(updates.len(), 1);
        let charged = updates[0].consumed;
        assert!((32..=38).contains(&charged));
        let terminal = metrics.snapshot();
        assert_eq!(terminal.scheduled_settled_units, charged);
        assert_eq!(terminal.oneshot_settled_units, 0);
        assert_eq!(terminal.scheduled.grant, 2);
    }
}

#[tokio::test]
async fn abandoned_borrowed_driver_destroys_store_before_guest_publication() {
    use std::sync::atomic::{AtomicBool, Ordering};
    const PENDING_PUBLISH: &str = r#"
        (component
          (import "wasi:clocks/monotonic-clock@0.3.0" (instance $clock
            (export "now" (func (result u64)))
            (export "wait-for" (func async (param "how-long" u64)))))
          (import "publish" (func $publish))
          (import "ready" (func $ready))
          (core func $now (canon lower (func $clock "now")))
          (core func $wait (canon lower (func $clock "wait-for")))
          (core func $publish (canon lower (func $publish)))
          (core func $ready (canon lower (func $ready)))
          (core func $done (canon task.return (result (result))))
          (core module $guest
            (import "" "now" (func $now (result i64)))
            (import "" "wait" (func $wait (param i64)))
            (import "" "publish" (func $publish))
            (import "" "ready" (func $ready))
            (import "" "done" (func $done (param i32)))
            (func $run (export "run")
              call $now drop
              call $ready
              i64.const 60000000000 call $wait
              call $publish
              i32.const 0 call $done))
          (core instance $instance (instantiate $guest
            (with "" (instance
              (export "now" (func $now))
              (export "wait" (func $wait))
              (export "publish" (func $publish))
              (export "ready" (func $ready))
              (export "done" (func $done))))))
          (func $run async (result (result))
            (canon lift (core func $instance "run") async))
          (instance (export (interface "wasi:cli/run@0.3.0"))
            (export "run" (func $run))))
    "#;
    let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
    let engine = runtime.engine();
    let published = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let observer = FuelObserver::default();
    let mut proc = fuel_metrics_process(
        runtime,
        FuelScheduler::new_oneshot(10_000, 10_000, 0),
        P3_NOOP_COMMAND,
        observer.clone(),
    )
    .await;
    let mut linker = production_linker(&engine, false).unwrap();
    let flag = Arc::clone(&published);
    linker
        .root()
        .func_wrap(
            "publish",
            move |_: StoreContextMut<ComponentRunStates>, (): ()| -> wasmtime::Result<()> {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .unwrap();
    let ready_flag = Arc::clone(&ready);
    linker
        .root()
        .func_wrap(
            "ready",
            move |_: StoreContextMut<ComponentRunStates>, (): ()| -> wasmtime::Result<()> {
                ready_flag.store(true, Ordering::SeqCst);
                Ok(())
            },
        )
        .unwrap();
    let component = Component::new(&engine, PENDING_PUBLISH).unwrap();
    proc.pre =
        Some(WasiCliCommandPre::new(linker.instantiate_pre(&component).unwrap()).unwrap());
    {
        let mut run = std::pin::pin!(proc.run_borrowed());
        assert!(fuel_metrics_poll(run.as_mut()).is_pending());
    }
    assert!(ready.load(Ordering::SeqCst), "guest must reach its wait");
    assert!(observer.updates().is_empty());
    assert!(proc.store.is_none(), "abandoned Proc must drop its Store");
    assert!(proc.fuel_inspector().is_err());
    assert!(!published.load(Ordering::SeqCst));
    assert!(matches!(
        proc.terminal_fuel(),
        Some(TerminalFuel::LowerBound(_))
    ));
    assert_proc_already_admitted(&mut proc);
    drop(proc);
    assert!(!published.load(Ordering::SeqCst));
}

#[tokio::test]
async fn abandon_cleanup_closes_before_store_drop_on_cancel_and_panic() {
    use futures::FutureExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    for panic_case in [false, true] {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let command = if panic_case {
            P3_NOOP_COMMAND
        } else {
            P3_PENDING_PUBLICATION_COMMAND
        };
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new_oneshot(100_000, 100_000, 0),
            command,
            FuelObserver::default(),
        )
        .await;
        let polls = proc.store.data().process_polls.clone();
        let weak = Arc::downgrade(&polls);
        let calls = Arc::new(AtomicUsize::new(0));
        let during = Arc::new(AtomicUsize::new(0));
        let hook_calls = Arc::clone(&calls);
        let hook_during = Arc::clone(&during);
        let hook_weak = weak.clone();
        proc.set_abandon_cleanup(move || {
            hook_calls.fetch_add(1, Ordering::SeqCst);
            hook_during.store(hook_weak.strong_count(), Ordering::SeqCst);
        });
        if panic_case {
            let run =
                proc.run_status_borrowed(|| panic!("injected owner initialization panic"));
            assert!(std::panic::AssertUnwindSafe(run).catch_unwind().await.is_err());
        } else {
            {
                let mut run = std::pin::pin!(proc.run_borrowed());
                assert!(fuel_metrics_poll(run.as_mut()).is_pending());
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            weak.strong_count(),
            during.load(Ordering::SeqCst) - 1,
            "Store must drop only after abandon cleanup"
        );
        assert!(proc.store.is_none());
        assert!(proc.fuel_inspector().is_err());
    }
}
