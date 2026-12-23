use super::*;
use crate::{managed_rpc::ManagedRpc, tracing_tests::memory_swarm, NetworkState};
use authority::Epoch;
use capnp::traits::HasTypeId;
use libp2p::swarm::SwarmEvent;
use tokio::sync::watch;

const SERVICE: &str = "command";

async fn publish(
    listener: system_capnp::vat_listener::Client,
    bootstrap: system_capnp::membrane::Client,
    key: &[u8; 32],
) {
    let mut serve = listener.serve_authenticated_request();
    serve.get().set_protocol(SERVICE);
    serve
        .get()
        .init_cap()
        .set_as_capability(bootstrap.client.hook);
    let mut policy = serve.get().init_policy();
    let mut profile = policy.reborrow().init_profiles(1).get(0);
    profile.set_name("graft");
    let mut method = profile.init_methods(1).get(0);
    method.set_interface_id(system_capnp::membrane::Client::TYPE_ID);
    method.set_ordinal(0);
    let mut recipient = policy.init_recipients(1).get(0);
    recipient.set_profile("graft");
    recipient.set_verifying_key(key);
    serve.send().promise.await.unwrap();
}

type Terminal = auth_capnp::terminal::Client<system_capnp::membrane::Owned>;

async fn open_terminal(
    dial: &mut libp2p_stream::Control,
    peer: libp2p::PeerId,
    protocol: libp2p::StreamProtocol,
) -> (ManagedRpc, Terminal) {
    let stream = dial.open_stream(peer, protocol).await.unwrap();
    let (reader, writer) = stream.split();
    let network = VatNetwork::new(reader, writer, Side::Client, Default::default());
    let mut rpc = RpcSystem::new(Box::new(network), None);
    let terminal = rpc.bootstrap(Side::Server);
    (ManagedRpc::spawn(rpc), terminal)
}

async fn login(
    terminal: &Terminal,
    signer: &auth_capnp::signer::Client,
) -> capnp::Result<Option<system_capnp::membrane::Client>> {
    let mut login = terminal.login_request();
    login.get().set_signer(signer.clone());
    let reply = login.send().promise.await?;
    let result = reply.get()?;
    match result.get_status().unwrap() {
        auth_capnp::LoginStatus::Granted => Ok(Some(result.get_session()?)),
        auth_capnp::LoginStatus::Denied => {
            assert!(!result.has_session());
            Ok(None)
        }
        status => panic!("unexpected login result {status:?}"),
    }
}

async fn connect(
    client: &mut libp2p_stream::Control,
    peer: libp2p::PeerId,
    signer: &auth_capnp::signer::Client,
) -> capnp::Result<(ManagedRpc, system_capnp::membrane::Client)> {
    let (owner, terminal) =
        open_terminal(client, peer, crate::vat_protocol(SERVICE).unwrap()).await;
    Ok((
        owner,
        login(&terminal, signer).await?.expect("login granted"),
    ))
}

async fn connected_controls() -> (
    libp2p_stream::Control,
    libp2p_stream::Control,
    libp2p::PeerId,
) {
    let mut server = memory_swarm();
    let peer = *server.local_peer_id();
    let server_control = server.behaviour().new_control();
    server.listen_on("/memory/0".parse().unwrap()).unwrap();
    let address = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
            break address;
        }
    };
    let mut client = memory_swarm();
    let dial = client.behaviour().new_control();
    client.dial(address).unwrap();
    tokio::task::spawn_local(async move { while server.next().await.is_some() {} });
    while !matches!(
        client.select_next_some().await,
        SwarmEvent::ConnectionEstablished { .. }
    ) {}
    tokio::task::spawn_local(async move { while client.next().await.is_some() {} });

    (server_control, dial, peer)
}

#[tokio::test]
async fn replacement_counts_live_session_until_teardown() {
    // One ordinary slot, first without and then with a Terminal reservation.
    for ceiling in [1, 3] {
        check_replacement(ceiling).await;
    }
}

async fn check_replacement(ceiling: usize) {
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(async {
            let (mut server_control, mut dial, peer) = connected_controls().await;
            let network = budgeted_network(peer, ceiling, 2);
            let (tx, rx) = watch::channel(Epoch::zero());
            let guard = |issued_seq| EpochGuard {
                issued_seq,
                receiver: rx.clone(),
            };
            // Both the application and signer outlive the listener epochs.
            let fixed = EpochGuard::fixed(Epoch::zero());
            let app = authority::membrane_client(fixed.receiver.clone(), b"application");
            let (key, signer) = crate::graft::terminal_test_signer(fixed);
            let listener = network.vat_listener(server_control.clone(), guard(0));
            publish(capnp_rpc::new_client(listener), app.clone(), &key).await;
            let (mut original, old_session) = connect(&mut dial, peer, &signer).await.unwrap();
            old_session.graft_request().send().promise.await.unwrap();

            tx.send_modify(|epoch| epoch.seq += 1);
            // Wait until the original accept loop has released this protocol.
            while server_control
                .accept(crate::vat_protocol(SERVICE).unwrap())
                .is_err()
            {
                tokio::task::yield_now().await;
            }
            let replacement = network.vat_listener(server_control, guard(1));
            publish(capnp_rpc::new_client(replacement), app, &key).await;
            let stale = old_session
                .graft_request()
                .send()
                .promise
                .await
                .err()
                .expect("old session must reject graft after epoch advance");
            assert_eq!(
                membrane::call_failure_code(&stale),
                Some(membrane::CallFailureCode::StaleEpoch)
            );
            assert_eq!(network.vat_usage(), (1, 1));
            let rejected = connect(&mut dial, peer, &signer)
                .await
                .err()
                .expect("replacement must refuse the stream while the budget is full");
            assert_eq!(rejected.kind, capnp::ErrorKind::Disconnected);

            original.shutdown_and_join().await.unwrap().unwrap();
            while network.vat_usage() != (0, 0) {
                tokio::task::yield_now().await;
            }
            let (mut current, session) = connect(&mut dial, peer, &signer).await.unwrap();
            session.graft_request().send().promise.await.unwrap();
            current.shutdown_and_join().await.unwrap().unwrap();
            while network.vat_usage() != (0, 0) {
                tokio::task::yield_now().await;
            }
        }),
    )
    .await
    .expect("replacement and teardown complete");
}

struct Policy {
    key: [u8; 32],
    session: system_capnp::membrane::Client,
}

impl system_capnp::auth_policy::Server for Policy {
    async fn authorize(
        self: capnp::capability::Rc<Self>,
        params: system_capnp::auth_policy::AuthorizeParams,
        mut results: system_capnp::auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        assert_eq!(params.get()?.get_verifying_key()?, self.key);
        if params.get()?.has_execution() {
            params
                .get()?
                .get_execution()?
                .runtime_request()
                .send()
                .promise
                .await?;
        }
        let key = ed25519_dalek::VerifyingKey::from_bytes(&self.key).unwrap();
        let id = authority::UserId::from_public_key(&key).unwrap();
        let mut grant = results.get().init_decision().init_granted();
        grant.reborrow().init_user_id().set_bytes(&id.to_bytes());
        grant.set_session(self.session.clone());
        Ok(())
    }
}

#[tokio::test]
async fn user_terminal_never_negotiates_the_legacy_service() {
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(async {
            let (mut server, mut dial, peer) = connected_controls().await;
            let _legacy = server
                .accept(libp2p::StreamProtocol::new("/ww/0.1.0/terminal"))
                .unwrap();
            let result = crate::user_terminal::open(&mut dial, peer).await;
            assert!(
                matches!(result, Err(libp2p_stream::OpenStreamError::UnsupportedProtocol(p))
                if p.as_ref() == "/ww/0.2.0/terminal")
            );
        }),
    )
    .await
    .expect("negotiation must fail without a fallback");
}

#[test]
fn invalid_local_peer_id_does_not_reserve_the_user_terminal() {
    let swarm = memory_swarm();
    let mut control = swarm.behaviour().new_control();
    let guard = EpochGuard::fixed(Epoch::zero());
    let ready = Arc::new(authority::KernelReadyGate::new(guard.receiver.clone()));
    let result = NetworkState::from_peer_id(vec![]).bind_user_terminal(
        control.clone(),
        guard,
        ready,
        Default::default(),
    );
    assert!(result.is_err());
    assert!(control
        .accept(libp2p::StreamProtocol::new(crate::user_terminal::PROTOCOL))
        .is_ok());
}

fn bind_policy(
    network: &NetworkState,
    server: &libp2p_stream::Control,
    gate: &authority::KernelReadyGate,
    rx: &watch::Receiver<Epoch>,
    key: [u8; 32],
    issued_seq: u64,
) -> capnp::Result<(
    crate::user_terminal::UserTerminal,
    Arc<authority::KernelReadyGate>,
)> {
    use std::{cell::OnceCell, rc::Rc};
    let ready = Arc::new(gate.for_generation(issued_seq, true));
    let policy = Rc::new(OnceCell::new());
    let owner = network.bind_user_terminal(
        server.clone(),
        EpochGuard {
            issued_seq,
            receiver: rx.clone(),
        },
        ready.clone(),
        policy.clone(),
    )?;
    ready.bind_generation(issued_seq);
    ready.begin_registration().unwrap();
    ready
        .register_policy(
            &policy,
            authority::RegisteredPolicy {
                issuer: None,
                policy: capnp_rpc::new_client(Policy {
                    key,
                    session: authority::membrane_client(
                        EpochGuard::fixed(Epoch::zero()).receiver,
                        b"application",
                    ),
                }),
            },
        )
        .unwrap();
    Ok((owner, ready))
}

#[test]
fn incompatible_terminal_budget_fails_before_registration() {
    let control = memory_swarm();
    let mut server = control.behaviour().new_control();
    let network = budgeted_network(*control.local_peer_id(), 1, 2);
    let guard = EpochGuard::fixed(Epoch::zero());
    let ready = Arc::new(authority::KernelReadyGate::new(guard.receiver.clone()));
    let failure = network
        .bind_user_terminal(server.clone(), guard, ready, Default::default())
        .err()
        .expect("one permit cannot support both classes");
    assert!(failure
        .to_string()
        .contains("WW_MAX_INBOUND_RPC_CONNECTIONS"));
    assert!(server
        .accept(libp2p::StreamProtocol::new(crate::user_terminal::PROTOCOL))
        .is_ok());
    assert_eq!(network.vat_usage(), (0, 0));
}

fn budgeted_network(peer: libp2p::PeerId, capacity: usize, reserve: usize) -> NetworkState {
    NetworkState {
        vat_budget: crate::connection_budget::VatBudget::new(
            ConnectionBudget::new(capacity).unwrap(),
            reserve,
        ),
        ..NetworkState::from_peer_id(peer.to_bytes())
    }
}

#[tokio::test]
async fn application_saturation_limits_simultaneous_user_sessions_to_the_reserve() {
    for reserve in [1, 2] {
        tokio::time::timeout(
            Duration::from_secs(30),
            tokio::task::LocalSet::new().run_until(compare_reservation(reserve)),
        )
        .await
        .expect("admission and retirement completed");
    }
}

async fn compare_reservation(reserve: usize) {
    let (server, mut dial, peer) = connected_controls().await;
    let total = crate::DEFAULT_MAX_INBOUND_CONNECTIONS;
    let network = budgeted_network(peer, total, reserve);
    let fixed = EpochGuard::fixed(Epoch::zero());
    let app = authority::membrane_client(fixed.receiver.clone(), b"application");
    let (key, signer) = crate::graft::terminal_test_signer(fixed.clone());
    let listener = network.vat_listener(server.clone(), fixed);
    publish(capnp_rpc::new_client(listener), app, &key).await;

    // Fill the ordinary allocation before the protected registration exists.
    let mut held = Vec::new();
    for _ in 0..total - reserve {
        held.push(connect(&mut dial, peer, &signer).await.unwrap());
    }
    assert_eq!(network.vat_usage(), (held.len(), held.len()));
    // Offer exactly 64 applications under each policy.
    for _ in held.len()..total {
        assert_eq!(
            connect(&mut dial, peer, &signer).await.err().unwrap().kind,
            capnp::ErrorKind::Disconnected
        );
    }

    let credential = libp2p::identity::Keypair::generate_ed25519();
    let key = credential.public().try_into_ed25519().unwrap().to_bytes();
    let (tx, rx) = watch::channel(Epoch::zero());
    let gate = authority::KernelReadyGate::new(rx.clone());
    for seq in 0..2 {
        let (owner, ready) = bind_policy(&network, &server, &gate, &rx, key, seq).unwrap();
        ready.kernel_ready().unwrap();
        let mut sessions = Vec::new();
        let protocol = libp2p::StreamProtocol::new(crate::user_terminal::PROTOCOL);
        for i in 0..3 {
            let (rpc, terminal) = open_terminal(&mut dial, peer, protocol.clone()).await;
            let result = login(
                &terminal,
                &authority::user_terminal_signer(&peer, credential.clone()),
            )
            .await;
            if i >= reserve {
                assert_eq!(result.err().unwrap().kind, capnp::ErrorKind::Disconnected);
            } else {
                let session = result.unwrap().unwrap();
                session.graft_request().send().promise.await.unwrap();
                sessions.push((rpc, session));
            }
        }
        assert_eq!(network.vat_usage(), (held.len(), total));
        println!(
            "epoch={seq} ordinary={} reserve={reserve} granted={} refused={} active={total}",
            held.len(),
            sessions.len(),
            3 - sessions.len()
        );
        tx.send_modify(|e| e.seq += 1);
        owner.shutdown().await.unwrap();
        for (rpc, session) in sessions {
            let _ = rpc.await.unwrap();
            assert!(session.graft_request().send().promise.await.is_err());
        }
        assert_eq!(network.vat_usage(), (held.len(), held.len()));
    }
    for (mut rpc, _) in held {
        rpc.shutdown_and_join().await.unwrap().unwrap();
    }
    while network.vat_usage() != (0, 0) {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn user_terminal_admits_ready_generation_and_drains_on_replacement() {
    use crate::user_terminal::PROTOCOL;

    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(async {
            let (server, mut dial, peer) = connected_controls().await;
            let network = budgeted_network(peer, 2, 2);
            let (tx, rx) = watch::channel(Epoch::zero());
            let gate = authority::KernelReadyGate::new(rx.clone());
            let fixed = EpochGuard::fixed(Epoch::zero());
            let credential = libp2p::identity::Keypair::generate_ed25519();
            let key = credential.public().try_into_ed25519().unwrap().to_bytes();
            let signer = || authority::user_terminal_signer(&peer, credential.clone());
            let bind = |seq| bind_policy(&network, &server, &gate, &rx, key, seq);
            let (owner, ready) = bind(0).unwrap();
            assert!(bind(0).is_err());
            let (command_key, command_signer) = crate::graft::terminal_test_signer(fixed.clone());
            let commands = network
                .vat_listener(
                    server.clone(),
                    EpochGuard {
                        issued_seq: 0,
                        receiver: rx.clone(),
                    },
                )
                .with_command_gate(Some(ready.clone()));
            publish(
                capnp_rpc::new_client(commands),
                authority::membrane_client(fixed.receiver.clone(), b"command"),
                &command_key,
            )
            .await;
            let early = connect(&mut dial, peer, &command_signer)
                .await
                .err()
                .expect("unready command");
            assert_eq!(early.kind, capnp::ErrorKind::Disconnected);
            assert_ne!(crate::vat_protocol("terminal").unwrap().as_ref(), PROTOCOL);
            assert_ne!(
                crate::stream_protocol("terminal").unwrap().as_ref(),
                PROTOCOL
            );
            assert!(crate::vat_protocol(PROTOCOL).is_err());
            assert!(crate::stream_protocol(PROTOCOL).is_err());
            let protocol = libp2p::StreamProtocol::new(PROTOCOL);
            let (_early, early) = open_terminal(&mut dial, peer, protocol.clone()).await;
            assert_eq!(
                login(&early, &signer()).await.err().expect("unready").kind,
                capnp::ErrorKind::Disconnected
            );
            ready.kernel_ready().unwrap();
            let (mut denied, command) =
                open_terminal(&mut dial, peer, crate::vat_protocol(SERVICE).unwrap()).await;
            let (_, unrelated) = crate::graft::terminal_test_signer(fixed.clone());
            assert!(login(&command, &unrelated).await.unwrap().is_none());
            let _ = denied.shutdown_and_join().await.unwrap();
            // Application vats still require the application signing domain.
            let (mut denied, command) =
                open_terminal(&mut dial, peer, crate::vat_protocol(SERVICE).unwrap()).await;
            let mut request = command.login_request();
            request.get().set_signer(signer());
            let response = request.send().promise.await.unwrap();
            assert_eq!(
                response.get().unwrap().get_status().unwrap(),
                auth_capnp::LoginStatus::InvalidProof
            );
            assert!(!response.get().unwrap().has_session());
            let _ = denied.shutdown_and_join().await.unwrap();
            let (mut command, session) = connect(&mut dial, peer, &command_signer).await.unwrap();
            session.graft_request().send().promise.await.unwrap();
            command.shutdown_and_join().await.unwrap().unwrap();
            while network.vat_usage() != (0, 0) {
                tokio::task::yield_now().await;
            }
            let (first, original) = open_terminal(&mut dial, peer, protocol.clone()).await;
            let session = login(&original, &signer())
                .await
                .unwrap()
                .expect("login granted");
            session.graft_request().send().promise.await.unwrap();
            assert!(login(&original, &signer()).await.unwrap().is_none());
            let (second, fresh) = open_terminal(&mut dial, peer, protocol.clone()).await;
            assert!(login(&fresh, &signer()).await.unwrap().is_some());
            assert_eq!(network.vat_usage(), (0, 2));
            let (_excess, excess) = open_terminal(&mut dial, peer, protocol.clone()).await;
            assert_eq!(
                login(&excess, &signer())
                    .await
                    .err()
                    .expect("at capacity")
                    .kind,
                capnp::ErrorKind::Disconnected
            );

            tx.send_modify(|epoch| epoch.seq += 1);
            let _ = first.await.unwrap();
            let _ = second.await.unwrap();
            owner.shutdown().await.unwrap();
            assert_eq!(network.vat_usage(), (0, 0));
            assert!(bind(0).is_err());
            let (successor, ready) = bind(1).unwrap();
            ready.kernel_ready().unwrap();
            let (pending, _terminal) = open_terminal(&mut dial, peer, protocol.clone()).await;
            while network.vat_usage().1 == 0 {
                tokio::task::yield_now().await;
            }
            // The final value stays authoritative after the sender closes,
            // just as it does for EpochGuard::fixed.
            drop(tx);
            let (fixed_rpc, terminal) = open_terminal(&mut dial, peer, protocol).await;
            assert!(login(&terminal, &signer()).await.unwrap().is_some());
            assert_eq!(network.vat_usage(), (0, 2));
            successor.shutdown().await.unwrap();
            let _ = fixed_rpc.await.unwrap();
            assert_eq!(network.vat_usage(), (0, 0));
            let _ = pending.await.unwrap();
        }),
    )
    .await
    .expect("user Terminal replacement completes");
}

#[tokio::test]
async fn cancellation_and_disconnect_discard_pending_issuance() {
    use authority::{ExecutionAttempt, ExecutionIssuer, PendingExecution, RegisteredPolicy};
    use std::{
        cell::{Cell, OnceCell},
        rc::Rc,
        task::Poll,
    };
    use system_capnp::execution_offer;
    use tokio::sync::{mpsc, oneshot};

    #[derive(Default)]
    struct Reply {
        ready: Cell<bool>,
        waker: Cell<Option<std::task::Waker>>,
    }
    type Staged = (oneshot::Receiver<authority::UserId>, Rc<Reply>);
    struct Issuer(EpochGuard, mpsc::UnboundedSender<Staged>);
    struct Offer(PendingExecution, mpsc::UnboundedSender<Staged>);
    impl ExecutionIssuer for Issuer {
        fn begin(&self) -> capnp::Result<ExecutionAttempt> {
            Ok(ExecutionAttempt::new(self.0.clone(), |pending| {
                capnp_rpc::new_client(Offer(pending, self.1.clone()))
            }))
        }
    }
    impl execution_offer::Server for Offer {
        async fn runtime(
            self: Rc<Self>,
            _: execution_offer::RuntimeParams,
            _: execution_offer::RuntimeResults,
        ) -> capnp::Result<()> {
            let (activate, activated) = oneshot::channel();
            self.0.stage(move |user| {
                let _ = activate.send(user);
            })?;
            let reply = Rc::new(Reply::default());
            self.1.send((activated, reply.clone())).unwrap();
            std::future::poll_fn(|cx| {
                if reply.ready.get() {
                    Poll::Ready(Ok(()))
                } else {
                    reply.waker.set(Some(cx.waker().clone()));
                    Poll::Pending
                }
            })
            .await
        }
    }

    // The policy timeout is five seconds. Require cancellation before then.
    tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::LocalSet::new().run_until(async {
            let (server, mut dial, peer) = connected_controls().await;
            let guard = EpochGuard::fixed(Epoch::zero());
            let gate = Arc::new(
                authority::KernelReadyGate::new(guard.receiver.clone()).for_generation(0, true),
            );
            let network = NetworkState::from_peer_id(peer.to_bytes());
            let slot = Rc::new(OnceCell::new());
            let owner = network
                .bind_user_terminal(server, guard.clone(), gate.clone(), slot.clone())
                .unwrap();
            let credential = libp2p::identity::Keypair::generate_ed25519();
            let (entered, mut attempts) = mpsc::unbounded_channel();
            gate.bind_generation(0);
            gate.begin_registration().unwrap();
            gate.register_policy(
                &slot,
                RegisteredPolicy {
                    policy: capnp_rpc::new_client(Policy {
                        key: credential.public().try_into_ed25519().unwrap().to_bytes(),
                        session: authority::membrane_client(guard.receiver.clone(), b"test"),
                    }),
                    issuer: Some(Rc::new(Issuer(guard, entered))),
                },
            )
            .unwrap();
            gate.kernel_ready().unwrap();
            let protocol = libp2p::StreamProtocol::new(crate::user_terminal::PROTOCOL);
            let start = |terminal: &Terminal| {
                let mut request = terminal.login_request();
                request
                    .get()
                    .set_signer(authority::user_terminal_signer(&peer, credential.clone()));
                request.send().promise
            };
            let (mut driver, terminal) = open_terminal(&mut dial, peer, protocol.clone()).await;
            for (disconnect, ready_on_cancel) in [(false, false), (false, true), (true, false)] {
                let response = start(&terminal);
                let (activated, reply) = attempts.recv().await.unwrap();
                // Do not wake the policy. The incoming Finish schedules the
                // next poll, which may find a ready policy and cancellation.
                reply.ready.set(ready_on_cancel);
                if disconnect {
                    // Keep the response alive until the peer has disconnected.
                    let _ = driver.shutdown_and_join().await.unwrap();
                    assert!(response.await.is_err());
                } else {
                    // Cancel only the RPC. The next login reuses this connection.
                    drop(response);
                }
                assert!(
                    activated.await.is_err(),
                    "activated on cancellation (ready = {ready_on_cancel})"
                );
            }

            // Finish for the first question must leave the second question
            // eligible to commit on the same single-use Terminal.
            let (mut driver, terminal) = open_terminal(&mut dial, peer, protocol).await;
            let first = start(&terminal);
            let (cancelled, first_reply) = attempts.recv().await.unwrap();
            let second = start(&terminal);
            let (committed, second_reply) = attempts.recv().await.unwrap();
            first_reply.ready.set(true);
            drop(first);
            assert!(cancelled.await.is_err());
            second_reply.ready.set(true);
            second_reply.waker.take().unwrap().wake();
            let response = second.await.unwrap();
            assert_eq!(
                response.get().unwrap().get_status().unwrap(),
                auth_capnp::LoginStatus::Granted
            );
            assert!(response.get().unwrap().has_session());
            committed.await.unwrap();
            let _ = driver.shutdown_and_join().await.unwrap();
            owner.shutdown().await.unwrap();
            assert_eq!(network.vat_usage(), (0, 0));
        }),
    )
    .await
    .unwrap();
}
