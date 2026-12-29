//! Exercise the production server and bindings through the normal P3 launcher.
use super::{
    check, check_exit, controls::Control, executor, membrane, process, spawn_cell, Client,
};
use authority::{
    topic_capnp::{payload, publisher, topic},
    Epoch, EpochGuard, GraftBuilder, MembraneServer,
};
use enforcement::{membrane_with_guarded_handoff, MethodProfile};
use std::rc::Rc;
use tokio::sync::{mpsc, watch};
use topic_probe::{
    confinement::key,
    lifecycle_capnp::{control, Command},
    relay_capnp::handoff,
};
use ww::rpc::{
    encode_exports,
    topic::{InMemoryTopic, Revoker, TopicLimits},
    NamedCapabilities,
};

type Topic = topic::Client<payload::Owned>;

fn owner(epoch: &EpochGuard, queue_bytes: usize) -> capnp::Result<InMemoryTopic> {
    InMemoryTopic::new(
        "same",
        epoch.clone(),
        TopicLimits {
            payload_bytes: 4,
            publications_per_second: 64,
            registrations: 2,
            queue_messages: 3,
            queue_bytes,
        },
    )
}

// A trusted provisioner selects individual references. No root graft or Router.
struct Extras(NamedCapabilities);

impl GraftBuilder for Extras {
    fn build(
        &self,
        _: &EpochGuard,
        mut builder: membrane::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        builder.set_peer_id(b"topic-probe");
        encode_exports(&self.0, builder.init_extras(self.0.len() as u32))
    }
}

pub(super) async fn launch(
    executor: &executor::Client,
    epoch: &EpochGuard,
    role: &str,
    pairs: impl IntoIterator<Item = (&'static str, Client)>,
) -> capnp::Result<process::Client> {
    let extras = Extras(NamedCapabilities::try_from_pairs(pairs)?);
    let graft = capnp_rpc::new_client(MembraneServer::new(epoch.receiver.clone(), extras));
    spawn_cell(executor, role, graft).await
}

// Multi-Host test helpers need the real Host PeerID in the discovery Cell's
// bootstrap metadata instead of the fixed fixture peer.
struct PeerExtras {
    peer_id: Vec<u8>,
    caps: NamedCapabilities,
}

impl GraftBuilder for PeerExtras {
    fn build(
        &self,
        _: &EpochGuard,
        mut builder: membrane::graft_results::Builder<'_>,
    ) -> capnp::Result<()> {
        builder.set_peer_id(&self.peer_id);
        encode_exports(&self.caps, builder.init_extras(self.caps.len() as u32))
    }
}

pub(super) async fn launch_with_peer(
    executor: &executor::Client,
    epoch: &EpochGuard,
    role: &str,
    peer_id: &[u8],
    pairs: impl IntoIterator<Item = (&'static str, Client)>,
) -> capnp::Result<process::Client> {
    let extras = PeerExtras {
        peer_id: peer_id.to_vec(),
        caps: NamedCapabilities::try_from_pairs(pairs)?,
    };
    let graft = capnp_rpc::new_client(MembraneServer::new(epoch.receiver.clone(), extras));
    spawn_cell(executor, role, graft).await
}

pub(super) struct Probe {
    pub(super) process: process::Client,
    pub(super) control: Rc<Control>,
    pub(super) commands: mpsc::Sender<Command>,
}

impl Probe {
    async fn start(
        executor: &executor::Client,
        epoch: &EpochGuard,
        role: &str,
        grant: Client,
        block: bool,
    ) -> capnp::Result<Self> {
        let (control, commands) = Control::new(block);
        let driver: control::Client = capnp_rpc::new_client_from_rc(control.clone());
        let process = launch(
            executor,
            epoch,
            role,
            [("topic", grant), ("control", driver.client)],
        )
        .await?;
        let probe = Self {
            process,
            control,
            commands,
        };
        if matches!(role, "prod-subscriber" | "prod-combined") {
            // The first next() follows the subscribe response and handle checks.
            probe.ready().await;
        }
        Ok(probe)
    }

    pub(super) async fn ready(&self) {
        tokio::select! {
            _ = self.control.waiting.notified() => {},
            exit = self.process.wait_request().send().promise => {
                let code = exit.and_then(|r| Ok(r.get()?.get_exit_code()));
                panic!("Cell exited before barrier with {code:?}");
            }
        }
    }

    pub(super) async fn command(&self, command: Command) {
        self.commands.send(command).await.unwrap();
        self.ready().await;
    }

    pub(super) async fn exit(&self) -> capnp::Result<()> {
        self.commands.send(Command::Exit).await.unwrap();
        check_exit("subscriber", &self.process).await
    }

    async fn expect(&self, trace: &[u64]) {
        while self.control.entered.borrow().len() < trace.len() {
            self.control.started.notified().await;
        }
        assert_eq!(*self.control.entered.borrow(), trace);
    }
}

async fn publish(publisher: &publisher::Client, seq: u8) -> capnp::Result<()> {
    let mut request = publisher.publish_request();
    request.get().set_msg(&[seq; 4]);
    request.send().promise.await?;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn fanout_and_overload() {
    check(async |executor| {
        let epoch = EpochGuard::fixed(Epoch::zero());
        let topic = owner(&epoch, 8)?;
        let healthy = Probe::start(
            &executor,
            &epoch,
            "prod-subscriber",
            topic.subscriber().0.client,
            false,
        )
        .await?;
        let slow = Probe::start(
            &executor,
            &epoch,
            "prod-subscriber",
            topic.subscriber().0.client,
            true,
        )
        .await?;
        let overflow = Probe::start(
            &executor,
            &epoch,
            "prod-overflow",
            topic.subscriber().0.client,
            false,
        )
        .await?;
        check_exit("overflow", &overflow.process).await?;
        let sender = Probe::start(
            &executor,
            &epoch,
            "prod-publisher",
            topic.publisher().0.client,
            true,
        )
        .await?;
        let mut trace = Vec::new();
        for seq in 0..=6 {
            trace.push(seq);
            sender.expect(&trace).await;
            healthy.expect(&trace).await;
            slow.expect(&[0]).await;
            sender.control.release.notify_one();
        }
        check_exit("publisher", &sender.process).await?;
        // One blocked callback plus exactly two queued four-byte messages.
        slow.control.release.notify_one();
        slow.expect(&[0, 5]).await;
        slow.control.release.notify_one();
        slow.expect(&[0, 5, 6]).await;
        slow.control.release.notify_one();
        slow.command(Command::Cancel).await;
        slow.command(Command::Cancel).await;
        slow.command(Command::CheckReleased).await;
        publish(&topic.publisher().0, 7).await?;
        trace.push(7);
        healthy.expect(&trace).await;
        slow.expect(&[0, 5, 6]).await;
        healthy.command(Command::DropLast).await;
        healthy.command(Command::CheckReleased).await;
        slow.exit().await?;
        healthy.exit().await?;
        topic.shutdown().await;
        Ok(())
    })
    .await;
}

struct Relay {
    executor: executor::Client,
    epoch: EpochGuard,
    full: Topic,
    revoker: Rc<Revoker>,
}

impl handoff::Server for Relay {
    async fn get(
        self: Rc<Self>,
        _: handoff::GetParams,
        mut results: handoff::GetResults,
    ) -> capnp::Result<()> {
        // The relay membrane must narrow this combined reference recursively.
        results
            .get()
            .init_grant()
            .set_as_capability(self.full.client.hook.add_ref());
        Ok(())
    }

    async fn forward(
        self: Rc<Self>,
        params: handoff::ForwardParams,
        _: handoff::ForwardResults,
    ) -> capnp::Result<()> {
        let received: Topic = params.get()?.get_grant().get_as_capability()?;
        let delegate = launch(
            &self.executor,
            &self.epoch,
            "prod-delegate",
            [("topic", received.client)],
        )
        .await?;
        check_exit("delegate", &delegate).await?;
        self.revoker.revoke();
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn grants_and_recursive_attenuation() {
    check(async |executor| {
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let other = EpochGuard::fixed(Epoch::zero());
        let a = owner(&epoch, 12)?;
        let b = owner(&other, 12)?;
        let first = Probe::start(
            &executor,
            &epoch,
            "prod-subscriber",
            a.subscriber().0.client,
            false,
        )
        .await?;
        let second = Probe::start(
            &executor,
            &other,
            "prod-combined",
            b.combined().0.client,
            false,
        )
        .await?;
        second.expect(&[9]).await;
        let policy = MethodProfile::new()
            .allow_method(Topic::name_request)
            .unwrap()
            .build();
        let name = membrane_with_guarded_handoff(a.combined().0, Rc::new(policy));
        let reader = launch(&executor, &epoch, "prod-name", [("topic", name.client)]).await?;
        check_exit("name only", &reader).await?;

        let (full, revoker) = a.combined();
        let relay: handoff::Client = capnp_rpc::new_client(Relay {
            executor: executor.clone(),
            epoch: epoch.clone(),
            full,
            revoker,
        });
        let policy = [
            key(handoff::Client::get_request),
            key(handoff::Client::forward_request),
            key(publisher::Client::publish_request),
        ]
        .into_iter()
        .fold(enforcement::Allowlist::new(), |p, k| {
            p.allow(k.interface_id, k.method_id)
        });
        let relay = membrane_with_guarded_handoff(relay, Rc::new(policy));
        let forwarder =
            launch(&executor, &epoch, "prod-forward", [("relay", relay.client)]).await?;
        check_exit("forwarder", &forwarder).await?;
        first.expect(&[0, 1, 2]).await;
        publish(&a.publisher().0, 3).await?;
        first.expect(&[0, 1, 2, 3]).await;
        epochs.send_modify(|current| current.seq += 1);
        first.command(Command::CheckReleased).await;
        first.command(Command::CheckStale).await;
        publish(&b.publisher().0, 10).await?;
        second.expect(&[9, 10]).await;
        first.exit().await?;
        a.shutdown().await;
        b.shutdown().await;
        second.command(Command::CheckReleased).await;
        second.command(Command::CheckRevoked).await;
        second.exit().await?;
        Ok(())
    })
    .await;
}

#[derive(Clone, Copy, PartialEq)]
enum Stop {
    IdleRevoke,
    Cancel,
    Revoke,
    Exit,
    Kill,
    Fail,
    Retire,
}

#[tokio::test(flavor = "current_thread")]
async fn lifecycle_and_capacity_recovery() {
    check(async |executor| {
        let (epochs, receiver) = watch::channel(Epoch::zero());
        let epoch = EpochGuard {
            issued_seq: 0,
            receiver,
        };
        let topic = owner(&epoch, 8)?;
        let publisher = topic.publisher().0;
        let healthy = Probe::start(
            &executor,
            &epoch,
            "prod-subscriber",
            topic.subscriber().0.client,
            false,
        )
        .await?;
        let mut trace = Vec::new();
        // Keep one of two slots occupied. Each new Cell must recover the other
        // slot before any further publication or shutdown can trigger cleanup.
        for stop in [
            Stop::IdleRevoke,
            Stop::Cancel,
            Stop::Revoke,
            Stop::Exit,
            Stop::Kill,
            Stop::Fail,
            Stop::Retire,
        ] {
            let (grant, revoker) = topic.subscriber();
            let subject =
                Probe::start(&executor, &epoch, "prod-subscriber", grant.client, true).await?;
            let first = trace.len() as u64;
            if stop != Stop::IdleRevoke {
                for seq in first..first + 3 {
                    publish(&publisher, seq as u8).await?;
                    trace.push(seq);
                    healthy.expect(&trace).await;
                    subject.expect(&[first]).await;
                }
                assert!(subject.control.pending.get());
            }
            match stop {
                Stop::IdleRevoke | Stop::Revoke => revoker.revoke(),
                Stop::Cancel => subject.command(Command::Cancel).await,
                Stop::Exit => subject.exit().await?,
                Stop::Kill => {
                    subject.process.kill_request().send().promise.await?;
                    let wait = subject.process.wait_request().send().promise.await?;
                    assert_ne!(wait.get()?.get_exit_code(), 0);
                }
                Stop::Fail => subject.control.fail.set(true),
                Stop::Retire => epochs.send_modify(|current| current.seq += 1),
            }
            if !matches!(stop, Stop::Exit | Stop::Kill) {
                // A late return may finish the callback. It must not dispatch
                // either queued message. Observe release before probing rights.
                subject.control.release.notify_one();
                subject.command(Command::CheckReleased).await;
                match stop {
                    Stop::IdleRevoke | Stop::Revoke => subject.command(Command::CheckRevoked).await,
                    Stop::Cancel => subject.command(Command::Cancel).await,
                    Stop::Fail => subject.command(Command::CheckFailed).await,
                    Stop::Retire => subject.command(Command::CheckStale).await,
                    _ => unreachable!(),
                }
                subject.exit().await?;
            }
            while subject.control.pending.get() {
                subject.control.settled.notified().await;
            }
            let expected: &[u64] = if stop == Stop::IdleRevoke {
                &[]
            } else {
                &[first]
            };
            assert_eq!(subject.control.entered.borrow().as_slice(), expected);
        }
        healthy.command(Command::CheckReleased).await;
        healthy.command(Command::CheckStale).await;
        let err = publish(&publisher, 99).await.unwrap_err();
        assert_eq!(
            enforcement::call_failure_code(&err),
            Some(enforcement::CallFailureCode::StaleEpoch)
        );
        healthy.expect(&trace).await;
        healthy.exit().await?;
        topic.shutdown().await;
        Ok(())
    })
    .await;
}
