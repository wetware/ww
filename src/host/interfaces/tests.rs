use super::*;
use authority::Epoch;
use std::{cell::Cell, rc::Rc, time::Duration};
use tokio::{
    sync::{oneshot, watch},
    task::LocalSet,
};

fn row(index: u32, last: u8) -> Assignment {
    Assignment {
        interface: Interface {
            index: index.try_into().unwrap(),
            local: Ipv4Addr::new(192, 0, 2, last),
            prefix_len: 24,
        },
        eligible: true,
    }
}

fn manager(epoch: EpochGuard) -> InterfaceManager {
    InterfaceManager::new(epoch, 8.try_into().unwrap(), 2.try_into().unwrap())
}

async fn check(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(5), LocalSet::new().run_until(test))
        .await
        .expect("interface owner stalled");
}

fn setup() -> (InterfaceManager, Observer) {
    let mut m = manager(EpochGuard::fixed(Epoch::zero()));
    let obs = m.subscribed();
    (m, obs)
}

async fn idle(g: Arc<Generation>) {
    g.cancelled().await;
}

fn apply(m: &mut InterfaceManager, obs: &Observer, rows: &[Assignment]) -> Reconciled {
    let scan = m.begin_scan(obs).unwrap();
    m.reconcile(scan, rows, idle)
}

fn current(m: &InterfaceManager, row: Assignment) -> Arc<Generation> {
    let g = m.slots[&row.interface.index].generation.clone();
    assert_eq!(g.interface(), row.interface);
    assert!(g.is_live());
    g
}

async fn joined(m: &mut InterfaceManager, row: Assignment) {
    let (index, result) = m.next_exit().await;
    result.unwrap();
    assert_eq!(index, row.interface.index);
}

#[tokio::test]
async fn stale_startup_scans_and_superseded_observers_cannot_install_owners() {
    check(async {
        let (mut m, obs) = setup();
        let a = row(41, 1);
        let b = row(42, 2);
        let mixed = m.begin_scan(&obs).unwrap();
        m.observe(&obs, Change::Link(a.interface.index));
        assert_eq!(m.reconcile(mixed, &[a], idle), Reconciled::Stale);
        assert!(m.slots.is_empty());
        let stale = m.begin_scan(&obs).unwrap();
        let newer = m.begin_scan(&obs).unwrap();
        assert_eq!(m.reconcile(stale, &[a], idle), Reconciled::Stale);
        assert_eq!(m.reconcile(newer, &[b], idle), Reconciled::Current);
        let original = current(&m, b);
        let ahead = m.begin_scan(&obs).unwrap();
        m.observe(&obs, Change::Rescan);
        assert_eq!(m.reconcile(ahead, &[], idle), Reconciled::Stale);
        assert!(original.is_live());
        let pending = m.begin_scan(&obs).unwrap();
        m.observe(&obs, Change::Failed);
        assert!(!original.is_live());
        assert!(m.begin_scan(&obs).is_none());
        joined(&mut m, b).await;
        let fresh = m.subscribed();
        assert_eq!(m.reconcile(pending, &[a], idle), Reconciled::Stale);
        apply(&mut m, &fresh, &[b]);
        let next = current(&m, b);
        m.observe(&obs, Change::Lost);
        drop(obs);
        assert!(next.is_live());
        let pending = m.begin_scan(&fresh).unwrap();
        drop(fresh);
        assert!(!next.is_live());
        assert_eq!(m.reconcile(pending, &[a], idle), Reconciled::Stale);
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn identical_replacement_and_index_reuse_preserve_the_other_link_indefinitely() {
    LocalSet::new()
        .run_until(async {
            let (mut m, obs) = setup();
            let (a, b) = (row(41, 5), row(42, 6));
            assert_eq!(apply(&mut m, &obs, &[b, a]), Reconciled::Current);
            let survivor = current(&m, b);
            let mut old = current(&m, a);
            let attempt = old.child_token();
            attempt.cancel();
            assert!(old.is_live());
            for event in [
                Change::Address(a.interface.local),
                Change::Link(a.interface.index),
            ] {
                let child = old.child_token();
                m.observe(&obs, event);
                assert!(child.is_cancelled());
                assert!(!old.is_live());
                assert!(survivor.is_live());
                joined(&mut m, a).await;
                apply(&mut m, &obs, &[a, b]);
                let next = current(&m, a);
                assert!(!Arc::ptr_eq(&next, &old));
                assert!(old.child_token().is_cancelled());
                old = next;
            }
            // No periodic replacement. New aliases and order cannot dislodge a
            // still-eligible source, even after long idle intervals.
            for _ in 0..50 {
                tokio::time::advance(Duration::from_secs(86400)).await;
                m.observe(&obs, Change::Rescan);
                assert_eq!(
                    apply(&mut m, &obs, &[row(41, 1), b, a, a]),
                    Reconciled::Current
                );
                assert!(Arc::ptr_eq(&current(&m, a), &old));
                assert!(Arc::ptr_eq(&current(&m, b), &survivor));
            }
            let mut replacement = a;
            replacement.interface.prefix_len = 25;
            assert_eq!(
                apply(&mut m, &obs, &[replacement, b]),
                Reconciled::AtCapacity
            );
            assert!(!old.is_live());
            joined(&mut m, a).await;
            apply(&mut m, &obs, &[replacement, b]);
            let changed = current(&m, replacement);
            apply(&mut m, &obs, &[b]);
            assert!(!changed.is_live());
            assert!(survivor.is_live());
            m.shutdown().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn overlap_is_eligible_but_ambiguous_sources_are_withheld_across_all_rows() {
    check(async {
        let (mut m, obs) = setup();
        let (a, b, c) = (row(41, 1), row(42, 2), row(43, 1));
        apply(&mut m, &obs, &[b, a]);
        let old = current(&m, a);
        let healthy = current(&m, b);
        m.observe(&obs, Change::Address(c.interface.local));
        assert!(!old.is_live());
        joined(&mut m, a).await;
        for eligible in [true, false] {
            apply(&mut m, &obs, &[a, b, Assignment { eligible, ..c }]);
            assert_eq!(m.slots.len(), 1);
            assert!(healthy.is_live());
        }
        // The entire snapshot must be checked before applying owner limits.
        apply(&mut m, &obs, &[b, row(41, 9), a, row(41, 7), c]);
        let alternate = current(&m, row(41, 7));
        apply(&mut m, &obs, &[b, row(41, 7), row(55, 7)]);
        assert!(!alternate.is_live());
        joined(&mut m, a).await;
        let mut invalid = row(41, 3);
        invalid.interface.prefix_len = 33;
        let mut lo = row(1, 1);
        lo.interface.local = Ipv4Addr::LOCALHOST;
        apply(
            &mut m,
            &obs,
            &[
                b,
                lo,
                invalid,
                row(41, 0),
                row(41, 255),
                Assignment {
                    eligible: false,
                    ..a
                },
            ],
        );
        assert_eq!(m.slots.len(), 1);
        assert!(healthy.is_live());
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn loss_and_overflow_discard_continuity_even_for_equal_snapshots() {
    check(async {
        let (mut m, obs) = setup();
        let (a, b) = (row(41, 1), row(42, 2));
        for overflow in [false, true] {
            apply(&mut m, &obs, &[a, b]);
            let owners = [current(&m, a), current(&m, b)];
            let scan = m.begin_scan(&obs).unwrap();
            if overflow {
                assert_eq!(m.reconcile(scan, &[a; 9], idle), Reconciled::Overflow);
            } else {
                m.observe(&obs, Change::Lost);
                assert_eq!(m.reconcile(scan, &[a, b], idle), Reconciled::Stale);
            }
            assert!(owners.iter().all(|g| !g.is_live()));
            for _ in 0..2 {
                m.next_exit().await.1.unwrap();
            }
            apply(&mut m, &obs, &[a, b]);
            assert!(!Arc::ptr_eq(&owners[0], &current(&m, a)));
            assert!(!Arc::ptr_eq(&owners[1], &current(&m, b)));
        }
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn late_setup_and_blocked_cleanup_cannot_reuse_capacity() {
    check(async {
        let (mut m, obs) = setup();
        let (a, b, c) = (row(41, 1), row(42, 2), row(43, 3));
        let (ready, entered) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let mut barriers = Some((ready, gate));
        let published = Rc::new(Cell::new(false));
        let scan = m.begin_scan(&obs).unwrap();
        m.reconcile(scan, &[a], |g| {
            let (ready, gate) = barriers.take().unwrap();
            let published = published.clone();
            async move {
                ready.send(()).unwrap();
                gate.await.unwrap();
                if g.is_live() {
                    published.set(true);
                }
            }
        });
        entered.await.unwrap();
        m.observe(&obs, Change::Link(a.interface.index));
        for _ in 0..16 {
            assert_eq!(apply(&mut m, &obs, &[c, b, a]), Reconciled::AtCapacity);
            assert_eq!(m.slots.len(), 2);
            assert!(futures::poll!(std::pin::pin!(m.next_exit())).is_pending());
        }
        let healthy = current(&m, b);
        release.send(()).unwrap();
        joined(&mut m, a).await;
        assert!(!published.get());
        assert_eq!(apply(&mut m, &obs, &[c, b, a]), Reconciled::AtCapacity);
        assert!(current(&m, a).is_live());
        assert!(healthy.is_live());
        assert!(!m.slots.contains_key(&c.interface.index));
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn epoch_retirement_wakes_idle_owners_and_rejects_late_scans() {
    check(async {
        let (tx, receiver) = watch::channel(Epoch::zero());
        let mut m = manager(EpochGuard {
            issued_seq: 0,
            receiver,
        });
        let obs = m.subscribed();
        let a = row(41, 1);
        let (ready, entered) = oneshot::channel();
        let mut ready = Some(ready);
        let scan = m.begin_scan(&obs).unwrap();
        m.reconcile(scan, &[a], |g| {
            let ready = ready.take().unwrap();
            async move {
                ready.send(()).unwrap();
                g.cancelled().await;
            }
        });
        entered.await.unwrap();
        let old = current(&m, a);
        let pending = old.child_token();
        let scan = m.begin_scan(&obs).unwrap();
        tx.send_modify(|e| e.seq += 1);
        assert!(!old.is_live());
        assert_eq!(m.reconcile(scan, &[a], idle), Reconciled::Stale);
        joined(&mut m, a).await;
        assert!(pending.is_cancelled());
        assert!(m.begin_scan(&obs).is_none());
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn executor_shutdown_and_manager_drop_release_unpolled_owners() {
    check(async {
        for drop_owner in [true, false] {
            let scope = local_tasks::LocalTaskScope::enter();
            let (mut m, obs) = setup();
            let a = row(41, 1);
            let scan = m.begin_scan(&obs).unwrap();
            m.reconcile(scan, &[a], |_| async { panic!("started after retirement") });
            let retained = current(&m, a);
            if drop_owner {
                drop(m);
            } else {
                scope.shutdown();
                m.shutdown().await.unwrap();
            }
            assert!(retained.child_token().is_cancelled());
            scope.shutdown();
            scope.wait().await;
            assert_eq!(Arc::strong_count(&retained), 1);
        }
    })
    .await;
}

#[tokio::test]
async fn unexpected_exit_cancels_descendants_and_requires_a_fresh_scan() {
    check(async {
        let (mut m, obs) = setup();
        let (a, b) = (row(41, 1), row(42, 2));
        let scan = m.begin_scan(&obs).unwrap();
        m.reconcile(scan, &[a, b], |g| async move {
            if g.interface() == b.interface {
                g.cancelled().await;
            }
            // Simulate A exiting during setup.
        });
        let old = current(&m, a);
        let pending = old.child_token();
        let survivor = current(&m, b);
        let stale = m.begin_scan(&obs).unwrap();
        joined(&mut m, a).await;
        assert!(pending.is_cancelled());
        assert_eq!(m.reconcile(stale, &[a], idle), Reconciled::Stale);
        apply(&mut m, &obs, &[a, b]);
        assert!(!Arc::ptr_eq(&old, &current(&m, a)));
        assert!(Arc::ptr_eq(&survivor, &current(&m, b)));
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn shutdown_waits_for_explicit_owner_cleanup() {
    check(async {
        let (mut m, obs) = setup();
        let a = row(41, 1);
        let (ready, entered) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        let (closing, retiring) = oneshot::channel();
        let mut barriers = Some((ready, closing, gate));
        let scan = m.begin_scan(&obs).unwrap();
        m.reconcile(scan, &[a], |g| {
            let (ready, closing, gate) = barriers.take().unwrap();
            async move {
                ready.send(()).unwrap();
                g.cancelled().await;
                closing.send(()).unwrap();
                gate.await.unwrap();
            }
        });
        entered.await.unwrap();
        let old = current(&m, a);
        let mut shutdown = std::pin::pin!(m.shutdown());
        assert!(futures::poll!(&mut shutdown).is_pending());
        assert!(!old.is_live());
        retiring.await.unwrap();
        assert!(futures::poll!(&mut shutdown).is_pending());
        release.send(()).unwrap();
        shutdown.await.unwrap();
        assert_eq!(Arc::strong_count(&old), 1);
    })
    .await;
}

#[tokio::test]
async fn publications_follow_slot_identity_and_release_targets_on_cancellation_and_epoch_exit() {
    use rpc::topic::{
        datagram::{DatagramLimits, DatagramTopic, InterfaceView},
        TopicLimits,
    };
    struct Sink;
    impl authority::discovery_capnp::candidate_sink::Server for Sink {}

    check(async {
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let view = InterfaceView::new(epoch.clone(), 1.try_into().unwrap());
        let mut m = manager(epoch.clone());
        let other = manager(epoch.clone());
        let observer = m.subscribed();
        let grants = m.grants();
        let a = row(7, 1);
        for retire_epoch in [false, true] {
            assert_eq!(apply(&mut m, &observer, &[a]), Reconciled::Current);
            let generation = current(&m, a);
            let topic = DatagramTopic::new(
                "test",
                "239.1.2.3:44000".parse().unwrap(),
                epoch.clone(),
                DatagramLimits {
                    ingress: TopicLimits {
                        payload_bytes: 1,
                        publications_per_second: 1,
                        registrations: 1,
                        queue_messages: 1,
                        queue_bytes: 7,
                    },
                    egress_per_second: 1,
                    egress_messages: 1,
                    egress_bytes: 1,
                },
            )
            .unwrap();
            let sink = Rc::new(Sink);
            let weak = Rc::downgrade(&sink);
            assert!(other
                .grants()
                .serve(generation.clone(), view.clone(), &topic, sink.clone(), &[])
                .await
                .is_err());
            let mut active =
                Box::pin(grants.serve(generation.clone(), view.clone(), &topic, sink, &[]));
            assert!(futures::poll!(&mut active).is_pending());
            assert!(grants
                .serve(generation.clone(), view.clone(), &topic, Rc::new(Sink), &[])
                .await
                .is_err());
            let reply = view.client().watch_request().send().promise.await.unwrap();
            assert_eq!(reply.get().unwrap().get_interfaces().unwrap().len(), 1);
            if retire_epoch {
                epochs.send_modify(|e| e.seq += 1);
                active.await.unwrap();
            } else {
                drop(active);
            }
            assert!(weak.upgrade().is_none());
            assert!(!generation.is_live());
            assert!(topic.port().check().is_err());
            topic.shutdown().await;
            joined(&mut m, a).await;
        }
        m.shutdown().await.unwrap();
        other.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn listener_metadata_updates_preserve_grants_and_cancel_on_retirement() {
    use authority::discovery_capnp::Transport;
    use authority::discovery_types::encode_listen_suffix;
    use membrane::{call_failure_code, CallFailureCode};
    use rpc::topic::{
        datagram::{DatagramLimits, DatagramTopic, InterfaceView},
        TopicLimits,
    };
    struct Sink;
    impl authority::discovery_capnp::candidate_sink::Server for Sink {}

    check(async {
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let view = InterfaceView::new(epoch.clone(), 2.try_into().unwrap());
        let mut m = manager(epoch.clone());
        let observer = m.subscribed();
        let grants = m.grants();
        let a = row(7, 1);
        let b = row(8, 2);
        assert_eq!(apply(&mut m, &observer, &[a, b]), Reconciled::Current);
        let ga = current(&m, a);
        let gb = current(&m, b);
        let topic = || {
            DatagramTopic::new(
                "test",
                "239.1.2.3:44000".parse().unwrap(),
                epoch.clone(),
                DatagramLimits {
                    ingress: TopicLimits {
                        payload_bytes: 1,
                        publications_per_second: 1,
                        registrations: 1,
                        queue_messages: 1,
                        queue_bytes: 7,
                    },
                    egress_per_second: 1,
                    egress_messages: 1,
                    egress_bytes: 1,
                },
            )
            .unwrap()
        };
        let (ta, tb) = (topic(), topic());
        let (sa, sb) = (Rc::new(Sink), Rc::new(Sink));
        let tcp = encode_listen_suffix(Transport::Tcp, 2025).unwrap();
        let quic = encode_listen_suffix(Transport::QuicV1, 2026).unwrap();
        assert_eq!(
            grants
                .serve(
                    ga.clone(),
                    view.clone(),
                    &ta,
                    sa.clone(),
                    &[vec![0x04, 1, 2, 3, 4]],
                )
                .await
                .unwrap_err()
                .kind,
            capnp::ErrorKind::Failed
        );
        let mut active_a = Box::pin(grants.serve(
            ga.clone(),
            view.clone(),
            &ta,
            sa.clone(),
            std::slice::from_ref(&tcp),
        ));
        assert!(futures::poll!(&mut active_a).is_pending());
        let mut active_b = Box::pin(grants.serve(
            gb.clone(),
            view.clone(),
            &tb,
            sb.clone(),
            std::slice::from_ref(&quic),
        ));
        assert!(futures::poll!(&mut active_b).is_pending());
        let read = || async {
            let reply = view.client().watch_request().send().promise.await.unwrap();
            let snapshot = reply.get().unwrap();
            let mut rows = Vec::new();
            for row in snapshot.get_interfaces().unwrap() {
                rows.push((
                    row.get_generation(),
                    row.validated_listen_suffixes().unwrap(),
                ));
            }
            (snapshot.get_revision(), rows)
        };
        assert_eq!(
            read().await,
            (3, vec![(2, vec![tcp.clone()]), (3, vec![quic.clone()])])
        );
        assert_eq!(
            grants
                .update_listeners(&ga, &[tcp.clone(), quic.clone()])
                .unwrap(),
            4
        );
        assert_eq!(
            read().await,
            (
                4,
                vec![
                    (2, vec![tcp.clone(), quic.clone()]),
                    (3, vec![quic.clone()])
                ]
            )
        );
        assert_eq!(
            grants
                .update_listeners(&ga, &[tcp.clone(), quic.clone()])
                .unwrap(),
            4
        );
        assert_eq!(
            grants
                .update_listeners(&ga, &[vec![0x06, 0, 0]])
                .unwrap_err()
                .kind,
            capnp::ErrorKind::Failed
        );
        assert_eq!(read().await.0, 4);
        m.observe(&observer, Change::Link(a.interface.index));
        let error = grants
            .update_listeners(&ga, &[vec![0x06, 0, 0]])
            .unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        assert_eq!(read().await, (5, vec![(3, vec![quic.clone()])]));
        assert_eq!(grants.update_listeners(&gb, &[]).unwrap(), 6);
        assert_eq!(read().await, (6, vec![(3, vec![])]));
        epochs.send_modify(|epoch| epoch.seq += 1);
        let error = grants
            .update_listeners(&gb, &[vec![0x06, 0, 0]])
            .unwrap_err();
        assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
        active_a.await.unwrap();
        active_b.await.unwrap();
        ta.shutdown().await;
        assert!(tb.port().check().is_err());
        tb.shutdown().await;
        m.shutdown().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn host_listener_events_refresh_metadata_without_replacing_generations() {
    use authority::discovery_capnp::Transport;
    use authority::discovery_types::encode_listen_suffix;
    use libp2p::Multiaddr;
    use membrane::{call_failure_code, CallFailureCode};
    use rpc::topic::{
        datagram::{DatagramLimits, DatagramTopic, InterfaceView},
        TopicLimits,
    };
    use rpc::NetworkState;
    struct Sink;
    impl authority::discovery_capnp::candidate_sink::Server for Sink {}

    fn sorted(mut suffixes: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        suffixes.sort();
        suffixes
    }

    async fn read_rows(view: &Rc<InterfaceView>) -> capnp::Result<(u64, Vec<(u64, Vec<Vec<u8>>)>)> {
        let reply = view.client().watch_request().send().promise.await?;
        let snapshot = reply.get()?;
        let mut rows = Vec::new();
        for row in snapshot.get_interfaces()? {
            rows.push((row.get_generation(), row.validated_listen_suffixes()?));
        }
        Ok((snapshot.get_revision(), rows))
    }

    async fn wait_rows(
        view: &Rc<InterfaceView>,
        expected: &[(u64, Vec<Vec<u8>>)],
    ) -> capnp::Result<u64> {
        loop {
            let (revision, rows) = read_rows(view).await?;
            if rows == expected {
                return Ok(revision);
            }
            tokio::task::yield_now().await;
        }
    }

    check(async {
        let state = NetworkState::new();
        let addr = |value: &str| value.parse::<Multiaddr>().unwrap().to_vec();
        let tcp2025 = addr("/ip4/0.0.0.0/tcp/2025");
        let tcp2027 = addr("/ip4/192.0.2.1/tcp/2027");
        let tcp2028 = addr("/ip4/0.0.0.0/tcp/2028");
        let quic2026 = addr("/ip4/0.0.0.0/udp/2026/quic-v1");
        let quic2031 = addr("/ip4/0.0.0.0/udp/2031/quic-v1");
        for listener in [&tcp2025, &quic2026, &tcp2027] {
            assert!(state.add_listen_addr(listener.clone()).await);
        }
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let view = InterfaceView::new(epoch.clone(), 2.try_into().unwrap());
        let mut m = manager(epoch.clone());
        let observer = m.subscribed();
        let grants = m.grants();
        let a = row(7, 1);
        let b = row(8, 2);
        assert_eq!(apply(&mut m, &observer, &[a, b]), Reconciled::Current);
        let ga = current(&m, a);
        let gb = current(&m, b);
        let topic = || {
            DatagramTopic::new(
                "test",
                "239.1.2.3:44000".parse().unwrap(),
                epoch.clone(),
                DatagramLimits {
                    ingress: TopicLimits {
                        payload_bytes: 1,
                        publications_per_second: 1,
                        registrations: 1,
                        queue_messages: 1,
                        queue_bytes: 7,
                    },
                    egress_per_second: 1,
                    egress_messages: 1,
                    egress_bytes: 1,
                },
            )
            .unwrap()
        };
        let spawn = |generation: Arc<Generation>, topic: DatagramTopic, state: NetworkState| {
            let grants = grants.clone();
            let view = view.clone();
            tokio::task::spawn_local(async move {
                let result = grants
                    .serve_host(generation, view, &topic, Rc::new(Sink), &state)
                    .await;
                (topic, result)
            })
        };
        let serve_a = spawn(ga.clone(), topic(), state.clone());
        let serve_b = spawn(gb.clone(), topic(), state.clone());
        let expected_a = sorted(vec![
            encode_listen_suffix(Transport::Tcp, 2025).unwrap(),
            encode_listen_suffix(Transport::Tcp, 2027).unwrap(),
            encode_listen_suffix(Transport::QuicV1, 2026).unwrap(),
        ]);
        let expected_b = sorted(vec![
            encode_listen_suffix(Transport::Tcp, 2025).unwrap(),
            encode_listen_suffix(Transport::QuicV1, 2026).unwrap(),
        ]);
        let initial = wait_rows(&view, &[(2, expected_a.clone()), (3, expected_b.clone())])
            .await
            .unwrap();

        assert!(state.add_listen_addr(tcp2028.clone()).await);
        let expected_a = sorted(
            [
                expected_a,
                vec![encode_listen_suffix(Transport::Tcp, 2028).unwrap()],
            ]
            .concat(),
        );
        let expected_b = sorted(
            [
                expected_b,
                vec![encode_listen_suffix(Transport::Tcp, 2028).unwrap()],
            ]
            .concat(),
        );
        let added = wait_rows(&view, &[(2, expected_a.clone()), (3, expected_b.clone())])
            .await
            .unwrap();
        assert!(added > initial);

        assert!(state.remove_listen_addr(&tcp2025).await);
        let expected_a = sorted(vec![
            encode_listen_suffix(Transport::Tcp, 2027).unwrap(),
            encode_listen_suffix(Transport::Tcp, 2028).unwrap(),
            encode_listen_suffix(Transport::QuicV1, 2026).unwrap(),
        ]);
        let expected_b = sorted(vec![
            encode_listen_suffix(Transport::Tcp, 2028).unwrap(),
            encode_listen_suffix(Transport::QuicV1, 2026).unwrap(),
        ]);
        let removed = wait_rows(&view, &[(2, expected_a.clone()), (3, expected_b.clone())])
            .await
            .unwrap();
        assert!(removed > added);

        m.observe(&observer, Change::Link(a.interface.index));
        let (retired_topic, result) = tokio::time::timeout(Duration::from_secs(1), serve_a)
            .await
            .unwrap()
            .unwrap();
        result.unwrap();
        retired_topic.shutdown().await;
        joined(&mut m, a).await;
        assert_eq!(apply(&mut m, &observer, &[a, b]), Reconciled::Current);
        let ga2 = current(&m, a);
        assert!(!Arc::ptr_eq(&ga, &ga2));
        let serve_a2 = spawn(ga2.clone(), topic(), state.clone());
        let (replacement_revision, replacement_id) = loop {
            let (revision, rows) = read_rows(&view).await.unwrap();
            let new_row = rows.iter().find(|(generation, _)| *generation != 3);
            let stable = rows
                .iter()
                .any(|(generation, suffixes)| *generation == 3 && suffixes == &expected_b);
            if let Some((generation, suffixes)) = new_row {
                if stable && suffixes == &expected_a {
                    break (revision, *generation);
                }
            }
            tokio::task::yield_now().await;
        };
        assert_ne!(replacement_id, 2);
        let error = grants
            .update_listeners(&ga, &[vec![0x06, 0, 0]])
            .unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );
        assert_eq!(
            read_rows(&view).await.unwrap(),
            (
                replacement_revision,
                vec![
                    (3, expected_b.clone()),
                    (replacement_id, expected_a.clone())
                ]
            )
        );

        assert!(state.add_listen_addr(quic2031.clone()).await);
        let expected_a = sorted(
            [
                expected_a,
                vec![encode_listen_suffix(Transport::QuicV1, 2031).unwrap()],
            ]
            .concat(),
        );
        let expected_b = sorted(
            [
                expected_b,
                vec![encode_listen_suffix(Transport::QuicV1, 2031).unwrap()],
            ]
            .concat(),
        );
        let refreshed = wait_rows(
            &view,
            &[(3, expected_b.clone()), (replacement_id, expected_a)],
        )
        .await
        .unwrap();
        assert!(refreshed > replacement_revision);
        let error = grants
            .update_listeners(&ga, &[vec![0x06, 0, 0]])
            .unwrap_err();
        assert_eq!(
            call_failure_code(&error),
            Some(CallFailureCode::TargetRevoked)
        );

        epochs.send_modify(|epoch| epoch.seq += 1);
        let (topic_b, result_b) = tokio::time::timeout(Duration::from_secs(1), serve_b)
            .await
            .unwrap()
            .unwrap();
        result_b.unwrap();
        topic_b.shutdown().await;
        let (topic_a2, result_a2) = tokio::time::timeout(Duration::from_secs(1), serve_a2)
            .await
            .unwrap()
            .unwrap();
        result_a2.unwrap();
        topic_a2.shutdown().await;
        m.shutdown().await.unwrap();
    })
    .await;
}
