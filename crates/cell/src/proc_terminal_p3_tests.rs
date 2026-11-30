mod terminal_p3 {
    use super::*;
    use tokio::sync::Notify;
    use wasmtime::component::Accessor;

    // The async lift publishes the command result, then returns CALLBACK_CODE_YIELD.
    // The queued callback records one native effect before CALLBACK_CODE_EXIT.
    const EARLY_RESULT: &str = r#"
        (component
          (import "wasi:clocks/monotonic-clock@0.3.0" (instance $clock
            (export "now" (func (result u64)))))
          (core func $now (canon lower (func $clock "now")))
          (core func $done (canon task.return (result (result))))
          (core module $m
            (import "" "now" (func $now (result i64)))
            (import "" "done" (func $done (param i32)))
            (func (export "run") (result i32)
              i32.const 0 call $done i32.const 1)
            (func (export "callback") (param i32 i32 i32) (result i32)
              call $now drop i32.const 0))
          (core instance $i (instantiate $m (with "" (instance
            (export "now" (func $now)) (export "done" (func $done))))))
          (func $run async (result (result))
            (canon lift (core func $i "run") async (callback (core func $i "callback"))))
          (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))
    "#;

    struct CallbackClock(Arc<AtomicUsize>);

    impl wasmtime_wasi::HostMonotonicClock for CallbackClock {
        fn resolution(&self) -> u64 {
            1
        }

        fn now(&self) -> u64 {
            self.0.fetch_add(1, Ordering::Relaxed) as u64
        }
    }

    fn trace_callback(store: &mut Store<ComponentRunStates>) -> Arc<AtomicUsize> {
        let calls = Arc::<AtomicUsize>::default();
        store.data_mut().wasi_ctx = WasiCtxBuilder::new()
            .monotonic_clock(CallbackClock(calls.clone()))
            .build();
        calls
    }

    #[tokio::test]
    async fn failing_linked_import_preserves_its_selected_error_across_a_published_tick() {
        const FAILING_IMPORT: &str = r#"
            (component
              (import "fail" (func $fail))
              (core func $fail (canon lower (func $fail)))
              (core module $m
                (import "" "fail" (func $fail))
                (func (export "run") (result i32) call $fail i32.const 0))
              (core instance $i (instantiate $m (with "" (instance (export "fail" (func $fail))))))
              (func $run async (result (result)) (canon lift (core func $i "run")))
              (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))
        "#;
        let (runtime, publisher) = crate::engine::runtime_engine().unwrap();
        let engine = runtime.engine();
        let metrics = runtime.fuel_metrics();
        let observer = FuelObserver::default();
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new_oneshot(100, 100, 0),
            P3_NOOP_COMMAND,
            observer.clone(),
        )
        .await;
        let mut linker = Linker::<ComponentRunStates>::new(&engine);
        let publisher = std::sync::Mutex::new(publisher);
        linker
            .root()
            .func_wrap(
                "fail",
                move |_: StoreContextMut<ComponentRunStates>, (): ()| -> wasmtime::Result<()> {
                    publisher.lock().unwrap().tick();
                    Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe).into())
                },
            )
            .unwrap();
        let component = Component::new(&engine, FAILING_IMPORT).unwrap();
        proc.pre =
            Some(WasiCliCommandPre::new(linker.instantiate_pre(&component).unwrap()).unwrap());

        let error = proc.run_status_borrowed(|| {}).await.unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::BrokenPipe
        );
        assert!(observer.updates().is_empty());
        assert_eq!(metrics.snapshot().oneshot.grant, 1);
        assert_eq!(metrics.snapshot().oneshot.suspend, 0);
        assert_proc_already_admitted(&mut proc);
    }

    #[tokio::test]
    async fn root_result_retires_once_without_driving_its_residual_callback() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let mut proc = fuel_metrics_process(
            runtime.clone(),
            FuelScheduler::new(INITIAL_FUEL),
            EARLY_RESULT,
            FuelObserver::default(),
        )
        .await;

        // Verify the fixture has runnable work after the result on a separate Store.
        let mut control = fuel_metrics_store(&runtime, FuelScheduler::new(INITIAL_FUEL));
        let control_calls = trace_callback(&mut control);
        control.set_fuel(INITIAL_FUEL).unwrap();
        control.set_epoch_deadline(1);
        let command = proc
            .pre
            .as_ref()
            .unwrap()
            .instantiate_async(&mut control)
            .await
            .unwrap();
        let result = control
            .run_concurrent(async |access| command.wasi_cli_run().call_run(access).await)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result, Ok(()));
        let at_result = control.get_fuel().unwrap();
        assert_eq!(control_calls.load(Ordering::Relaxed), 0);
        control
            .run_concurrent(async |access| {
                std::future::poll_fn(|cx| access.poll_no_interesting_tasks(cx)).await
            })
            .await
            .unwrap();
        assert_eq!(control_calls.load(Ordering::Relaxed), 1);
        assert!(control.get_fuel().unwrap() < at_result);

        let calls = trace_callback(&mut proc.store);
        let metrics = runtime.fuel_metrics();
        let polls = proc.store.data().process_polls.clone();
        let status = proc.run_status_borrowed(|| {}).await.unwrap();
        let terminal = proc.terminal_fuel();
        let spent = INITIAL_FUEL - at_result;
        assert!(spent > 0);
        assert_eq!(terminal, Some(TerminalFuel::Exact(spent)));
        assert!(proc.store.data().fuel_scheduler.live_slice.is_none());
        let snapshot = metrics.snapshot();
        assert_eq!(snapshot.scheduled.grant, 1);
        assert_eq!(snapshot.scheduled_settled_units, spent);
        let terminal_polls = polls.load(Ordering::Relaxed);
        assert_proc_already_admitted(&mut proc);
        assert_eq!(proc.terminal_fuel(), terminal);
        drop(proc);
        assert_eq!(status, 0);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(polls.load(Ordering::Relaxed), terminal_polls);
        assert_eq!(metrics.snapshot(), snapshot);
    }

    #[tokio::test]
    async fn sync_lift_returns_exact_fuel_for_both_command_results() {
        for discriminant in [0, 1] {
            let wat = format!(
                r#"(component
                  (core module $m (func (export "run") (result i32) i32.const {discriminant}))
                  (core instance $i (instantiate $m))
                  (func $run async (result (result)) (canon lift (core func $i "run")))
                  (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))"#
            );
            let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
            let metrics = runtime.fuel_metrics();
            let mut proc = fuel_metrics_process(
                runtime,
                FuelScheduler::new(INITIAL_FUEL),
                &wat,
                FuelObserver::default(),
            )
            .await;
            let result = proc.run_borrowed().await;
            if discriminant == 0 {
                result.unwrap();
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "guest returned non-zero exit status"
                );
            }
            assert_eq!(proc.terminal_fuel(), Some(TerminalFuel::Exact(2)));
            assert_eq!(metrics.snapshot().scheduled_settled_units, 2);
        }
    }

    #[tokio::test]
    async fn post_return_preserves_the_outcome_and_retires_the_whole_grant_as_a_lower_bound() {
        for fault in [false, true] {
            // A fault can bypass publication of the post-return function's metered prefix.
            let suffix = if fault {
                "i32.const 65536 i32.load drop"
            } else {
                ""
            };
            let prefix = "i32.const 0 drop ".repeat(256);
            let wat = format!(
                r#"(component
                  (core module $m
                    (memory 1)
                    (func (export "run") (result i32) i32.const 0)
                    (func (export "post") (param i32) {prefix} {suffix}))
                  (core instance $i (instantiate $m))
                  (func $run async (result (result))
                    (canon lift (core func $i "run") (post-return (core func $i "post"))))
                  (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))"#
            );
            let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
            let metrics = runtime.fuel_metrics();
            let mut proc = fuel_metrics_process(
                runtime,
                FuelScheduler::new(INITIAL_FUEL),
                &wat,
                FuelObserver::default(),
            )
            .await;
            let result = proc.run_borrowed().await;
            let minimum = if fault {
                assert_eq!(
                    result.unwrap_err().downcast_ref::<wasmtime::Trap>(),
                    Some(&wasmtime::Trap::MemoryOutOfBounds)
                );
                2
            } else {
                result.unwrap();
                259
            };
            assert_eq!(
                proc.terminal_fuel(),
                Some(TerminalFuel::LowerBound(minimum))
            );
            assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
        }
    }

    #[tokio::test]
    async fn parked_core_activation_after_task_return_publishes_only_a_lower_bound() {
        let wat = r#"(component
              (core func $done (canon task.return (result (result))))
              (core func $park (canon thread.yield))
              (core module $m
                (import "" "done" (func $done (param i32)))
                (import "" "park" (func $park (result i32)))
                (func (export "run") i32.const 0 call $done call $park drop unreachable))
              (core instance $i (instantiate $m (with "" (instance
                (export "done" (func $done)) (export "park" (func $park))))))
              (func $run async (result (result)) (canon lift (core func $i "run") async))
              (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))"#;
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let metrics = runtime.fuel_metrics();
        let mut proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new(INITIAL_FUEL),
            wat,
            FuelObserver::default(),
        )
        .await;
        proc.run_borrowed().await.unwrap();
        let published = INITIAL_FUEL + YIELD_RESERVE - proc.store.get_fuel().unwrap();
        assert!(published > 0);
        assert_eq!(
            proc.terminal_fuel(),
            Some(TerminalFuel::LowerBound(published))
        );
        assert_eq!(metrics.snapshot().scheduled_settled_units, 0);
    }

    #[tokio::test]
    async fn dropping_a_started_task_receiver_keeps_the_active_process_grant() {
        const CHILD: &str = r#"
            (component
              (import "park" (func $park async))
              (import "complete" (func $complete))
              (core func $park (canon lower (func $park)))
              (core func $complete (canon lower (func $complete)))
              (core module $m
                (import "" "park" (func $park))
                (import "" "complete" (func $complete))
                (func (export "run") call $park call $complete))
              (core instance $i (instantiate $m (with "" (instance
                (export "park" (func $park)) (export "complete" (func $complete))))))
              (func (export "child") async (canon lift (core func $i "run"))))
        "#;
        const ROOT: &str = r#"
            (component
              (import "drive-child" (func $child async))
              (core func $child (canon lower (func $child)))
              (core module $m
                (import "" "child" (func $child))
                (func (export "run") (result i32) call $child i32.const 0))
              (core instance $i (instantiate $m (with "" (instance (export "child" (func $child))))))
              (func $run async (result (result)) (canon lift (core func $i "run")))
              (instance (export (interface "wasi:cli/run@0.3.0")) (export "run" (func $run))))
        "#;

        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let engine = runtime.engine();
        let mut proc = fuel_metrics_process(
            runtime.clone(),
            FuelScheduler::new(INITIAL_FUEL),
            P3_NOOP_COMMAND,
            FuelObserver::default(),
        )
        .await;
        #[derive(Default)]
        struct Child {
            parked: Notify,
            release: Notify,
            completed: Notify,
        }
        let gates = Arc::new(Child::default());
        let mut linker = Linker::<ComponentRunStates>::new(&engine);
        linker
            .root()
            .func_wrap_concurrent("park", {
                let gates = gates.clone();
                move |_access: &Accessor<ComponentRunStates>, (): ()| {
                    let gates = gates.clone();
                    Box::pin(async move {
                        gates.parked.notify_one();
                        gates.release.notified().await;
                        Ok(())
                    })
                }
            })
            .unwrap();
        linker
            .root()
            .func_wrap("complete", {
                let gates = gates.clone();
                move |_: StoreContextMut<ComponentRunStates>, (): ()| {
                    gates.completed.notify_one();
                    Ok(())
                }
            })
            .unwrap();

        let instance = linker
            .instantiate_async(&mut proc.store, &Component::new(&engine, CHILD).unwrap())
            .await
            .unwrap();
        let child = instance
            .get_typed_func::<(), ()>(&mut proc.store, "child")
            .unwrap();
        let metrics = runtime.fuel_metrics();
        linker
            .root()
            .func_wrap_concurrent("drive-child", {
                let metrics = metrics.clone();
                move |access: &Accessor<ComponentRunStates>, (): ()| {
                    let gates = gates.clone();
                    let metrics = metrics.clone();
                    Box::pin(async move {
                        let receiver = access.with(|ctx| child.start_call_concurrent(ctx, ()))?;
                        gates.parked.notified().await;
                        access.with(|mut ctx| {
                            let snapshot = metrics.snapshot();
                            let before = ctx
                                .data_mut()
                                .fuel_scheduler
                                .live_slice
                                .expect("live Process grant");
                            assert_eq!(snapshot.scheduled.grant, 1);
                            drop(receiver);
                            assert_eq!(ctx.data_mut().fuel_scheduler.live_slice, Some(before));
                            assert_eq!(metrics.snapshot(), snapshot);
                        });
                        gates.release.notify_one();
                        gates.completed.notified().await;
                        Ok(())
                    })
                }
            })
            .unwrap();
        let component = Component::new(&engine, ROOT).unwrap();
        proc.pre =
            Some(WasiCliCommandPre::new(linker.instantiate_pre(&component).unwrap()).unwrap());

        let status = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            proc.run_status_borrowed(|| {}),
        )
        .await
        .expect("abandoned child must resume under its Process grant")
        .unwrap();
        assert_eq!(status, 0);
        assert!(matches!(proc.terminal_fuel(), Some(TerminalFuel::LowerBound(spent)) if spent > 0));
        assert!(proc.store.data().fuel_scheduler.live_slice.is_none());
        assert_eq!(metrics.snapshot().scheduled.grant, 1);
    }
}
