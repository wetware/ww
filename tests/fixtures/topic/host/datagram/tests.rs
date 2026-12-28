#[cfg(any(target_os = "linux", target_os = "macos"))]
mod disconnected_lan;
mod discovery_cell;
mod interfaces;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod multicast;
mod survey;
mod survey_v1;

use super::*;
use crate::{
    check, check_exit,
    controls::Control,
    executor,
    production::{launch, Probe},
};
use authority::{discovery_capnp::Transport, Epoch};
use capnp::capability::FromClientHook;
use enforcement::{call_failure_code, CallFailureCode};
use topic_probe::lifecycle_capnp::{control, Command};

const SOURCE: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 22), 49001);
const PORT: u16 = 43144;

fn peer(byte: u8) -> PeerId {
    let mut bytes = [byte; 34];
    bytes[..2].copy_from_slice(&[0x12, 32]);
    PeerId::from_bytes(&bytes).unwrap()
}

fn recorder() -> Rc<Recorder> {
    Rc::new(Recorder {
        local_peer: peer(0),
        second: Cell::new(0),
        attempts: Cell::default(),
        records: RefCell::default(),
        record_limit: RECORDS,
        attempts_per_second: ATTEMPTS_PER_SECOND,
        accepted_times: RefCell::default(),
        notify: tokio::sync::Notify::new(),
    })
}

fn data(seq: u8) -> Vec<u8> {
    [&[seq][..], &PORT.to_be_bytes(), &peer(1).to_bytes()].concat()
}

impl Host {
    fn packet<'a>(&'a self, data: &'a [u8]) -> Packet<'a> {
        Packet {
            generation: &self.scope.interface,
            ingress: Some(7),
            destination: Some(GROUP),
            source: Some(SOURCE),
            truncated: false,
            data,
        }
    }

    async fn send(&self, seq: u8) -> capnp::Result<()> {
        self.observe(self.packet(&data(seq))).await
    }
}

struct Listener {
    probe: Probe,
    topic: Topic,
    revoker: Rc<Revoker>,
}

impl Listener {
    async fn start(
        executor: &executor::Client,
        host: &Host,
        sink: Option<candidate_sink::Client>,
    ) -> capnp::Result<Self> {
        let (topic, revoker) = host.grant();
        let (control, commands) = Control::new(true);
        let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
        let mut extras = vec![("topic", topic.clone().client), ("control", driver.client)];
        if let Some(sink) = sink {
            extras.push(("sink", sink.client));
        }
        let process = launch(executor, &host.scope.epoch, "datagram", extras).await?;
        let probe = Probe {
            process,
            control,
            commands,
        };
        probe.ready().await;
        Ok(Self {
            probe,
            topic,
            revoker,
        })
    }

    async fn entered(&self, value: u64) {
        let control = &self.probe.control;
        tokio::select! {
            _ = control.started.notified() => assert_eq!(control.entered.borrow().last(), Some(&value)),
            _ = self.probe.process.wait_request().send().promise => panic!("Cell exited before {value}"),
        }
    }

    async fn receive(&self, seq: u8, source: SocketAddrV4) {
        let [a, b, c, d] = source.ip().octets();
        let [hi, lo] = source.port().to_be_bytes();
        self.entered(u64::from_be_bytes([0, a, b, c, d, hi, lo, seq]))
            .await;
    }

    async fn report(&self, accepted: bool) {
        self.release();
        self.entered(u64::from(accepted)).await;
        self.release();
    }

    fn release(&self) {
        self.probe.control.release.notify_one();
    }
}

async fn publish(topic: &Topic, data: &[u8]) -> capnp::Result<()> {
    let mut call = topic
        .clone()
        .cast_to::<publisher::Client>()
        .publish_request();
    call.get().set_msg(data);
    call.send().promise.await?;
    Ok(())
}

async fn submit(
    sink: &candidate_sink::Client,
    peer: &[u8],
    ip: Ipv4Addr,
    port: u16,
) -> capnp::Result<()> {
    submit_with(sink, peer, ip, port, None).await
}

async fn submit_with(
    sink: &candidate_sink::Client,
    peer: &[u8],
    ip: Ipv4Addr,
    port: u16,
    transport: Option<Transport>,
) -> capnp::Result<()> {
    submit_candidates(
        sink,
        peer,
        &[(ip, port, transport.unwrap_or(Transport::Tcp))],
    )
    .await
}

async fn submit_candidates(
    sink: &candidate_sink::Client,
    peer: &[u8],
    candidates: &[(Ipv4Addr, u16, Transport)],
) -> capnp::Result<()> {
    let mut request = sink.submit_request();
    {
        let mut proposal = request.get();
        proposal.set_peer_id(peer);
        let mut list = proposal.init_candidates(candidates.len() as u32);
        for (index, (ip, port, transport)) in candidates.iter().enumerate() {
            let mut candidate = list.reborrow().get(index as u32);
            candidate.set_transport(*transport);
            let mut dest = candidate.init_destination();
            dest.set_ipv4((*ip).into());
            dest.set_port(*port);
        }
    }
    request.send().promise.await?;
    Ok(())
}

fn expect_failure(result: capnp::Result<()>, code: CallFailureCode) {
    assert_eq!(call_failure_code(&result.unwrap_err()), Some(code));
}

#[tokio::test(flavor = "current_thread")]
async fn independent_grants_and_source_metadata() {
    check(async |executor| {
        let recorder = recorder();
        let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder.clone())?;
        let (sink, owner) = host.sink();
        // An operator may grant nomination without multicast access.
        let process = launch(
            &executor,
            &host.scope.epoch,
            "datagram",
            [("sink", sink.clone().client)],
        )
        .await?;
        check_exit("sink only", &process).await?;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 1);
            assert_eq!(
                records[0].address,
                "192.0.2.77:43145".parse::<SocketAddrV4>().unwrap()
            );
            assert_eq!(records[0].peer, peer(2));
        }
        assert!(host.scope.port.try_recv()?.is_none());

        let passive = Listener::start(&executor, &host, None).await?;
        let active = Listener::start(&executor, &host, Some(sink.clone())).await?;
        for _ in 0..2 {
            let (destination, bytes) = host.scope.port.try_recv()?.unwrap();
            assert_eq!(destination, GROUP);
            assert_eq!(&*bytes, b"test");
        }
        assert!(host.scope.port.try_recv()?.is_none());
        host.send(1).await?;
        passive.receive(1, SOURCE).await;
        active.receive(1, SOURCE).await;
        passive.release();
        active.report(true).await;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 2);
            let record = &records[1];
            assert_eq!(record.address, SocketAddrV4::new(*SOURCE.ip(), PORT));
            assert_ne!(record.address.port(), SOURCE.port());
            assert_eq!(record.peer, peer(1));
            assert!(Rc::ptr_eq(&record.interface, &host.scope.interface));
        }

        // Revoking the sink during a callback leaves the Topic usable.
        let other = SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 23), 49113);
        host.observe(Packet {
            source: Some(other),
            ..host.packet(&data(2))
        })
        .await?;
        passive.receive(2, other).await;
        active.receive(2, other).await;
        owner.revoked.set(true);
        expect_failure(
            submit(&sink, &peer(1).to_bytes(), *SOURCE.ip(), PORT).await,
            CallFailureCode::TargetRevoked,
        );
        active.report(false).await;
        passive.release();
        host.send(3).await?;
        passive.receive(3, SOURCE).await;
        passive.release();
        active.receive(3, SOURCE).await;
        active.report(false).await;
        assert_eq!(recorder.records.borrow().len(), 2);
        passive.probe.exit().await?;
        active.probe.exit().await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn bounded_fanout_and_independent_revocation() {
    check(async |executor| {
        let recorder = recorder();
        let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder.clone())?;
        let (sink, _) = host.sink();
        let slow = Listener::start(&executor, &host, None).await?;
        let fast = Listener::start(&executor, &host, Some(sink.clone())).await?;
        let mut extra = host
            .grant()
            .0
            .cast_to::<subscriber::Client<datagram::Owned>>()
            .subscribe_request();
        extra
            .get()
            .set_consumer(capnp_rpc::new_future_client(std::future::pending()));
        let err = extra
            .send()
            .promise
            .await
            .err()
            .expect("third registration admitted");
        assert_eq!(err.kind, capnp::ErrorKind::Overloaded);
        assert_eq!(
            publish(&fast.topic, b"full").await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );

        // Reserve one record for an independent nomination after revocation.
        for seq in 0..=3 {
            let mut bytes = data(seq);
            if seq < 2 {
                bytes[1..3].copy_from_slice(&22u16.to_be_bytes());
            }
            host.observe(host.packet(&bytes)).await?;
            if seq == 0 {
                slow.receive(0, SOURCE).await;
            }
            fast.receive(seq, SOURCE).await;
            fast.report(seq >= 2).await;
        }
        assert_eq!(slow.probe.control.entered.borrow().len(), 1);
        slow.release();
        slow.receive(2, SOURCE).await;
        slow.release();
        slow.receive(3, SOURCE).await;
        slow.release();
        fast.revoker.revoke();
        fast.probe.command(Command::CheckFailed).await;
        expect_failure(
            publish(&fast.topic, b"x").await,
            CallFailureCode::TargetRevoked,
        );
        submit(&sink, &peer(2).to_bytes(), *SOURCE.ip(), PORT).await?;
        assert_eq!(recorder.records.borrow().len(), RECORDS);
        host.send(4).await?;
        slow.receive(4, SOURCE).await;
        slow.release();
        slow.probe.command(Command::Cancel).await;
        slow.probe.command(Command::Cancel).await;
        fast.probe.exit().await?;
        slow.probe.exit().await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn sink_grant_selects_the_generation_independently_of_reception() {
    check(async |executor| {
        let recorder = recorder();
        let epoch = EpochGuard::fixed(Epoch::zero());
        let ingress = Host::new(epoch.clone(), recorder.clone())?;
        let destination = Host::new(epoch, recorder.clone())?;
        // Deliberately cross the grants on overlapping links. The operator
        // selects the nomination scope when delegating the sink.
        let listener = Listener::start(&executor, &ingress, Some(destination.sink().0)).await?;
        ingress.send(1).await?;
        listener.receive(1, SOURCE).await;
        listener.report(true).await;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 1);
            assert!(Rc::ptr_eq(
                &records[0].interface,
                &destination.scope.interface
            ));
            assert!(!Rc::ptr_eq(&records[0].interface, &ingress.scope.interface));
        }

        // Retire only the sink's generation during the next callback.
        // The live Topic cannot supply a fallback destination.
        ingress.send(2).await?;
        listener.receive(2, SOURCE).await;
        destination.retire().await;
        listener.report(false).await;
        ingress.send(3).await?;
        listener.receive(3, SOURCE).await;
        listener.report(false).await;
        assert_eq!(recorder.attempts.get(), (0, 1));
        assert_eq!(recorder.records.borrow().len(), 1);
        listener.probe.exit().await?;
        ingress.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn same_name_generation_reuse_and_epoch_retirement() {
    check(async |executor| {
        let recorder = recorder();
        let (epochs, receiver) = tokio::sync::watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let old = Host::new(epoch.clone(), recorder.clone())?;
        let new = Host::new(epoch, recorder.clone())?;
        let (before, _) = old.sink();
        let (after, _) = new.sink();
        let a = Listener::start(&executor, &old, Some(before.clone())).await?;
        let b = Listener::start(&executor, &new, Some(after.clone())).await?;
        for host in [&old, &new] {
            assert!(host.scope.port.try_recv()?.is_some());
            assert!(host.scope.port.try_recv()?.is_none());
        }
        let old_interface = old.scope.interface.clone();
        let peer = peer(1).to_bytes();
        let ip = *SOURCE.ip();
        // Identical nominations on overlapping links stay in the sink's scope.
        submit(&before, &peer, ip, PORT).await?;
        submit(&after, &peer, ip, PORT).await?;
        {
            let records = recorder.records.borrow();
            assert!(Rc::ptr_eq(&records[0].interface, &old_interface));
            assert!(Rc::ptr_eq(&records[1].interface, &new.scope.interface));
        }
        old.send(1).await?;
        a.receive(1, SOURCE).await;
        old.send(2).await?;
        old.retire().await;
        expect_failure(
            submit(&before, &peer, ip, PORT).await,
            CallFailureCode::TargetRevoked,
        );
        expect_failure(
            publish(&a.topic, b"x").await,
            CallFailureCode::TargetRevoked,
        );
        assert!(new
            .observe(Packet {
                generation: &old_interface,
                ..new.packet(&data(3))
            })
            .await
            .is_err());
        a.release();
        a.probe.command(Command::CheckFailed).await;
        a.probe.exit().await?;
        assert_eq!(recorder.records.borrow().len(), 2);

        new.send(4).await?;
        b.receive(4, SOURCE).await;
        b.report(true).await;
        assert_eq!(recorder.records.borrow().len(), 3);
        new.send(5).await?;
        b.receive(5, SOURCE).await;
        new.send(6).await?;
        epochs.send_modify(|current| current.seq += 1);
        expect_failure(
            submit(&after, &peer, ip, PORT).await,
            CallFailureCode::StaleEpoch,
        );
        expect_failure(publish(&b.topic, b"x").await, CallFailureCode::StaleEpoch);
        expect_failure(new.send(7).await, CallFailureCode::StaleEpoch);
        b.release();
        b.probe.command(Command::CheckFailed).await;
        b.probe.exit().await?;
        new.retire().await;
        // A late submission must fail before charging the recorder.
        assert_eq!(recorder.attempts.get(), (0, 3));
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn address_eligibility_and_aggregate_limits() {
    check(async |executor| {
        let recorder = recorder();
        let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder.clone())?;
        let (left, _) = host.sink();
        let (right, _) = host.sink();
        let listener = Listener::start(&executor, &host, Some(left.clone())).await?;
        let bytes = data(99);
        let packet = || host.packet(&bytes);
        for bad in [
            Packet {
                ingress: None,
                ..packet()
            },
            Packet {
                ingress: Some(8),
                ..packet()
            },
            Packet {
                destination: None,
                ..packet()
            },
            Packet {
                destination: Some(SOURCE),
                ..packet()
            },
            Packet {
                destination: Some(SocketAddrV4::new(*GROUP.ip(), GROUP.port() + 1)),
                ..packet()
            },
            Packet {
                destination: Some(SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 4), GROUP.port())),
                ..packet()
            },
            Packet {
                source: None,
                ..packet()
            },
            Packet {
                source: Some(SocketAddrV4::new(*SOURCE.ip(), 0)),
                ..packet()
            },
            Packet {
                truncated: true,
                ..packet()
            },
            Packet {
                data: &[0; MAX_DATA + 1],
                ..packet()
            },
        ] {
            assert!(host.observe(bad).await.is_err());
        }
        let peer_id = peer(1).to_bytes();
        let ip = *SOURCE.ip();
        for bad in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::new(192, 0, 2, 0),
            Ipv4Addr::new(192, 0, 2, 255),
            host.scope.interface.local,
            *GROUP.ip(),
            Ipv4Addr::new(192, 0, 3, 10),
        ] {
            assert!(host
                .observe(Packet {
                    source: Some(SocketAddrV4::new(bad, SOURCE.port())),
                    ..packet()
                })
                .await
                .is_err());
            assert_eq!(
                submit(&left, &peer_id, bad, PORT).await.unwrap_err().kind,
                capnp::ErrorKind::Failed
            );
        }
        // Six invalid proposals exhaust the shared attempt window.
        assert_eq!(
            submit(&right, &peer_id, ip, PORT).await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        recorder.second.set(1);
        for bad in [vec![], vec![1; 65], vec![0xff; 32], peer(0).to_bytes()] {
            assert_eq!(
                submit(&right, &bad, ip, PORT).await.unwrap_err().kind,
                capnp::ErrorKind::Failed
            );
        }
        for port in [0, 22] {
            assert_eq!(
                submit(&left, &peer_id, ip, port).await.unwrap_err().kind,
                capnp::ErrorKind::Failed
            );
        }
        assert!(recorder.records.borrow().is_empty());
        recorder.second.set(2);
        // IPv6, including a mapped IPv4 address, cannot select an IPv4 route.
        for (bytes, expected) in [
            (&[0; 15][..], capnp::ErrorKind::Failed),
            (
                &ip.to_ipv6_mapped().octets(),
                capnp::ErrorKind::Unimplemented,
            ),
        ] {
            let mut request = left.submit_request();
            {
                let mut params = request.get();
                params.set_peer_id(&peer_id);
                let mut list = params.init_candidates(1);
                let mut candidate = list.reborrow().get(0);
                candidate.set_transport(Transport::Tcp);
                let mut dest = candidate.init_destination();
                dest.set_ipv6(bytes);
                dest.set_port(PORT);
            }
            assert_eq!(
                request
                    .send()
                    .promise
                    .await
                    .err()
                    .expect("IPv6 rejected")
                    .kind,
                expected
            );
        }
        assert!(recorder.records.borrow().is_empty());
        recorder.second.set(3);
        assert!(publish(&listener.topic, &[0; MAX_DATA + 1]).await.is_err());
        publish(&listener.topic, &[0; MAX_DATA]).await?;
        // Repeated nominations need no corresponding receive events. They
        // compete for a separate, fixed recording capacity across grants.
        for sink in [&left, &right, &left] {
            submit(sink, &peer_id, ip, PORT).await?;
        }
        assert_eq!(
            submit(&right, &peer_id, ip, PORT).await.unwrap_err().kind,
            capnp::ErrorKind::Overloaded
        );
        host.send(1).await?;
        listener.receive(1, SOURCE).await;
        listener.report(false).await;
        assert_eq!(recorder.records.borrow().len(), RECORDS);
        listener.probe.exit().await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn fanout_shares_recording_capacity() {
    check(async |executor| {
        let recorder = recorder();
        let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder.clone())?;
        let a = Listener::start(&executor, &host, Some(host.sink().0)).await?;
        let b = Listener::start(&executor, &host, Some(host.sink().0)).await?;
        for seq in 1..=2 {
            host.send(seq).await?;
            a.receive(seq, SOURCE).await;
            b.receive(seq, SOURCE).await;
            a.report(true).await;
            b.report(seq == 1).await;
        }
        // Two nominations for the same packet are allowed. The fourth
        // nomination exceeds the aggregate cap even with independent grants.
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), RECORDS);
            assert!(records
                .iter()
                .all(|r| r.peer == peer(1) && r.address == SocketAddrV4::new(*SOURCE.ip(), PORT)));
        }
        a.probe.exit().await?;
        b.probe.exit().await?;
        host.retire().await;
        Ok(())
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn socket_task_cannot_extend_grants_after_owner_drop() {
    tokio::task::LocalSet::new()
        .run_until(async {
            // Model the socket task retaining its scope until the next poll.
            // No interface or privileged socket operations are needed here.
            let recorder = recorder();
            let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder.clone()).unwrap();
            let (sink, _) = host.sink();
            let (topic, _) = host.grant();
            let pending = host.scope.clone();
            let proposal = peer(1).to_bytes();
            submit(&sink, &proposal, *SOURCE.ip(), PORT).await.unwrap();
            drop(host);
            expect_failure(
                submit(&sink, &proposal, *SOURCE.ip(), PORT).await,
                CallFailureCode::TargetRevoked,
            );
            expect_failure(
                publish(&topic, b"late").await,
                CallFailureCode::TargetRevoked,
            );
            assert_eq!(recorder.attempts.get(), (0, 1));
            assert_eq!(recorder.records.borrow().len(), 1);
            expect_failure(pending.port.check(), CallFailureCode::TargetRevoked);
        })
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn candidate_submission_distinguishes_tcp_and_quic_v1() {
    check(async |executor| {
        let recorder = recorder();
        let host = Host::new(EpochGuard::fixed(Epoch::zero()), recorder.clone())?;
        let (sink, _) = host.sink();
        // The rebuilt guest component submits an explicit QUIC v1 candidate.
        let process = launch(
            &executor,
            &host.scope.epoch,
            "datagram",
            [("sink", sink.clone().client)],
        )
        .await?;
        check_exit("sink only", &process).await?;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].transport, Transport::QuicV1);
            assert_eq!(
                records[0].address,
                SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 77), 43145)
            );
            assert_eq!(records[0].peer, peer(2));
        }
        recorder.records.borrow_mut().clear();
        let peer = peer(3).to_bytes();
        let ip = *SOURCE.ip();
        // Both fixture ports accept both transports. An omitted transport is TCP.
        submit(&sink, &peer, ip, 43145).await?;
        submit_with(&sink, &peer, ip, 43144, Some(Transport::QuicV1)).await?;
        submit(&sink, &peer, ip, 43144).await?;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 3);
            assert_eq!(records[0].transport, Transport::Tcp);
            assert_eq!(records[0].address, SocketAddrV4::new(ip, 43145));
            assert_eq!(records[1].transport, Transport::QuicV1);
            assert_eq!(records[1].address, SocketAddrV4::new(ip, 43144));
            assert_eq!(records[2].transport, Transport::Tcp);
            assert_eq!(records[2].address, SocketAddrV4::new(ip, 43144));
        }
        assert_eq!(
            submit(&sink, &peer, ip, 22).await.unwrap_err().kind,
            capnp::ErrorKind::Failed
        );
        host.retire().await;
        Ok(())
    })
    .await;
}
