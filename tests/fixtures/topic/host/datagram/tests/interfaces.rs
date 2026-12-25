//! Production snapshot service with injected Host generations and a recording sink.
mod observed;
use super::*;
use crate::process;
use authority::discovery_capnp::{interfaces, Transport};
use authority::discovery_types::encode_listen_suffix;
use tokio::sync::watch;
use ww::rpc::discovery::ConnectivityView;
use ww::rpc::topic::datagram::InterfaceView;

fn view_for(epoch: EpochGuard) -> Rc<InterfaceView> {
    InterfaceView::new(epoch, 2.try_into().unwrap())
}

fn install_with(
    view: &InterfaceView,
    replace: Option<u64>,
    host: &Host,
    listen_suffixes: &[Vec<u8>],
) -> capnp::Result<u64> {
    view.publish(replace, host.topic(), host.native_sink(), listen_suffixes)
}

fn install(view: &InterfaceView, replace: Option<u64>, host: &Host) -> capnp::Result<u64> {
    install_with(view, replace, host, &[])
}

fn tcp(port: u16) -> Vec<u8> {
    encode_listen_suffix(Transport::Tcp, port).unwrap()
}

fn quic(port: u16) -> Vec<u8> {
    encode_listen_suffix(Transport::QuicV1, port).unwrap()
}

// Local harness barrier only. The Cell issues exactly one watch and parks.
async fn waiter(view: &InterfaceView, pending: bool) {
    while view.has_waiter() != pending {
        tokio::task::yield_now().await;
    }
}

async fn conn_waiter(view: &ConnectivityView, pending: bool) {
    while view.has_waiter() != pending {
        tokio::task::yield_now().await;
    }
}

async fn connected(control: &Control, expected: bool) {
    loop {
        if control.connected.borrow().last().copied() == Some(expected) {
            return;
        }
        control.connected_started.notified().await;
    }
}

fn assert_cell_snapshot(control: &Control, revision: u64, expected: &[(u64, Vec<Vec<u8>>)]) {
    let snapshot = control.snapshot.borrow();
    let snapshot = snapshot.as_ref().expect("cell did not report listeners");
    assert_eq!(snapshot.revision, revision);
    assert_eq!(snapshot.interfaces.as_slice(), expected);
}

struct Snapshot {
    revision: u64,
    entries: Vec<(u64, Topic, candidate_sink::Client)>,
}

async fn read(view: &interfaces::Client, after: u64) -> capnp::Result<Snapshot> {
    let mut call = view.watch_request();
    call.get().set_after(after);
    let response = call.send().promise.await?;
    let snapshot = response.get()?;
    let mut entries = vec![];
    for row in snapshot.get_interfaces()? {
        entries.push((row.get_generation(), row.get_topic()?, row.get_sink()?));
    }
    Ok(Snapshot {
        revision: snapshot.get_revision(),
        entries,
    })
}

async fn rejected(topic: &Topic, sink: &candidate_sink::Client, code: CallFailureCode) {
    expect_failure(publish(topic, b"late").await, code);
    expect_failure(
        submit(sink, &peer(1).to_bytes(), *SOURCE.ip(), PORT).await,
        code,
    );
}

#[tokio::test]
async fn revisions_cancellation_and_terminal_wakeups() {
    let local = tokio::task::LocalSet::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        local.run_until(async {
            let (epochs, receiver) = watch::channel(Epoch::zero());
            let epoch = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let host = Host::new(epoch.clone(), recorder())?;
            let view = view_for(epoch.clone());
            let client = view.client();
            let initial = read(&client, 0).await?;
            assert_eq!(initial.revision, 1);
            assert!(initial.entries.is_empty());
            for after in [2, u64::MAX] {
                assert_eq!(
                    read(&client, after).await.err().unwrap().kind,
                    capnp::ErrorKind::Failed
                );
            }
            {
                let mut pending = Box::pin(read(&client, 1));
                tokio::select! {
                    _ = waiter(&view, true) => {},
                    _ = &mut pending => panic!("current revision returned early"),
                }
                assert_eq!(
                    read(&view.client(), 0).await.err().unwrap().kind,
                    capnp::ErrorKind::Overloaded
                );
            }
            waiter(&view, false).await;
            assert_eq!(install(&view, None, &host)?, 2);
            let old = read(&client, 1).await?;
            let (id, topic, sink) = &old.entries[0];
            let pending = read(&client, 2);
            tokio::pin!(pending);
            tokio::select! {
                _ = waiter(&view, true) => {},
                _ = &mut pending => panic!("no change yet"),
            }
            view.withdraw(*id)?;
            install(&view, None, &host)?;
            view.withdraw(*id)?;
            expect_failure(
                install(&view, Some(*id), &host).map(drop),
                CallFailureCode::TargetRevoked,
            );
            let latest = pending.await?;
            assert_eq!(latest.revision, 4);
            assert_eq!(latest.entries.len(), 1);
            assert_eq!(latest.entries[0].0, 4);
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;
            let (_, topic, sink) = &latest.entries[0];
            let (result, ()) = tokio::join!(read(&client, 4), async {
                waiter(&view, true).await;
                view.clear().unwrap();
            });
            let empty = result?;
            assert_eq!(empty.revision, 5);
            assert!(empty.entries.is_empty());
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;
            let (result, ()) = tokio::join!(read(&client, 5), async move {
                waiter(&view, true).await;
                drop(view);
            });
            assert_eq!(result.err().unwrap().kind, capnp::ErrorKind::Disconnected);
            assert!(read(&client, 0).await.is_err());

            // With no consumer, superseded entries must not accumulate.
            let churn = view_for(epoch.clone());
            let mut owner = host.native_sink();
            let mut generation = churn.publish(None, host.topic(), owner.clone(), &[])?;
            for _ in 0..128 {
                let previous = Rc::downgrade(&owner);
                owner = host.native_sink();
                generation = churn.publish(Some(generation), host.topic(), owner.clone(), &[])?;
                assert!(previous.upgrade().is_none());
            }
            drop(owner);
            let last = read(&churn.client(), 1).await?;
            assert_eq!(last.revision, generation);
            assert_eq!(last.entries.len(), 1);
            drop(churn);
            let (_, topic, sink) = &last.entries[0];
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;

            let replacement = view_for(epoch);
            let client = replacement.client();
            install(&replacement, None, &host)?;
            let current = read(&client, 0).await?;
            let (result, ()) = tokio::join!(read(&client, 2), async {
                waiter(&replacement, true).await;
                epochs.send_modify(|epoch| epoch.seq += 1);
            });
            expect_failure(result.map(drop), CallFailureCode::StaleEpoch);
            expect_failure(
                read(&client, 0).await.map(drop),
                CallFailureCode::StaleEpoch,
            );
            let (_, topic, sink) = &current.entries[0];
            rejected(topic, sink, CallFailureCode::StaleEpoch).await;
            assert!(!replacement.has_waiter());
            host.retire().await;
            Ok::<_, Error>(())
        }),
    )
    .await
    .expect("interface lifecycle stalled")
    .unwrap();
}

async fn applied(control: &Control, pid0: &process::Client, revision: u64, starts: u64, live: u64) {
    tokio::select! {
        _ = control.started.notified() => {
            assert_eq!(control.entered.borrow().last(), Some(&((revision << 32) | (starts << 16) | live)));
        }
        _ = pid0.wait_request().send().promise => panic!("PID0 exited before revision {revision}"),
    }
}

async fn park(control: &Control, view: &InterfaceView) {
    control.release.notify_one();
    waiter(view, true).await;
}

async fn deliver(host: &Host, seq: u8) -> capnp::Result<()> {
    host.observe(Packet {
        ingress: Some(host.scope.interface.index),
        ..host.packet(&data(seq))
    })
    .await?;
    let (_, bytes) = host.scope.port.recv().await?;
    assert_eq!(&*bytes, &[seq]);
    let record = host.scope.recorder.records.borrow_mut().pop().unwrap();
    assert!(Rc::ptr_eq(&record.interface, &host.scope.interface));
    assert_eq!(record.address, SocketAddrV4::new(*SOURCE.ip(), PORT));
    Ok(())
}

async fn exercise(executor: executor::Client, filtered: bool) -> capnp::Result<()> {
    let (epochs, receiver) = watch::channel(Epoch::zero());
    let epoch = EpochGuard {
        issued_seq: 0,
        receiver,
    };
    let view = view_for(epoch.clone());
    let connectivity = ConnectivityView::new(epoch.clone());
    let (control, commands) = Control::new(true);
    let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
    let pid0 = launch(
        &executor,
        &epoch,
        if filtered { "filtered-pid0" } else { "pid0" },
        [
            ("discovery.interfaces", view.client().client),
            ("discovery.connectivity", connectivity.client().client),
            ("executor", executor.clone().client),
            ("control", driver.client),
        ],
    )
    .await?;
    let recorder = recorder();
    let a = Host::new(epoch.clone(), recorder.clone())?;
    let b = Host::configured(
        epoch.clone(),
        recorder.clone(),
        Interface {
            index: 8,
            local: Ipv4Addr::new(192, 0, 2, 2),
        },
        GROUP,
    )?;
    let replacement = Host::new(epoch.clone(), recorder.clone())?;
    let transient = Host::new(epoch, recorder)?;

    applied(&control, &pid0, 1, 0, 0).await;
    park(&control, &view).await;
    install(&view, None, &a)?;
    let first = u64::from(!filtered);
    applied(&control, &pid0, 2, first, first).await;
    if !filtered {
        deliver(&a, 1).await?;
    }
    park(&control, &view).await;
    install(&view, None, &b)?;
    applied(&control, &pid0, 3, first + 1, first + 1).await;
    deliver(&b, 2).await?;
    assert_eq!(
        install(&view, None, &transient).unwrap_err().kind,
        capnp::ErrorKind::Overloaded
    );
    assert_eq!(read(&view.client(), 0).await?.revision, 3);

    // Keep the Cell at the barrier. No pending watch can cause revocation.
    let before = read(&view.client(), 0).await?;
    let (_, old_topic, old_sink) = &before.entries[0];
    install(&view, Some(2), &transient)?;
    rejected(old_topic, old_sink, CallFailureCode::TargetRevoked).await;
    install(&view, Some(4), &replacement)?;
    deliver(&b, 3).await?;
    control.release.notify_one();
    applied(&control, &pid0, 5, first + 2, 2).await;
    deliver(&replacement, 4).await?;
    park(&control, &view).await;
    view.withdraw(3)?;
    applied(&control, &pid0, 6, first + 2, 1).await;
    deliver(&replacement, 5).await?;
    park(&control, &view).await;
    view.clear()?;
    applied(&control, &pid0, 7, first + 2, 0).await;
    park(&control, &view).await;
    install(&view, None, &replacement)?;
    applied(&control, &pid0, 8, first + 3, 1).await;
    deliver(&replacement, 6).await?;
    park(&control, &view).await;
    control.waiting.notified().await;
    if filtered {
        commands.send(Command::Cancel).await.unwrap();
        control.waiting.notified().await;
        waiter(&view, false).await;
        conn_waiter(&connectivity, false).await;
        assert_eq!(read(&view.client(), 0).await?.revision, 8);
        commands.send(Command::Exit).await.unwrap();
    } else {
        epochs.send_modify(|current| current.seq += 1);
    }
    check_exit("PID0", &pid0).await?;
    assert!(!view.has_waiter());
    assert!(!connectivity.has_waiter());
    drop(view);
    for host in [a, b, transient, replacement] {
        host.retire().await;
    }
    Ok(())
}

#[tokio::test]
async fn one_discovery_cell_tracks_replacements_through_pid0() {
    check(async |executor| exercise(executor, false).await).await;
}

#[tokio::test]
async fn custom_pid0_filters_the_same_view() {
    check(async |executor| exercise(executor, true).await).await;
}

#[tokio::test]
async fn listeners_and_connectivity_through_pid0() {
    check(async |executor| {
        for filtered in [false, true] {
            let (epochs, receiver) = watch::channel(Epoch::zero());
            let epoch = EpochGuard {
                issued_seq: 0,
                receiver,
            };
            let view = view_for(epoch.clone());
            let connectivity = ConnectivityView::new(epoch.clone());
            let (control, commands) = Control::new(true);
            let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
            let pid0 = launch(
                &executor,
                &epoch,
                if filtered { "filtered-pid0" } else { "pid0" },
                [
                    ("discovery.interfaces", view.client().client),
                    ("discovery.connectivity", connectivity.client().client),
                    ("executor", executor.clone().client),
                    ("control", driver.client),
                ],
            )
            .await?;
            let recorder = recorder();
            let a = Host::new(epoch.clone(), recorder.clone())?;
            let b = Host::configured(
                epoch.clone(),
                recorder.clone(),
                Interface {
                    index: 8,
                    local: Ipv4Addr::new(192, 0, 2, 2),
                },
                GROUP,
            )?;
            let replacement = Host::new(epoch.clone(), recorder.clone())?;
            let first = u64::from(!filtered);

            applied(&control, &pid0, 1, 0, 0).await;
            assert_cell_snapshot(&control, 1, &[]);
            park(&control, &view).await;
            connected(&control, false).await;
            conn_waiter(&connectivity, true).await;

            let a_suffix = vec![tcp(2025)];
            let b_suffix = vec![tcp(2026), quic(2027)];
            let a_id = install_with(&view, None, &a, &a_suffix)?;
            assert_eq!(a_id, 2);
            applied(&control, &pid0, 2, first, first).await;
            let expected = if filtered {
                vec![]
            } else {
                vec![(2, a_suffix.clone())]
            };
            assert_cell_snapshot(&control, 2, &expected);
            if !filtered {
                deliver(&a, 1).await?;
            }
            park(&control, &view).await;

            let b_id = install_with(&view, None, &b, &b_suffix)?;
            assert_eq!(b_id, 3);
            applied(&control, &pid0, 3, first + 1, first + 1).await;
            // The custom PID0 hides generation 2 and removes QUIC suffixes.
            let expected = if filtered {
                vec![(3, vec![tcp(2026)])]
            } else {
                vec![(2, a_suffix.clone()), (3, b_suffix.clone())]
            };
            assert_cell_snapshot(&control, 3, &expected);
            // The snapshot sink preserves the selected QUIC v1 transport.
            let snapshot = read(&view.client(), 0).await?;
            let (_, _, b_sink) = snapshot
                .entries
                .iter()
                .find(|(generation, _, _)| *generation == b_id)
                .unwrap();
            let proposed = peer(9).to_bytes();
            submit_with(
                b_sink,
                &proposed,
                *SOURCE.ip(),
                43145,
                Some(Transport::QuicV1),
            )
            .await?;
            {
                let record = recorder.records.borrow_mut().pop().unwrap();
                assert_eq!(record.transport, Transport::QuicV1);
                assert_eq!(record.address.port(), 43145);
            }
            submit_with(b_sink, &proposed, *SOURCE.ip(), 43145, Some(Transport::Tcp)).await?;
            {
                let record = recorder.records.borrow_mut().pop().unwrap();
                assert_eq!(record.transport, Transport::Tcp);
                assert_eq!(record.address.port(), 43145);
            }
            deliver(&b, 2).await?;
            park(&control, &view).await;

            // Listener-only update preserves generation 3 and its subscription.
            let b_updated = vec![quic(2029)];
            assert_eq!(view.update_listeners(b_id, &b_updated)?, 4);
            applied(&control, &pid0, 4, first + 1, first + 1).await;
            let expected = if filtered {
                vec![(3, vec![])]
            } else {
                vec![(2, a_suffix.clone()), (3, b_updated.clone())]
            };
            assert_cell_snapshot(&control, 4, &expected);
            deliver(&b, 3).await?;
            park(&control, &view).await;

            // Withdraw both listeners from interface 2; request-only remains valid.
            assert_eq!(view.update_listeners(a_id, &[])?, 5);
            applied(&control, &pid0, 5, first + 1, first + 1).await;
            let expected = if filtered {
                vec![(3, vec![])]
            } else {
                vec![(2, vec![]), (3, b_updated.clone())]
            };
            assert_cell_snapshot(&control, 5, &expected);
            // Keep the fixture's shared recording window below its rate limit.
            recorder.second.set(1);
            if !filtered {
                deliver(&a, 4).await?;
            }
            deliver(&b, 5).await?;

            let before = read(&view.client(), 0).await?;
            let (_, old_topic, old_sink) = before
                .entries
                .iter()
                .find(|(generation, _, _)| *generation == a_id)
                .unwrap();
            park(&control, &view).await;

            // Connectivity transitions run independently of the interface barrier.
            conn_waiter(&connectivity, true).await;
            assert!(connectivity.set(true)?);
            connected(&control, true).await;
            conn_waiter(&connectivity, true).await;
            assert!(connectivity.set(false)?);
            connected(&control, false).await;
            conn_waiter(&connectivity, true).await;
            deliver(&b, 6).await?;
            let replacement_id = install_with(&view, Some(a_id), &replacement, &[tcp(2030)])?;
            assert_eq!(replacement_id, 6);
            applied(&control, &pid0, 6, first + 2, 2).await;
            let expected = if filtered {
                vec![(3, vec![]), (6, vec![tcp(2030)])]
            } else {
                vec![(3, b_updated.clone()), (6, vec![tcp(2030)])]
            };
            assert_cell_snapshot(&control, 6, &expected);
            rejected(old_topic, old_sink, CallFailureCode::TargetRevoked).await;
            view.withdraw(a_id)?;
            assert_eq!(read(&view.client(), 0).await?.revision, 6);
            let error = view.update_listeners(a_id, &[tcp(9)]).unwrap_err();
            assert_eq!(
                call_failure_code(&error),
                Some(CallFailureCode::TargetRevoked)
            );
            deliver(&replacement, 7).await?;
            deliver(&b, 8).await?;

            park(&control, &view).await;
            control.waiting.notified().await;
            if filtered {
                commands.send(Command::Cancel).await.unwrap();
                control.waiting.notified().await;
                waiter(&view, false).await;
                conn_waiter(&connectivity, false).await;
                assert_eq!(read(&view.client(), 0).await?.revision, 6);
                commands.send(Command::Exit).await.unwrap();
            } else {
                epochs.send_modify(|current| current.seq += 1);
            }
            check_exit("PID0", &pid0).await?;
            assert!(!view.has_waiter());
            assert!(!connectivity.has_waiter());
            drop(view);
            drop(connectivity);
            for host in [a, b, replacement] {
                host.retire().await;
            }
        }
        Ok(())
    })
    .await;
}
