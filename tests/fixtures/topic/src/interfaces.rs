//! Two P3 roles. Only the fixture PID0 receives the child Executor.
use crate::lifecycle_capnp::{control, Command};
use capnp::capability::FromClientHook;
use membrane::{membrane_with_guarded_handoff, MethodProfile};
use std::{collections::BTreeMap, rc::Rc};
use system::{
    discovery_capnp::{candidate_sink, connectivity, datagram, interfaces, Transport},
    discovery_types::parse_listen_suffix,
    system_capnp::{executor, membrane as graft},
    topic_capnp::{consumer, publisher, subscriber, subscription, topic},
};

// A custom kernel can project the view without changing Host revisions.
// The first addition (generation 2) is private to this kernel.
struct Filter(interfaces::Client);

impl interfaces::Server for Filter {
    async fn watch(
        self: Rc<Self>,
        params: interfaces::WatchParams,
        mut results: interfaces::WatchResults,
    ) -> capnp::Result<()> {
        let response = request(&self.0, params.get()?.get_after())
            .send()
            .promise
            .await?;
        let snapshot = response.get()?;
        let rows = snapshot.get_interfaces()?;
        assert!(rows.len() <= 2);
        let visible: Vec<_> = rows
            .iter()
            .filter(|row| row.get_generation() != 2)
            .collect();
        let mut out = results.get();
        out.set_revision(snapshot.get_revision());
        let mut rows = out.init_interfaces(visible.len() as u32);
        for (i, row) in visible.into_iter().enumerate() {
            let mut out_row = rows.reborrow().get(i as u32);
            out_row.set_generation(row.get_generation());
            out_row.set_topic(row.get_topic()?);
            out_row.set_sink(row.get_sink()?);
            let kept: Vec<_> = row
                .validated_listen_suffixes()?
                .into_iter()
                .filter(|suffix| {
                    parse_listen_suffix(suffix)
                        .is_some_and(|(transport, _)| transport == Transport::Tcp)
                })
                .collect();
            let mut suffixes = out_row.init_listen_suffixes(kept.len() as u32);
            for (index, suffix) in kept.iter().enumerate() {
                suffixes.set(index as u32, suffix);
            }
        }
        Ok(())
    }
}

struct ChildGrant {
    peer: Vec<u8>,
    interfaces: interfaces::Client,
    connectivity: connectivity::Client,
    control: control::Client,
}

impl graft::Server for ChildGrant {
    async fn graft(
        self: Rc<Self>,
        _: graft::GraftParams,
        mut results: graft::GraftResults,
    ) -> capnp::Result<()> {
        let mut root = results.get();
        root.set_peer_id(&self.peer);
        let mut extras = root.init_extras(3);
        for (i, (name, cap)) in [
            ("discovery.interfaces", &self.interfaces.client),
            ("discovery.connectivity", &self.connectivity.client),
            ("control", &self.control.client),
        ]
        .into_iter()
        .enumerate()
        {
            let mut item = extras.reborrow().get(i as u32);
            item.set_name(name);
            item.init_cap().set_as_capability(cap.clone().hook);
        }
        Ok(())
    }
}

pub(super) async fn pid0(root: graft::Client, filtered: bool) -> capnp::Result<()> {
    let reply = root.graft_request().send().promise.await?;
    let grant = reply.get()?;
    let extras = grant.get_extras()?;
    let executor: executor::Client = system::get_extra(&extras, "executor")?;
    let mut interfaces = system::get_extra(&extras, "discovery.interfaces")?;
    let connectivity: connectivity::Client = system::get_extra(&extras, "discovery.connectivity")?;
    if filtered {
        interfaces = capnp_rpc::new_client(Filter(interfaces));
    }
    let mut spawn = executor.spawn_request();
    let mut args = spawn.get().init_args(2);
    args.set(0, "topic-probe");
    args.set(1, "discovery");
    spawn.get().set_membrane(capnp_rpc::new_client(ChildGrant {
        peer: grant.get_peer_id()?.to_vec(),
        interfaces,
        connectivity,
        control: system::get_extra(&extras, "control")?,
    }));
    let child = spawn.send().promise.await?.get()?.get_process()?;
    assert_eq!(
        child
            .wait_request()
            .send()
            .promise
            .await?
            .get()?
            .get_exit_code(),
        0
    );
    Ok(())
}

fn request(
    view: &interfaces::Client,
    after: u64,
) -> capnp::capability::Request<interfaces::watch_params::Owned, interfaces::watch_results::Owned> {
    let mut call = view.watch_request();
    call.get().set_after(after);
    call
}

struct Callback {
    sink: candidate_sink::Client,
    publisher: publisher::Client,
}

impl consumer::Server<datagram::Owned> for Callback {
    async fn consume(
        self: Rc<Self>,
        params: consumer::ConsumeParams<datagram::Owned>,
        _: consumer::ConsumeResults<datagram::Owned>,
    ) -> capnp::Result<()> {
        let msg = params.get()?.get_msg()?;
        let [seq, high, low, peer @ ..] = msg.get_data()? else {
            return Err(capnp::Error::failed("expected fixture bytes".into()));
        };
        let ip = msg.get_source()?.require_ipv4()?;
        assert!(
            super::datagram::nominate(
                &self.sink,
                peer,
                ip.into(),
                u16::from_be_bytes([*high, *low])
            )
            .await
        );
        // Only the harness reads this acknowledgement from the bounded outbox.
        let mut call = self.publisher.publish_request();
        call.get().set_msg(&[*seq]);
        call.send().promise.await?;
        Ok(())
    }
}

async fn subscribe(
    topic: topic::Client<datagram::Owned>,
    sink: candidate_sink::Client,
) -> capnp::Result<subscription::Client> {
    let mut call = topic
        .clone()
        .cast_to::<subscriber::Client<datagram::Owned>>()
        .subscribe_request();
    let policy = MethodProfile::new()
        .allow_method(consumer::Client::<datagram::Owned>::consume_request)
        .unwrap()
        .build();
    let callback: consumer::Client<datagram::Owned> = capnp_rpc::new_client(Callback {
        sink,
        publisher: topic.cast_to(),
    });
    call.get()
        .set_consumer(membrane_with_guarded_handoff(callback, Rc::new(policy)));
    call.send().promise.await?.get()?.get_subscription()
}

async fn follow(view: interfaces::Client, control: control::Client) -> capnp::Result<()> {
    let mut active = BTreeMap::<u64, subscription::Client>::new();
    let mut after = 0;
    let mut starts = 0u64;
    loop {
        let reply = match request(&view, after).send().promise.await {
            Ok(reply) => reply,
            Err(error)
                if membrane::call_failure_code(&error)
                    == Some(membrane::CallFailureCode::StaleEpoch) =>
            {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        let snapshot = reply.get()?;
        assert!(snapshot.get_revision() > after);
        after = snapshot.get_revision();
        let rows = snapshot.get_interfaces()?;
        assert!(rows.len() <= 2);
        let mut visible = Vec::with_capacity(rows.len() as usize);
        for row in rows.iter() {
            visible.push((row.get_generation(), row.validated_listen_suffixes()?));
        }
        active.retain(|id, _| visible.iter().any(|(generation, _)| generation == id));
        for row in rows.iter() {
            let generation = row.get_generation();
            if active.contains_key(&generation) {
                continue;
            }
            match subscribe(row.get_topic()?, row.get_sink()?).await {
                Ok(handle) => {
                    active.insert(generation, handle);
                    starts += 1;
                }
                // Retirement can overtake an in-flight snapshot. The
                // next revision reconciles without retrying this grant.
                Err(e)
                    if membrane::call_failure_code(&e)
                        == Some(membrane::CallFailureCode::TargetRevoked) => {}
                Err(e) => return Err(e),
            }
        }
        let mut report = control.listeners_request();
        {
            let mut params = report.get();
            params.set_revision(after);
            let mut list = params.init_interfaces(visible.len() as u32);
            for (index, (generation, suffixes)) in visible.iter().enumerate() {
                let mut row = list.reborrow().get(index as u32);
                row.set_generation(*generation);
                let mut out = row.init_suffixes(suffixes.len() as u32);
                for (suffix_index, suffix) in suffixes.iter().enumerate() {
                    out.set(suffix_index as u32, suffix);
                }
            }
        }
        report.send().promise.await?;
        // Block only at the harness barrier. RPC callbacks remain runnable.
        let mut applied = control.entered_request();
        applied
            .get()
            .set_sequence((after << 32) | (starts << 16) | active.len() as u64);
        applied.send().promise.await?;
    }
}

pub(super) async fn discovery(root: graft::Client) -> capnp::Result<()> {
    let reply = root.graft_request().send().promise.await?;
    let grant = reply.get()?;
    let extras = grant.get_extras()?;
    assert_eq!(extras.len(), 3);
    assert!(!grant.has_runtime() && !grant.has_network() && !grant.has_routing());
    let control: control::Client = system::get_extra(&extras, "control")?;
    let view = system::get_extra(&extras, "discovery.interfaces")?;
    let connectivity: connectivity::Client = system::get_extra(&extras, "discovery.connectivity")?;
    let stop = control.next_request().send().promise;
    let work = futures::future::try_join(
        follow(view, control.clone()),
        follow_connectivity(connectivity, control.clone()),
    );
    match futures::future::select(Box::pin(work), stop).await {
        futures::future::Either::Left((result, _)) => result.map(|_| ()),
        futures::future::Either::Right((reply, pending)) => {
            assert_eq!(reply?.get()?.get_command()?, Command::Cancel);
            drop(pending);
            // Keep the connection live until the Host observes cancellation.
            let next = control.next_request().send().promise.await?;
            assert_eq!(next.get()?.get_command()?, Command::Exit);
            Ok(())
        }
    }
}

fn connectivity_request(
    view: &connectivity::Client,
    after: u64,
) -> capnp::capability::Request<connectivity::watch_params::Owned, connectivity::watch_results::Owned>
{
    let mut call = view.watch_request();
    call.get().set_after(after);
    call
}

async fn follow_connectivity(
    connectivity: connectivity::Client,
    control: control::Client,
) -> capnp::Result<()> {
    let mut after = 0;
    loop {
        let reply = match connectivity_request(&connectivity, after)
            .send()
            .promise
            .await
        {
            Ok(reply) => reply,
            Err(error)
                if membrane::call_failure_code(&error)
                    == Some(membrane::CallFailureCode::StaleEpoch) =>
            {
                return Ok(())
            }
            Err(error) => return Err(error),
        };
        let snapshot = reply.get()?;
        let revision = snapshot.get_revision();
        assert!(revision > after);
        after = revision;
        let mut call = control.connected_request();
        call.get().set_connected(snapshot.get_connected());
        call.send().promise.await?;
    }
}
