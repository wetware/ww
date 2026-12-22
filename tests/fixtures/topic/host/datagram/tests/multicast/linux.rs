//! Run only under the private namespace driver in multicast_linux.py.
use super::*;
use tokio::net::UdpSocket;

// Independent witness for unrelated traffic, outside the Topic.
fn join(interface: &Interface, group: SocketAddrV4) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None)?;
    socket.set_nonblocking(true)?;
    socket.set_multicast_all_v4(false)?;
    socket.bind(&group.into())?;
    socket.join_multicast_v4(group.ip(), &interface.local)?;
    UdpSocket::from_std(socket.into())
}

impl Link {
    async fn admitted(&self, n: u64) -> multicast::ReceiveCounts {
        let Owner::Multicast(link) = &self.host.topic else {
            unreachable!()
        };
        let mut counts = link.counts();
        let seen = *counts.wait_for(|c| c.admitted >= n).await.unwrap();
        assert_eq!(seen.admitted, n);
        seen
    }
}

const ENDPOINT: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(228, 8, 8, 8), 8822);
const A: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const B: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);
const REPLACEMENT: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 3);

async fn step(label: &'static str) {
    println!("STEP {label}");
    tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim(), label);
    })
    .await
    .unwrap();
}

async fn stale(topic: &Topic, sink: &candidate_sink::Client) {
    expect_failure(
        publish(topic, b"stale").await,
        CallFailureCode::TargetRevoked,
    );
    expect_failure(
        submit(sink, &peer(1).to_bytes(), *SOURCE.ip(), PORT).await,
        CallFailureCode::TargetRevoked,
    );
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires multicast_linux.py and isolated veth links"]
async fn overlap() {
    assert_eq!(std::env::var("WW_TOPIC_VETH").as_deref(), Ok("isolated"));
    check(async |executor| {
        let recorder = recorder();
        let (epochs, receiver) = tokio::sync::watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let open = |name: &str, ip| Link::open(name, ip, ENDPOINT, epoch.clone(), recorder.clone());
        let a = open("patha", A)?;
        let b = open("pathb", B)?;
        let original = a.host.scope.interface.clone();
        let index = original.index;
        assert_ne!(index, b.host.scope.interface.index);
        let (sink, owner) = a.host.sink();
        let spare = a.host.sink().0;
        let slow = Listener::start(&executor, &a.host, None).await?;
        let fast = Listener::start(&executor, &a.host, Some(sink)).await?;
        let (sink_b, _) = b.host.sink();
        let other = Listener::start(&executor, &b.host, Some(sink_b.clone())).await?;

        // Independent same-port membership for unrelated traffic on A.
        let unrelated = SocketAddrV4::new(Ipv4Addr::new(239, 1, 2, 4), ENDPOINT.port());
        let witnesses = [
            (join(&original, unrelated).unwrap(), "unrelated"),
            (
                join(
                    &original,
                    SocketAddrV4::new(*ENDPOINT.ip(), ENDPOINT.port() + 1),
                )
                .unwrap(),
                "wrong port",
            ),
            (
                UdpSocket::bind((A, ENDPOINT.port())).await.unwrap(),
                "unicast",
            ),
        ];
        step("initial").await;
        for (socket, expected) in witnesses {
            let mut bytes = [0; 32];
            let (len, from) = socket.recv_from(&mut bytes).await.unwrap();
            assert_eq!(&bytes[..len], expected.as_bytes());
            assert_eq!(from, SOURCE.into());
        }
        println!(
            "PASS independent listeners received other group, other port and same-port unicast"
        );
        slow.receive(1, SOURCE).await;
        fast.receive(1, SOURCE).await;
        other.receive(20, SOURCE).await;
        let counts = a.admitted(1).await;
        assert_eq!(counts.truncated, 1);
        println!("PASS rejected a truncated datagram");
        fast.report(true).await;
        other.report(true).await;
        {
            let records = recorder.records.borrow();
            assert_eq!(records.len(), 2);
            assert!(Rc::ptr_eq(&records[0].interface, &original));
            assert!(Rc::ptr_eq(&records[1].interface, &b.host.scope.interface));
            assert!(records
                .iter()
                .all(|r| r.peer == peer(1) && r.address == SocketAddrV4::new(*SOURCE.ip(), PORT)));
        }
        println!("PASS source metadata and independent nominations on A and B");
        owner.revoked.set(true);
        for (seq, label) in [(2, "two"), (3, "three"), (4, "four")] {
            step(label).await;
            fast.receive(seq, SOURCE).await;
            fast.report(false).await;
        }
        assert_eq!(slow.probe.control.entered.borrow().len(), 1);
        slow.release();
        slow.receive(3, SOURCE).await;
        slow.release();
        slow.receive(4, SOURCE).await;
        slow.probe.command(Command::Cancel).await;
        slow.probe.command(Command::Cancel).await;
        slow.release();
        step("five").await;
        fast.receive(5, SOURCE).await;
        assert_eq!(slow.probe.control.entered.borrow().len(), 3);
        println!("PASS slow=[1,3,4] fast=[1,2,3,4,5] sink revoked and slow cancelled");
        slow.probe.exit().await?;
        a.retire().await;
        fast.release();
        fast.probe.command(Command::CheckFailed).await;
        fast.probe.exit().await?;

        step("replace").await;
        let replacement = open("patha", REPLACEMENT)?;
        assert_eq!(replacement.host.scope.interface.index, index);
        let old_sink = replacement.host.sink().0;
        let held = Listener::start(&executor, &replacement.host, None).await?;
        stale(&fast.topic, &spare).await;
        step("replaced").await;
        let alternate = SocketAddrV4::new(*SOURCE.ip(), SOURCE.port() + 1);
        held.receive(6, alternate).await;
        step("delete").await;
        replacement.retire().await;
        held.release();
        held.probe.command(Command::CheckFailed).await;
        held.probe.exit().await?;
        stale(&held.topic, &old_sink).await;
        publish(&other.topic, b"survivor").await?;
        step("reuse").await;
        let fresh = open("patha", REPLACEMENT)?;
        assert_eq!(fresh.host.scope.interface.index, index);
        let current = Listener::start(&executor, &fresh.host, Some(fresh.host.sink().0)).await?;
        stale(&held.topic, &old_sink).await;
        stale(&fast.topic, &spare).await;
        step("fresh").await;
        current.receive(7, SOURCE).await;
        current.report(true).await;
        assert!(Rc::ptr_eq(
            &recorder.records.borrow()[2].interface,
            &fresh.host.scope.interface
        ));
        println!("PASS replacement and reuse index={index} records=3");
        step("epoch").await;
        current.receive(8, SOURCE).await;
        other.receive(21, SOURCE).await;
        // Wait for both additional admissions with the callbacks still blocked.
        step("queued").await;
        fresh.admitted(3).await;
        b.admitted(3).await;
        epochs.send_modify(|e| e.seq += 1);
        expect_failure(
            submit(&sink_b, &peer(1).to_bytes(), *SOURCE.ip(), PORT).await,
            CallFailureCode::StaleEpoch,
        );
        expect_failure(
            publish(&current.topic, b"late").await,
            CallFailureCode::StaleEpoch,
        );
        fresh.epoch_end().await;
        b.epoch_end().await;
        for listener in [current, other] {
            listener.release();
            listener.probe.command(Command::CheckFailed).await;
            listener.probe.exit().await?;
            // Control reports 0/1 for sink outcomes. All other entries
            // describe deliveries, including the callback held at retirement.
            let trace = listener.probe.control.entered.borrow();
            assert_eq!(trace.iter().filter(|&&value| value > 1).count(), 2);
        }
        println!("PASS epoch retired two blocked callbacks and two queued messages");
        assert_eq!(recorder.attempts.get(), (0, 3));
        step("closed").await;
        Ok(())
    })
    .await;
}
