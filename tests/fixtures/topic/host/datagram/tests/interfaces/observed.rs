//! Exercise the Host publication path through injected and live observations.
use super::*;
use authority::discovery_capnp::connectivity;
use tokio::sync::mpsc;
use ww::host::interfaces::{Assignment, Change, InterfaceManager, Observer, Reconciled};
use ww::rpc::discovery::ConnectivityView;

async fn launch_discovery(
    executor: executor::Client,
    epoch: &EpochGuard,
    view: interfaces::Client,
    connectivity: connectivity::Client,
) -> capnp::Result<(Rc<Control>, mpsc::Sender<Command>, process::Client)> {
    let (control, commands) = Control::new(true);
    let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
    let pid0 = launch(
        &executor,
        epoch,
        "pid0",
        [
            ("discovery.interfaces", view.client),
            ("discovery.connectivity", connectivity.client),
            ("executor", executor.clone().client),
            ("control", driver.client),
        ],
    )
    .await?;
    applied(&control, &pid0, 1, 0, 0).await;
    Ok((control, commands, pid0))
}

async fn finish(
    view: &Rc<InterfaceView>,
    connectivity: &Rc<ConnectivityView>,
    control: &Control,
    commands: mpsc::Sender<Command>,
    pid0: process::Client,
) -> capnp::Result<()> {
    park(control, view).await;
    commands.send(Command::Cancel).await.unwrap();
    waiter(view, false).await;
    conn_waiter(connectivity, false).await;
    commands.send(Command::Exit).await.unwrap();
    check_exit("PID0", &pid0).await
}

fn row(index: u32, last: u8) -> Assignment {
    Assignment {
        interface: ww::host::interfaces::Interface {
            index: index.try_into().unwrap(),
            local: Ipv4Addr::new(192, 0, 2, last),
            prefix_len: 24,
        },
        eligible: true,
    }
}

async fn exchange(scope: &Scope, seq: u8) -> capnp::Result<()> {
    scope
        .observe(Packet {
            generation: &scope.interface,
            ingress: Some(scope.interface.index),
            destination: Some(GROUP),
            source: Some(SOURCE),
            data: &data(seq),
            truncated: false,
        })
        .await?;
    let (_, bytes) = scope.port.recv().await?;
    assert_eq!(&*bytes, &[seq]);
    let record = scope.recorder.records.borrow_mut().pop().unwrap();
    assert!(Rc::ptr_eq(&record.interface, &scope.interface));
    Ok(())
}

#[tokio::test]
async fn observer_recovery_keeps_one_cell_and_joins_owners() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let view = view_for(epoch.clone());
        let connectivity = ConnectivityView::new(epoch.clone());
        let (control, commands, pid0) =
            launch_discovery(executor, &epoch, view.client(), connectivity.client()).await?;
        let new_manager =
            || InterfaceManager::new(epoch.clone(), 8.try_into().unwrap(), 2.try_into().unwrap());
        let mut manager = new_manager();
        let obs = manager.subscribed();
        let recorder = recorder();
        let (ready, mut scopes) = mpsc::channel(2);
        let scan = |m: &mut InterfaceManager, observer: &Observer, rows: &[Assignment]| {
            let grants = m.grants();
            let ticket = m.begin_scan(observer).unwrap();
            let result = m.reconcile(ticket, rows, |generation| {
                let b = generation.interface();
                let grants = grants.clone();
                let (epoch, view, recorder, ready) =
                    (epoch.clone(), view.clone(), recorder.clone(), ready.clone());
                async move {
                    let host = Host::configured(
                        epoch,
                        recorder,
                        Interface {
                            index: b.index.get(),
                            local: b.local,
                        },
                        GROUP,
                    )
                    .unwrap();
                    let sink = host.native_sink();
                    ready
                        .try_send((host.scope.clone(), Rc::downgrade(&sink)))
                        .unwrap();
                    grants
                        .serve(generation, view, host.topic(), sink, &[])
                        .await
                        .unwrap();
                    host.retire().await;
                }
            });
            assert_eq!(result, Reconciled::Current);
        };
        let (a, b, c) = (row(7, 1), row(8, 2), row(7, 3));
        let stale = manager.begin_scan(&obs).unwrap();
        manager.observe(&obs, Change::Rescan);
        assert_eq!(
            manager.reconcile(stale, &[a], |_| async { panic!("stale scan") }),
            Reconciled::Stale
        );
        scan(&mut manager, &obs, &[a]);
        let (old, _) = scopes.recv().await.unwrap();
        control.release.notify_one();
        applied(&control, &pid0, 2, 1, 1).await;
        exchange(&old, 1).await?;
        park(&control, &view).await;
        scan(&mut manager, &obs, &[a, b]);
        let (healthy, _) = scopes.recv().await.unwrap();
        applied(&control, &pid0, 3, 2, 2).await;
        let retained = read(&view.client(), 0).await?;
        manager.observe(&obs, Change::Address(a.interface.local));
        // No yield to the cancelled task or to the Cell.
        assert!(old.check().is_err());
        assert!(healthy.check().is_ok());
        let (_, topic, sink) = &retained.entries[0];
        rejected(topic, sink, CallFailureCode::TargetRevoked).await;
        manager.next_exit().await.1.unwrap();
        scan(&mut manager, &obs, &[c, b]);
        let (fresh, _) = scopes.recv().await.unwrap();
        assert_eq!(fresh.interface.local, c.interface.local);
        control.release.notify_one();
        applied(&control, &pid0, 5, 3, 2).await;
        exchange(&healthy, 2).await?;
        exchange(&fresh, 3).await?;
        park(&control, &view).await;
        manager.observe(&obs, Change::Link(c.interface.index));
        applied(&control, &pid0, 6, 3, 1).await;
        manager.next_exit().await.1.unwrap();
        exchange(&healthy, 4).await?;
        park(&control, &view).await;
        manager.observe(&obs, Change::Lost);
        applied(&control, &pid0, 7, 3, 0).await;
        manager.next_exit().await.1.unwrap();
        park(&control, &view).await;
        scan(&mut manager, &obs, &[b]);
        let (interim, _) = scopes.recv().await.unwrap();
        applied(&control, &pid0, 8, 4, 1).await;
        park(&control, &view).await;
        manager.observe(&obs, Change::Failed);
        assert!(interim.check().is_err());
        assert!(manager.begin_scan(&obs).is_none());
        manager.shutdown().await.unwrap();
        applied(&control, &pid0, 9, 4, 0).await;
        // A failed platform watch returns after joining its owners. Restart
        // with a new manager and the same delegated view and Cell.
        let mut manager = new_manager();
        let mut replacement = manager.subscribed();
        park(&control, &view).await;
        scan(&mut manager, &replacement, &[b]);
        let (mut recovered, mut target) = scopes.recv().await.unwrap();
        drop(obs);
        applied(&control, &pid0, 10, 5, 1).await;
        exchange(&recovered, 5).await?;

        // Keep the Cell at revision 10 with its subscription. Reuse the
        // same binding through 128 complete manager lifetimes.
        let client = view.client();
        let mut snapshot = read(&client, 0).await?;
        assert_eq!(snapshot.revision, 10);
        for _ in 0..128 {
            let stale = manager.begin_scan(&replacement).unwrap();
            let (key, topic, sink) = &snapshot.entries[0];
            let queued = sink.submit_request().send();
            assert!(target.upgrade().is_some());
            manager.observe(&replacement, Change::Failed);
            // Both grants must be dead before the owner can poll cleanup.
            assert!(recovered.check().is_err());
            assert!(target.upgrade().is_none());
            let retired = Rc::downgrade(&recovered);
            drop(recovered);
            manager.shutdown().await.unwrap();
            assert!(retired.upgrade().is_none());
            manager = new_manager();
            let next = manager.subscribed();
            scan(&mut manager, &next, &[b]);
            (recovered, target) = scopes.recv().await.unwrap();

            // Replay stale events and collect the old RPC result only
            // after the new owner has published its grants.
            manager.observe(&replacement, Change::Lost);
            assert_eq!(
                manager.reconcile(stale, &[], |_| async { panic!("late scan") }),
                Reconciled::Stale
            );
            replacement = next;
            view.withdraw(*key)?;
            expect_failure(
                queued.promise.await.map(drop),
                CallFailureCode::TargetRevoked,
            );
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;
            let latest = read(&client, snapshot.revision).await?;
            assert_eq!(latest.revision, snapshot.revision + 2);
            assert_eq!(latest.entries.len(), 1);
            assert!(latest.entries[0].0 > *key);
            assert!(recovered.check().is_ok());
            snapshot = latest;
        }
        control.release.notify_one();
        applied(&control, &pid0, snapshot.revision, 6, 1).await;
        exchange(&recovered, 6).await?;
        park(&control, &view).await;
        manager.shutdown().await.unwrap();
        assert!(recovered.check().is_err());
        applied(&control, &pid0, snapshot.revision + 1, 6, 0).await;
        finish(&view, &connectivity, &control, commands, pid0).await
    })
    .await
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "requires interface_observer_linux.py --topic-wasm in a private namespace"]
async fn namespace() {
    fn step(name: &str) {
        println!("STEP {name}");
        let mut reply = String::new();
        std::io::stdin().read_line(&mut reply).unwrap();
        assert_eq!(reply.trim(), name);
    }

    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let manager =
            InterfaceManager::new(epoch.clone(), 32.try_into().unwrap(), 2.try_into().unwrap());
        let view = view_for(epoch.clone());
        let connectivity = ConnectivityView::new(epoch.clone());
        let (control, commands, pid0) =
            launch_discovery(executor, &epoch, view.client(), connectivity.client()).await?;
        let stop = ww::rpc::local_tasks::shutdown_token();
        let mut run = std::pin::pin!(manager.watch_multicast(
            stop.clone(),
            view.clone(),
            ww::rpc::NetworkState::default(),
            GROUP,
            limits(),
            |_| Rc::new(Reject)
        ));
        assert!(futures::poll!(&mut run).is_pending());
        let changes = async {
            for (name, revision, starts, live) in [
                ("startup", 2, 1, 1),
                ("replace", 4, 2, 1),
                ("remove", 5, 2, 0),
                ("restore", 6, 3, 1),
            ] {
                let previous = read(&view.client(), 0).await?;
                step(name);
                let mut after = previous.revision;
                while after < revision {
                    after = read(&view.client(), after).await?.revision;
                }
                for (_, topic, sink) in previous.entries {
                    rejected(&topic, &sink, CallFailureCode::TargetRevoked).await;
                }
                control.release.notify_one();
                applied(&control, &pid0, revision, starts, live).await;
            }
            park(&control, &view).await;
            Ok::<_, Error>(())
        };
        tokio::select! {
            result = &mut run => panic!("observer stopped early: {result:?}"),
            result = changes => result?,
        }
        stop.cancel();
        run.await.unwrap();
        applied(&control, &pid0, 7, 3, 0).await;
        finish(&view, &connectivity, &control, commands, pid0).await
    })
    .await;
}

// Live observation tests check subscription lifecycle only. Only the
// controlled recording test accepts nominations.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Reject;
#[cfg(any(target_os = "linux", target_os = "macos"))]
impl candidate_sink::Server for Reject {}

#[cfg(target_os = "macos")]
#[tokio::test]
#[ignore = "requires a stable eligible IPv4 assignment"]
async fn passive() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let manager = InterfaceManager::new(
            epoch.clone(),
            256.try_into().unwrap(),
            1.try_into().unwrap(),
        );
        let view = view_for(epoch.clone());
        let connectivity = ConnectivityView::new(epoch.clone());
        let (control, commands, pid0) =
            launch_discovery(executor, &epoch, view.client(), connectivity.client()).await?;
        park(&control, &view).await;
        let stop = ww::rpc::local_tasks::shutdown_token();
        let grants = manager.grants();
        let mut run = std::pin::pin!(manager.watch(stop.clone(), |generation| {
            let (grants, view, epoch) = (grants.clone(), view.clone(), epoch.clone());
            async move {
                // Real Darwin observer, no multicast joins on the operator's links.
                let topic = DatagramTopic::new("passive", GROUP, epoch, limits()).unwrap();
                grants
                    .serve(generation, view, &topic, Rc::new(Reject), &[])
                    .await
                    .unwrap();
                topic.shutdown().await;
            }
        }));
        tokio::select! {
            result = &mut run => panic!("observer stopped early: {result:?}"),
            () = applied(&control,&pid0,2,1,1) => {},
        }
        park(&control, &view).await;
        stop.cancel();
        run.await.unwrap();
        applied(&control, &pid0, 3, 1, 0).await;
        finish(&view, &connectivity, &control, commands, pid0).await
    })
    .await;
}
