use super::*;
use capnp::capability::FromClientHook;
use enforcement::{
    membrane_with_guarded_handoff, Allowlist, GuardedPolicy, MethodKey, RevocationGuard,
};
use std::collections::VecDeque;
use topic_probe::confinement::{deny_topic, key, Subscriber, Topic as TopicClient};
use topic_probe::relay_capnp::relay;
use topic_probe::topic_capnp::topic;

impl topic::Server<payload::Owned> for Topic {
    async fn name(
        self: Rc<Self>,
        _: topic::NameParams<payload::Owned>,
        mut results: topic::NameResults<payload::Owned>,
    ) -> capnp::Result<()> {
        self.names.update(|n| n + 1);
        results.get().set_name("same");
        Ok(())
    }
}

impl subscriber::Server<payload::Owned> for Topic {
    async fn subscribe(
        self: Rc<Self>,
        params: subscriber::SubscribeParams<payload::Owned>,
        results: subscriber::SubscribeResults<payload::Owned>,
    ) -> capnp::Result<()> {
        self.subscriptions.update(|n| n + 1);
        // Try the reverse direction on the actual Cell-supplied callback.
        let callback = params.get()?.get_consumer()?;
        deny_topic(callback.clone()).await;
        topic_probe::confinement::denied(
            callback
                .cast_to::<subscription::Client>()
                .cancel_request()
                .send()
                .promise
                .await,
            key(subscription::Client::cancel_request),
        );
        subscriber::Server::subscribe(self.payload.clone(), params, results).await?;
        self.registered.notify_one();
        Ok(())
    }
}

fn grant(client: Client, keys: &[MethodKey], guard: Rc<RevocationGuard>) -> Client {
    let methods = keys.iter().fold(Allowlist::new(), |p, k| {
        p.allow(k.interface_id, k.method_id)
    });
    let policy = GuardedPolicy::new(Box::new(methods)).with_guard(guard);
    membrane_with_guarded_handoff(client, Rc::new(policy))
}

// Observe the decision without changing the existing method policy.
struct NameOnly {
    policy: Allowlist,
    publish: MethodKey,
    denials: Cell<usize>,
}

impl enforcement::Policy for NameOnly {
    fn check(&self, interface: u64, method: u16) -> capnp::Result<()> {
        let result = self.policy.check(interface, method);
        if result.is_err() && self.publish == MethodKey::new(interface, method) {
            self.denials.update(|n| n + 1);
        }
        result
    }
}

struct Grants {
    caps: Vec<(&'static str, Client)>,
    // The test harness retires one preselected grant on each repeated graft.
    revocations: RefCell<VecDeque<Rc<RevocationGuard>>>,
    initial: Cell<bool>,
}

impl membrane::Server for Grants {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        if !self.initial.replace(false) {
            self.revocations
                .borrow_mut()
                .pop_front()
                .expect("unexpected graft")
                .revoke();
        }
        let mut grant = results.get();
        grant.set_peer_id(b"topic-probe");
        let mut extras = grant.init_extras(self.caps.len() as u32);
        for (i, (label, cap)) in self.caps.iter().enumerate() {
            let mut entry = extras.reborrow().get(i as u32);
            entry.set_name(*label);
            entry.init_cap().set_as_capability(cap.clone().hook);
        }
        Ok(())
    }
}

async fn probe(
    executor: &executor::Client,
    role: &str,
    caps: Vec<(&'static str, Client)>,
    revocations: Vec<Rc<RevocationGuard>>,
) -> capnp::Result<()> {
    let grants = Rc::new(Grants {
        caps,
        revocations: RefCell::new(revocations.into()),
        initial: Cell::new(true),
    });
    let child = spawn_cell(
        executor,
        role,
        capnp_rpc::new_client_from_rc(grants.clone()),
    )
    .await?;
    check_exit(role, &child).await?;
    assert!(!grants.initial.get());
    assert!(grants.revocations.borrow().is_empty());
    Ok(())
}

struct Relay {
    raw: TopicClient,
    executor: executor::Client,
    guard: Rc<RevocationGuard>,
}

impl relay::Server for Relay {
    async fn get(
        self: Rc<Self>,
        _: relay::GetParams,
        mut results: relay::GetResults,
    ) -> capnp::Result<()> {
        // Only the recursive membrane on Relay restricts this full reference.
        results.get().set_topic(self.raw.clone());
        Ok(())
    }

    async fn forward(
        self: Rc<Self>,
        params: relay::ForwardParams,
        _: relay::ForwardResults,
    ) -> capnp::Result<()> {
        // Delegate exactly what the first Cell handed back, without rewrapping.
        let cap = params.get()?.get_topic()?.client;
        probe(
            &self.executor,
            "delegate",
            vec![("grant", cap)],
            vec![self.guard.clone()],
        )
        .await
    }
}

fn full(topic: &Rc<Topic>) -> TopicClient {
    capnp_rpc::new_client_from_rc(topic.clone())
}

async fn restrictions(executor: executor::Client) -> capnp::Result<()> {
    let server = Topic::new();
    let raw = full(&server);
    let name = key(TopicClient::name_request);
    let publish = key(publisher::Client::publish_request);
    let subscribe = key(Subscriber::subscribe_request);
    let cancel = key(subscription::Client::cancel_request);
    let observer = Rc::new(NameOnly {
        policy: Allowlist::new().allow(name.interface_id, name.method_id),
        publish,
        denials: Cell::new(0),
    });
    let descriptive = membrane_with_guarded_handoff(raw.client.clone(), observer.clone());
    probe(&executor, "name-only", vec![("grant", descriptive)], vec![]).await?;
    // One generated streaming send and one request awaiting an RPC result.
    assert_eq!(observer.denials.get(), 2);
    assert!(server.trace.borrow().is_empty());
    assert_eq!(server.subscriptions.get(), 0);

    let receive = grant(
        raw.client.clone(),
        &[subscribe, cancel],
        RevocationGuard::new(),
    );
    let guard = RevocationGuard::new();
    let relay: relay::Client = capnp_rpc::new_client(Relay {
        raw,
        executor: executor.clone(),
        guard: guard.clone(),
    });
    let cap = grant(
        relay.client,
        &[
            key(relay::Client::get_request),
            key(relay::Client::forward_request),
            publish,
        ],
        guard.clone(),
    );
    tokio::try_join!(
        probe(
            &executor,
            "subscribe-only",
            vec![("grant", receive)],
            vec![]
        ),
        async {
            server.registered.notified().await;
            probe(&executor, "forwarder", vec![("grant", cap)], vec![]).await
        }
    )?;
    assert!(server.payload.consumer.borrow().is_none());
    assert_eq!(server.payload.cancel_calls.get(), 1);
    assert!(guard.is_revoked());
    assert_eq!(server.names.get(), 1);
    assert_eq!(server.subscriptions.get(), 1);
    assert_eq!(
        *server.trace.borrow(),
        [
            (b"forwarder".to_vec(), true, false),
            (b"delegate".to_vec(), true, false),
        ]
    );
    Ok(())
}

async fn scopes(executor: executor::Client) -> capnp::Result<()> {
    let a = Topic::new();
    let b = Topic::new();
    let raw_a = full(&a);
    let first = RevocationGuard::new();
    let second = RevocationGuard::new();
    let publish = key(publisher::Client::publish_request);
    let both = [
        publish,
        key(Subscriber::subscribe_request),
        key(TopicClient::name_request),
        key(subscription::Client::cancel_request),
    ];
    let caps = vec![
        ("a", grant(raw_a.client.clone(), &both, first.clone())),
        ("b", grant(full(&b).client, &both, second.clone())),
        (
            "sibling",
            grant(raw_a.client, &[publish], RevocationGuard::new()),
        ),
    ];
    probe(&executor, "scopes", caps, vec![first, second]).await?;
    for topic in [&a, &b] {
        assert_eq!(topic.names.get(), 1);
        assert_eq!(topic.subscriptions.get(), 1);
        assert!(topic.payload.consumer.borrow().is_none());
        assert_eq!(topic.payload.cancel_calls.get(), 1);
    }
    assert_eq!(
        *a.trace.borrow(),
        [
            (b"A".to_vec(), true, false),
            (b"A sibling".to_vec(), false, false),
            (b"still live".to_vec(), false, false),
        ]
    );
    assert_eq!(
        *b.trace.borrow(),
        [
            (b"B".to_vec(), true, false),
            (b"B survives".to_vec(), true, false),
        ]
    );
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn restricted_grants_survive_pipeline_return_and_delegation() {
    check(restrictions).await;
}

#[tokio::test(flavor = "current_thread")]
async fn same_name_topics_and_sibling_grants_revoke_independently() {
    check(scopes).await;
}
