// Exercise the actual Proc::run future on one executor thread. The independent
// clock counts executed imports even while fuel updates await their next poll.
mod handoff {
    use super::*;
    use authority::system_capnp::stat;
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork, RpcSystem};
    use std::future::poll_fn;
    use std::sync::Mutex;
    use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};

    struct CountingClock {
        calls: Arc<AtomicUsize>,
        started: Arc<tokio::sync::Notify>,
        publisher: Option<Mutex<crate::engine::EpochPublisher>>,
    }

    impl wasmtime_wasi::HostMonotonicClock for CountingClock {
        fn resolution(&self) -> u64 {
            1
        }

        fn now(&self) -> u64 {
            let calls = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
            if calls == 1 {
                self.started.notify_one();
            }
            // Publish several epochs within one mandatory handoff interval.
            if calls.is_multiple_of(500) {
                if let Some(publisher) = &self.publisher {
                    publisher.lock().unwrap().tick();
                }
            }
            calls as u64
        }
    }

    struct Stat;

    impl stat::Server for Stat {
        async fn snapshot(
            self: capnp::capability::Rc<Self>,
            _: stat::SnapshotParams,
            mut results: stat::SnapshotResults,
        ) -> capnp::Result<()> {
            results.get().init_stat().set_connected_peer_count(7);
            Ok(())
        }
    }

    async fn status_rpc() {
        let (server, client) = tokio::io::duplex(1024);
        let network = |stream, side| {
            let (read, write) = tokio::io::split(stream);
            Box::new(VatNetwork::new(
                read.compat(),
                write.compat_write(),
                side,
                Default::default(),
            ))
        };
        let cap: stat::Client = capnp_rpc::new_client(Stat);
        let server = RpcSystem::new(network(server, Side::Server), Some(cap.client));
        let mut client = RpcSystem::new(network(client, Side::Client), None);
        let cap: stat::Client = client.bootstrap(Side::Server);
        let server = tokio::task::spawn_local(server);
        let client = tokio::task::spawn_local(client);
        let response = cap.snapshot_request().send().promise.await.unwrap();
        assert_eq!(
            response
                .get()
                .unwrap()
                .get_stat()
                .unwrap()
                .get_connected_peer_count(),
            7
        );
        client.abort();
        server.abort();
    }

    async fn exercise_ready_imports(short_grants_and_ticks: bool) {
        const IMPORTS: usize = 100_000;
        let (runtime, publisher) = crate::engine::runtime_engine().unwrap();
        let command = P3_PENDING_PUBLICATION_COMMAND
            .replace(
                "i32.const 8 local.set",
                &format!("i32.const {IMPORTS} local.set"),
            )
            .replace("i64.const 60000000000 call $wait", "");
        let scheduler = if short_grants_and_ticks {
            FuelScheduler::with_limits(127, None, NonZeroU64::new(8_000))
        } else {
            FuelScheduler::new(INITIAL_FUEL)
        };
        let observer = FuelObserver::default();
        let mut busy =
            fuel_metrics_process(runtime.clone(), scheduler, &command, observer.clone()).await;
        let other = fuel_metrics_process(
            runtime,
            FuelScheduler::new(INITIAL_FUEL),
            P3_NOOP_COMMAND,
            FuelObserver::default(),
        )
        .await;
        let started = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));
        busy.store.data_mut().wasi_ctx = WasiCtxBuilder::new()
            .monotonic_clock(CountingClock {
                started: started.clone(),
                calls: calls.clone(),
                publisher: short_grants_and_ticks.then_some(Mutex::new(publisher)),
            })
            .build();

        let work_calls = calls.clone();
        let work = tokio::task::spawn_local(async move {
            let mut run = std::pin::pin!(busy.run());
            let mut polls = 0;
            let mut peak_calls = 0;
            poll_fn(|cx| {
                polls += 1;
                let before = work_calls.load(Ordering::Relaxed);
                let result = run.as_mut().poll(cx);
                // The loop has six flat charges between successive now() calls.
                // Count completed iterations at the import itself, independently
                // of when a refill callback reports the preceding debit.
                let calls = work_calls.load(Ordering::Relaxed) - before;
                peak_calls = peak_calls.max(calls);
                result
            })
            .await
            .unwrap();
            (polls, peak_calls)
        });
        let peer_calls = calls.clone();
        let (other_elapsed, rpc_elapsed) = tokio::task::spawn_local(async move {
            started.notified().await;
            let start = std::time::Instant::now();
            other.run().await.unwrap();
            let other_elapsed = start.elapsed();
            assert!(
                peer_calls.load(Ordering::Relaxed) < IMPORTS,
                "competing Cell ran after completion"
            );
            let start = std::time::Instant::now();
            status_rpc().await;
            let rpc_elapsed = start.elapsed();
            assert!(
                peer_calls.load(Ordering::Relaxed) < IMPORTS,
                "RPC completed after busy Cell"
            );
            (other_elapsed, rpc_elapsed)
        })
        .await
        .unwrap();
        let (polls, peak_calls) = work.await.unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), IMPORTS);
        // The two partial iterations at the edges of a poll contribute at
        // most six units each. The command prefix and task.return suffix
        // together add fewer than eight units (there is no guest start).
        let charge_upper = 6 * peak_calls + 20;
        assert!(
            charge_upper
                <= (YIELD_INTERVAL + u64::from(crate::engine::FUEL_CHECKPOINT_INTERVAL) - 1)
                    as usize,
            "fixture upper bound {charge_upper} exceeds the charged-work envelope"
        );
        if short_grants_and_ticks {
            assert!(
                observer.updates().len() > 100,
                "expected repeated short grants"
            );
            assert!(
                !observer.observations().is_empty(),
                "expected epoch renewal"
            );
        } else {
            assert!(
                observer.updates().is_empty(),
                "ordinary returns must keep the initial grant"
            );
        }
        eprintln!("ready imports={IMPORTS} short_grants_and_ticks={short_grants_and_ticks} outer_polls={polls} peak_charge_upper={charge_upper} competing_cell={other_elapsed:?} rpc={rpc_elapsed:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ready_imports_allow_another_cell_and_rpc_on_the_same_thread() {
        tokio::task::LocalSet::new()
            .run_until(exercise_ready_imports(false))
            .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn short_grants_and_epoch_renewal_preserve_handoff_distance() {
        tokio::task::LocalSet::new()
            .run_until(exercise_ready_imports(true))
            .await;
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum SiblingDriver {
        Unscheduled,
        StoreOnly,
        ProcessPolls,
    }

    async fn run_siblings(driver: SiblingDriver) -> (u64, usize, usize) {
        let scheduled = driver != SiblingDriver::Unscheduled;
        use wasmtime::component::Accessor;
        const AUTHORITY: u64 = 100_000;
        let (runtime, publisher) = crate::engine::runtime_engine().unwrap();
        let publisher = Mutex::new(publisher);
        let engine = runtime.engine();
        let component = Component::new(
            &engine,
            r#"
            (component
              (import "pause" (func $pause async))
              (import "progress" (func $progress (param "phase" u32)))
              (core func $pause (canon lower (func $pause)))
              (core func $progress (canon lower (func $progress)))
              (core module $m
                (import "" "pause" (func $pause))
                (import "" "progress" (func $progress (param i32)))
                (func $steps (param $phase i32) (local $left i32)
                  i32.const 1000 local.set $left
                  (loop $again
                    local.get $phase call $progress
                    local.get $left i32.const 1 i32.sub local.tee $left br_if $again))
                (func (export "first")
                  i32.const 1 call $steps call $pause i32.const 3 call $steps)
                (func (export "second") i32.const 2 call $steps))
              (core instance $m (instantiate $m (with "" (instance
                (export "pause" (func $pause)) (export "progress" (func $progress))))))
              (func (export "first") async (canon lift (core func $m "first")))
              (func (export "second") async (canon lift (core func $m "second"))))
        "#,
        )
        .unwrap();
        let scheduler = FuelScheduler::with_limits(INITIAL_FUEL, Some(AUTHORITY), None);
        let mut store = fuel_metrics_store(&runtime, scheduler);
        store.set_epoch_deadline(1);
        let mut linker = Linker::new(&engine);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
        let pause = Mutex::new(Some((started_tx, resume_rx)));
        linker
            .root()
            .func_wrap_concurrent(
                "pause",
                move |_cx: &Accessor<ComponentRunStates>, (): ()| {
                    let (start, resume) = pause.lock().unwrap().take().expect("one pause");
                    Box::pin(async move {
                        start.send(()).unwrap();
                        resume.await.unwrap();
                        Ok(())
                    })
                },
            )
            .unwrap();
        let phases = Arc::new(Mutex::new(Vec::new()));
        let marks = phases.clone();
        linker
            .root()
            .func_wrap(
                "progress",
                move |_: StoreContextMut<ComponentRunStates>, (phase,): (u32,)| {
                    let mut marks = marks.lock().unwrap();
                    marks.push(phase);
                    if scheduled && phase == 2 && marks.len().is_multiple_of(250) {
                        publisher.lock().unwrap().tick();
                    }
                    Ok(())
                },
            )
            .unwrap();
        store.set_fuel(AUTHORITY).unwrap();
        let a = linker
            .instantiate_async(&mut store, &component)
            .await
            .unwrap()
            .get_typed_func::<(), ()>(&mut store, "first")
            .unwrap();
        let b = linker
            .instantiate_async(&mut store, &component)
            .await
            .unwrap()
            .get_typed_func::<(), ()>(&mut store, "second")
            .unwrap();
        let witnessed = Arc::<AtomicUsize>::default();
        if scheduled {
            install_fuel_slice(&mut store.as_context_mut(), AUTHORITY).unwrap();
            store.call_hook(observe_call);
            let observed = witnessed.clone();
            store.fuel_refill_hook_async(move |ctx| {
                let state = ctx.data();
                if state.process_polls.load(Ordering::Relaxed) != state.calling_host_poll {
                    observed.fetch_add(1, Ordering::Relaxed);
                }
                Box::pin(on_fuel_refill(ctx))
            });
            install_epoch_fuel_callback(&mut store);
        } else {
            store.set_fuel(AUTHORITY).unwrap();
        }
        let mut polls = 0;
        let mut peak_calls = 0;
        let process_polls = store.data().process_polls.clone();
        {
            let mut run = std::pin::pin!(store.run_concurrent(async |cx| {
                tokio::try_join!(a.call_concurrent(cx, ()), async {
                    started_rx.await.unwrap();
                    b.call_concurrent(cx, ()).await?;
                    resume_tx.send(()).unwrap();
                    Ok(())
                })
            }));
            poll_fn(|cx| {
                if driver == SiblingDriver::ProcessPolls {
                    process_polls.fetch_add(1, Ordering::Relaxed);
                }
                let before = phases.lock().unwrap().len();
                let result = run.as_mut().poll(cx);
                peak_calls = peak_calls.max(phases.lock().unwrap().len() - before);
                polls += 1;
                result
            })
            .await
            .unwrap()
            .unwrap();
        }
        let phases = phases.lock().unwrap();
        assert_eq!(phases.len(), 3000);
        for (i, &phase) in phases.iter().enumerate() {
            assert_eq!(phase as usize, 1 + i / 1000, "wrong resumed continuation");
        }
        assert_eq!(
            witnessed.load(Ordering::Relaxed) > 0,
            driver == SiblingDriver::ProcessPolls,
            "expected the traced refill to distinguish the outer driver {driver:?}"
        );
        let charge = if scheduled {
            assert_eq!(store.data().opened_epoch, 4);
            charged_oneshot_fuel(&store, AUTHORITY)
        } else {
            AUTHORITY - store.get_fuel().unwrap()
        };
        (charge, polls, peak_calls)
    }

    #[tokio::test]
    async fn p3_siblings_share_one_handoff_allowance_and_lifetime_ledger() {
        let (reference_charge, _, _) = run_siblings(SiblingDriver::Unscheduled).await;
        for driver in [SiblingDriver::StoreOnly, SiblingDriver::ProcessPolls] {
            let (charged, polls, peak_calls) = run_siblings(driver).await;
            assert_eq!(charged, reference_charge);
            // Each phase costs less than one interval. Crossing two phases in
            // one poll must still respect the shared allowance. The fixture
            // executes seven units per mark and fewer than 40 outside the loops.
            let upper = 7 * peak_calls + 40;
            assert!(
                upper
                    <= (YIELD_INTERVAL + u64::from(crate::engine::FUEL_CHECKPOINT_INTERVAL) - 1)
                        as usize
            );
            eprintln!("P3 siblings driver={driver:?} outer_store_polls={polls} charge={charged} peak_charge_upper={upper}");
        }
    }

    #[tokio::test]
    async fn guest_realloc_resumes_after_preemption_during_result_lowering() {
        // The routing-key import lowers its string result through guest realloc.
        // Give that one allocation a known finite workload and verify both
        // the result bytes and the charged difference against the original.
        let expanded = ROUTING_KEY_PROBE_COMPONENT.replace(
            "(local $ret i32)",
            "(local $ret i32) (local $n i32)
             i32.const 10000 local.set $n
             (loop $work local.get $n i32.const 1 i32.sub local.tee $n br_if $work)",
        );
        const TOTAL: u64 = 200_000;
        let mut charges = Vec::new();
        for (component, epoch) in [
            (ROUTING_KEY_PROBE_COMPONENT, None),
            (expanded.as_str(), None),
            (expanded.as_str(), NonZeroU64::new(8_000)),
        ] {
            let observer = FuelObserver::default();
            let mut renewals = 0;
            let (mut store, probe, mut publisher) = linked_routing_key_probe_bytes_with_fuel(
                component.as_bytes(),
                FuelScheduler::with_limits(INITIAL_FUEL, Some(TOTAL), epoch),
                Some(observer.clone()),
            )
            .await;
            let (value, polls) = {
                let mut run = std::pin::pin!(probe.call_async(&mut store, ()));
                let mut polls = 0;
                let (value,) = poll_fn(|cx| {
                    polls += 1;
                    let result = run.as_mut().poll(cx);
                    if observer.suspension_count() > renewals {
                        // Poll the same lowered call again before authorizing more work.
                        assert!(result.is_pending());
                        assert!(run.as_mut().poll(cx).is_pending());
                        assert_eq!(observer.suspension_count(), renewals + 1);
                        renewals += 1;
                        publisher.tick();
                    }
                    result
                })
                .await
                .unwrap();
                (value, polls)
            };
            assert_eq!(
                value,
                "bafkr4ifcoue3f52zpzpz2xei7dqhs3gajm326llyljbwisxkwea7hbowyy"
            );
            assert_eq!(renewals > 1, epoch.is_some());
            let charge = charged_oneshot_fuel(&store, TOTAL);
            let envelope = YIELD_INTERVAL + u64::from(crate::engine::FUEL_CHECKPOINT_INTERVAL) - 1;
            assert!(polls * envelope >= charge);
            charges.push(charge);
            eprintln!("guest realloc call polls={polls} charge={charge} epoch_renewals={renewals}");
        }
        assert_eq!(charges[1] - charges[0], 50_002);
        assert_eq!(
            charges[2], charges[1],
            "resumed call repeated or skipped work"
        );
    }

    #[tokio::test]
    async fn compute_only_start_returns_control_before_command_entry() {
        let (runtime, _publisher) = crate::engine::runtime_engine().unwrap();
        let command = P3_COUNTED_START_COMMAND.replace("i32.const 3000", "i32.const 20000");
        let proc = fuel_metrics_process(
            runtime,
            FuelScheduler::new(INITIAL_FUEL),
            &command,
            FuelObserver::default(),
        )
        .await;
        let mut run = std::pin::pin!(proc.run());
        let mut polls = 0;
        poll_fn(|cx| {
            polls += 1;
            run.as_mut().poll(cx)
        })
        .await
        .unwrap();
        let envelope = YIELD_INTERVAL + u64::from(crate::engine::FUEL_CHECKPOINT_INTERVAL) - 1;
        // The start loop alone executes five charged instructions per iteration.
        assert!(polls * envelope >= 100_000);
        eprintln!("compute-only startup charge >=100000 outer Proc polls={polls}");
    }
}
