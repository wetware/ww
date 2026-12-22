//! Inject complete generation changes into a native, fixture-only view.
use super::*;
use crate::{interfaces_capnp::interfaces, process};
use std::collections::BTreeMap;
use tokio::sync::{watch, Notify};

const MAX_INTERFACES: usize = 2;

struct Entry {
    topic: Topic,
    revoke: Rc<Revoker>,
    sink: candidate_sink::Client,
    owner: Rc<Sink>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.revoke.revoke();
        self.owner.revoked.set(true);
    }
}

// One owner per supervised run. The server and parked calls do not own it.
// The channel stores only the latest revision, never a list of grant sets.
struct View {
    epoch: EpochGuard,
    entries: RefCell<BTreeMap<u64, Entry>>,
    revision: watch::Sender<u64>,
    waiting: Notify,
}

fn closed() -> Error {
    Error::disconnected("interface view closed".into())
}

impl View {
    fn new(epoch: EpochGuard) -> Rc<Self> {
        Rc::new(Self {
            epoch,
            entries: RefCell::default(),
            revision: watch::channel(1).0,
            waiting: Notify::new(),
        })
    }

    fn client(self: &Rc<Self>) -> interfaces::Client {
        capnp_rpc::new_client(Server(Rc::downgrade(self)))
    }

    // One synchronous mutation on the LocalSet. Revision doubles as a fresh
    // generation ID on addition. Never let a retired reference select a successor.
    fn change(&self, remove: Option<u64>, add: Option<&Host>) -> capnp::Result<u64> {
        self.epoch.check()?;
        let next = self.revision.borrow().checked_add(1).ok_or_else(closed)?;
        let mut entries = self.entries.borrow_mut();
        if let Some(id) = remove {
            drop(entries.remove(&id).ok_or_else(invalid)?);
        } else if add.is_none() {
            entries.clear();
        }
        if let Some(host) = add {
            if entries.len() >= MAX_INTERFACES {
                return Err(Error::overloaded("interface limit".into()));
            }
            let (topic, revoke) = host.grant();
            let (sink, owner) = host.sink();
            entries.insert(
                next,
                Entry {
                    topic,
                    revoke,
                    sink,
                    owner,
                },
            );
        }
        self.revision.send_replace(next);
        Ok(next)
    }

    // Loss of the observer withdraws all grants. A fresh, complete
    // observation can repopulate the same view with new identities.
    fn observer_failed(&self) -> capnp::Result<()> {
        self.change(None, None)?;
        Ok(())
    }
}

struct Server(Weak<View>);

impl interfaces::Server for Server {
    async fn watch(
        self: Rc<Self>,
        params: interfaces::WatchParams,
        mut results: interfaces::WatchResults,
    ) -> capnp::Result<()> {
        let after = params.get()?.get_after();
        let view = self.0.upgrade().ok_or_else(closed)?;
        view.epoch.check()?;
        // No await between capacity check, registration and comparison.
        // Dropping the RPC future drops the sole waiter, including on cancellation.
        if view.revision.receiver_count() != 0 {
            return Err(Error::overloaded("watch already pending".into()));
        }
        let mut changes = view.revision.subscribe();
        let current = *changes.borrow_and_update();
        if after > current {
            return Err(Error::failed("future revision".into()));
        }
        if after == current {
            let mut epochs = view.epoch.receiver.clone();
            let issued = view.epoch.issued_seq;
            view.waiting.notify_one();
            drop(view);
            tokio::select! {
                result = changes.changed() => result.map_err(|_| closed())?,
                Ok(_) = epochs.wait_for(|epoch| epoch.seq != issued) => {}
            }
        }
        let view = self.0.upgrade().ok_or_else(closed)?;
        view.epoch.check()?;
        let mut out = results.get();
        out.set_revision(*view.revision.borrow());
        let entries = view.entries.borrow();
        let mut list = out.init_interfaces(entries.len() as u32);
        for (i, (&generation, entry)) in entries.iter().enumerate() {
            let mut row = list.reborrow().get(i as u32);
            row.set_generation(generation);
            row.set_topic(entry.topic.clone());
            row.set_sink(entry.sink.clone());
        }
        Ok(())
    }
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
            let view = View::new(epoch.clone());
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
                    _ = view.waiting.notified() => {},
                    _ = &mut pending => panic!("current revision returned early"),
                }
                assert_eq!(
                    read(&view.client(), 0).await.err().unwrap().kind,
                    capnp::ErrorKind::Overloaded
                );
            }
            view.revision.closed().await;
            assert_eq!(view.change(None, Some(&host))?, 2);
            let old = read(&client, 1).await?;
            let (id, topic, sink) = &old.entries[0];
            let pending = read(&client, 2);
            tokio::pin!(pending);
            tokio::select! {
                _ = view.waiting.notified() => {},
                _ = &mut pending => panic!("no change yet"),
            }
            view.change(Some(*id), None)?;
            view.change(None, Some(&host))?;
            let latest = pending.await?;
            assert_eq!(latest.revision, 4);
            assert_eq!(latest.entries.len(), 1);
            assert_eq!(latest.entries[0].0, 4);
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;
            let (_, topic, sink) = &latest.entries[0];
            let (result, ()) = tokio::join!(read(&client, 4), async {
                view.waiting.notified().await;
                view.observer_failed().unwrap();
            });
            let empty = result?;
            assert_eq!(empty.revision, 5);
            assert!(empty.entries.is_empty());
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;
            let (result, ()) = tokio::join!(read(&client, 5), async move {
                view.waiting.notified().await;
                drop(view);
            });
            assert_eq!(result.err().unwrap().kind, capnp::ErrorKind::Disconnected);
            assert!(read(&client, 0).await.is_err());

            // With no consumer, superseded entries must not accumulate.
            let churn = View::new(epoch.clone());
            let mut generation = churn.change(None, Some(&host))?;
            for _ in 0..128 {
                let (retired, revoker) = {
                    let entries = churn.entries.borrow();
                    let entry = &entries[&generation];
                    (Rc::downgrade(&entry.owner), Rc::downgrade(&entry.revoke))
                };
                generation = churn.change(Some(generation), Some(&host))?;
                assert!(retired.upgrade().is_none());
                assert!(revoker.upgrade().is_none());
                assert_eq!(churn.entries.borrow().len(), 1);
            }
            let last = read(&churn.client(), 1).await?;
            assert_eq!(last.revision, generation);
            assert_eq!(last.entries.len(), 1);
            drop(churn);
            let (_, topic, sink) = &last.entries[0];
            rejected(topic, sink, CallFailureCode::TargetRevoked).await;

            let replacement = View::new(epoch);
            let client = replacement.client();
            replacement.change(None, Some(&host))?;
            let current = read(&client, 0).await?;
            let (result, ()) = tokio::join!(read(&client, 2), async {
                replacement.waiting.notified().await;
                epochs.send_modify(|epoch| epoch.seq += 1);
            });
            expect_failure(result.map(drop), CallFailureCode::StaleEpoch);
            expect_failure(
                read(&client, 0).await.map(drop),
                CallFailureCode::StaleEpoch,
            );
            let (_, topic, sink) = &current.entries[0];
            rejected(topic, sink, CallFailureCode::StaleEpoch).await;
            assert_eq!(replacement.revision.receiver_count(), 0);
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

async fn park(control: &Control, view: &View) {
    control.release.notify_one();
    view.waiting.notified().await;
    assert_eq!(view.revision.receiver_count(), 1);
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
    let view = View::new(epoch.clone());
    let (control, commands) = Control::new(true);
    let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
    let pid0 = launch(
        &executor,
        &epoch,
        if filtered { "filtered-pid0" } else { "pid0" },
        [
            ("discovery.interfaces", view.client().client),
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
    view.change(None, Some(&a))?;
    let first = u64::from(!filtered);
    applied(&control, &pid0, 2, first, first).await;
    if !filtered {
        deliver(&a, 1).await?;
    }
    park(&control, &view).await;
    view.change(None, Some(&b))?;
    applied(&control, &pid0, 3, first + 1, first + 1).await;
    deliver(&b, 2).await?;
    assert_eq!(
        view.change(None, Some(&transient)).unwrap_err().kind,
        capnp::ErrorKind::Overloaded
    );
    assert_eq!(*view.revision.borrow(), 3);

    // Keep the Cell at the barrier. No pending watch can cause revocation.
    let before = read(&view.client(), 0).await?;
    let (_, old_topic, old_sink) = &before.entries[0];
    view.change(Some(2), Some(&transient))?;
    rejected(old_topic, old_sink, CallFailureCode::TargetRevoked).await;
    view.change(Some(4), Some(&replacement))?;
    deliver(&b, 3).await?;
    control.release.notify_one();
    applied(&control, &pid0, 5, first + 2, 2).await;
    deliver(&replacement, 4).await?;
    park(&control, &view).await;
    view.change(Some(3), None)?;
    applied(&control, &pid0, 6, first + 2, 1).await;
    deliver(&replacement, 5).await?;
    park(&control, &view).await;
    view.observer_failed()?;
    applied(&control, &pid0, 7, first + 2, 0).await;
    park(&control, &view).await;
    view.change(None, Some(&replacement))?;
    applied(&control, &pid0, 8, first + 3, 1).await;
    deliver(&replacement, 6).await?;
    park(&control, &view).await;
    control.waiting.notified().await;
    if filtered {
        commands.send(Command::Cancel).await.unwrap();
        control.waiting.notified().await;
        view.revision.closed().await;
        assert_eq!(read(&view.client(), 0).await?.revision, 8);
        commands.send(Command::Exit).await.unwrap();
    } else {
        epochs.send_modify(|current| current.seq += 1);
    }
    check_exit("PID0", &pid0).await?;
    assert_eq!(view.revision.receiver_count(), 0);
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
