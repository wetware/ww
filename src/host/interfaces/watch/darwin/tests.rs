use super::*;
use nix::sys::socket::{setsockopt, sockopt::RcvBuf};

fn collect(source: &mut Source, counts: &mut [usize; 5]) {
    let mut received = 0;
    let mut emit = |change| match change {
        Change::Link(_) => counts[1] += 1,
        Change::Address(_) => counts[2] += 1,
        Change::Rescan => counts[3] += 1,
        Change::Lost => counts[4] += 1,
        Change::Failed => unreachable!(),
    };
    loop {
        match source.read(&mut emit) {
            Ok(()) => received += 1,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.raw_os_error() == Some(libc::ENOBUFS) => emit(Change::Lost),
            Err(e) => panic!("{e}"),
        }
    }
    source.audit(&mut emit).unwrap();
    counts[0] += received;
}

#[tokio::test]
#[ignore = "requires ambient kernel events, observes for 130 seconds"]
async fn passive() {
    let mut live = Source::open().unwrap();
    let mut stalled = Source::open().unwrap();
    setsockopt(stalled.fd.get_ref(), RcvBuf, &1024).unwrap();
    let first = live.sequence.through;
    live.commit(snapshot(256).await.unwrap());
    let mut active = [0; 5];
    let mut delayed = [0; 5];
    let end = Instant::now() + Duration::from_secs(130);
    loop {
        tokio::select! {
            _ = sleep_until(end) => break,
            ready = live.fd.readable() => ready.unwrap().clear_ready(),
            _ = tokio::time::sleep(RECHECK) => {}
        }
        collect(&mut live, &mut active);
    }
    collect(&mut stalled, &mut delayed);
    tokio::time::sleep(RETRY).await;
    collect(&mut stalled, &mut delayed);
    collect(&mut live, &mut active);
    eprintln!("counter delta {}, [messages, link, address, rescan, lost] active {active:?}, stalled {delayed:?}", live.sequence.through.wrapping_sub(first));
    assert_eq!(active[4], 0);
    assert!(
        delayed[4] > 0,
        "no overflow observed, repeat during activity"
    );
}

// Native kern_event_msg followed by net_event_data and the IPv4 source.
fn record(id: u32, kind: u32, code: u32) -> [u8; 76] {
    let mut b = [0; 76];
    for (field, word) in b
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([76, 1, 1, kind, id, code, 1, 3])
    {
        field.copy_from_slice(&word.to_ne_bytes());
    }
    b[32..34].copy_from_slice(b"en");
    b[48..52].copy_from_slice(&[192, 0, 2, 1]);
    b
}

#[tokio::test(start_paused = true)]
async fn count_before_filtering_and_confirm_persistent_holes_after_drain() {
    let mut seq = Sequence {
        through: u32::MAX - 1,
        ..Sequence::default()
    };
    let names = BTreeMap::new();
    let mut changes = vec![];
    // Out-of-order multicast membership event across wraparound.
    event(&record(0, 2, 7), &mut seq, &names, &mut |c| changes.push(c)).unwrap();
    seq.audit(0, &mut |c| changes.push(c));
    assert!(matches!(changes.as_slice(), [Change::Rescan]));
    let mut noise = record(u32::MAX, 1, 1);
    noise[8..12].copy_from_slice(&2u32.to_ne_bytes());
    event(&noise, &mut seq, &names, &mut |_| panic!()).unwrap();
    seq.audit(0, &mut |_| panic!());
    assert_eq!(seq.through, 0);

    // Counter leads delivery. A later drain fills the hole.
    seq.audit(1, &mut |c| assert!(matches!(c, Change::Rescan)));
    tokio::time::advance(RETRY).await;
    event(&record(1, 2, 8), &mut seq, &names, &mut |_| panic!()).unwrap();
    seq.audit(1, &mut |_| panic!());
    // No later message is necessary to detect a missing tail.
    seq.audit(2, &mut |c| changes.push(c));
    tokio::time::advance(RETRY).await;
    seq.audit(2, &mut |c| changes.push(c));
    seq.audit(2, &mut |_| panic!());
    assert!(matches!(
        changes.as_slice(),
        [Change::Rescan, Change::Rescan, Change::Lost]
    ));
}

#[test]
fn bound_reordering_and_reject_malformed_records() {
    let mut seq = Sequence::default();
    for i in 200..264 {
        assert!(seq.accept(i, &mut |_| panic!()));
        assert!(!seq.accept(i, &mut |_| panic!()));
    }
    let mut lost = false;
    assert!(!seq.accept(264, &mut |c| lost = matches!(c, Change::Lost)));
    assert!(lost && seq.pending.is_empty());
    let mut b = record(265, 1, 3);
    b[..4].copy_from_slice(&48u32.to_ne_bytes());
    assert!(event(&b[..48], &mut seq, &BTreeMap::new(), &mut |_| panic!()).is_err());
}

#[tokio::test]
async fn stale_scan_identical_ipv4_replacement_and_detach_preserve_sibling() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let mut m = super::super::tests::manager();
            let observer = m.subscribed();
            let row = |n: u8| Assignment {
                interface: Interface {
                    index: NonZeroU32::new(n.into()).unwrap(),
                    local: Ipv4Addr::new(192, 0, 2, n),
                    prefix_len: 24,
                },
                eligible: true,
            };
            let rows = [row(1), row(2)];
            let a = rows[0].interface.index;
            let b = rows[1].interface.index;
            let names = BTreeMap::from([("en3".into(), a)]);
            let mut seq = Sequence::default();
            let idle = |g: Arc<Generation>| async move { g.cancelled().await };
            let scan = m.begin_scan(&observer).unwrap();
            event(&record(1, 1, 1), &mut seq, &names, &mut |c| {
                m.observe(&observer, c)
            })
            .unwrap();
            assert_eq!(m.reconcile(scan, &rows, idle), Reconciled::Stale);
            let scan = m.begin_scan(&observer).unwrap();
            assert_eq!(m.reconcile(scan, &rows, idle), Reconciled::Current);
            let sibling = m.slots[&b].generation.clone();
            for msg in [record(2, 1, 3), record(3, 2, 11)] {
                let old = m.slots[&a].generation.clone();
                event(&msg, &mut seq, &names, &mut |c| m.observe(&observer, c)).unwrap();
                assert!(!old.is_live());
                assert!(sibling.is_live());
                assert_eq!(m.next_exit().await.0, a);
                let scan = m.begin_scan(&observer).unwrap();
                assert_eq!(m.reconcile(scan, &rows, idle), Reconciled::Current);
                assert!(m.slots[&a].generation.is_live());
                assert!(Arc::ptr_eq(&sibling, &m.slots[&b].generation));
            }
            m.shutdown().await.unwrap();
            assert!(!sibling.is_live());
        })
        .await;
}
