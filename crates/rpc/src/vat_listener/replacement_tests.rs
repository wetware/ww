use super::*;
use crate::{managed_rpc::ManagedRpc, tracing_tests::memory_swarm, NetworkState};
use authority::Epoch;
use capnp::traits::HasTypeId;
use libp2p::swarm::SwarmEvent;
use tokio::sync::watch;

const SERVICE: &str = "epoch-replacement";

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

async fn connect(
    client: &mut libp2p_stream::Control,
    peer: libp2p::PeerId,
    signer: &auth_capnp::signer::Client,
) -> capnp::Result<(ManagedRpc, system_capnp::membrane::Client)> {
    let stream = client
        .open_stream(peer, crate::vat_protocol(SERVICE).unwrap())
        .await
        .unwrap();
    let (reader, writer) = stream.split();
    let network = VatNetwork::new(reader, writer, Side::Client, Default::default());
    let mut rpc = RpcSystem::new(Box::new(network), None);
    let terminal: auth_capnp::terminal::Client<system_capnp::membrane::Owned> =
        rpc.bootstrap(Side::Server);
    let owner = ManagedRpc::spawn(rpc);
    let mut login = terminal.login_request();
    login.get().set_signer(signer.clone());
    let reply = login.send().promise.await?;
    let result = reply.get()?;
    assert_eq!(
        result.get_status().unwrap(),
        auth_capnp::LoginStatus::Granted
    );
    Ok((owner, result.get_session()?))
}

#[tokio::test]
async fn replacement_counts_live_session_until_teardown() {
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(async {
            let mut server = memory_swarm();
            let peer = *server.local_peer_id();
            let mut server_control = server.behaviour().new_control();
            server.listen_on("/memory/0".parse().unwrap()).unwrap();
            let address = loop {
                if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
                    break address;
                }
            };
            let mut client = memory_swarm();
            let mut dial = client.behaviour().new_control();
            client.dial(address).unwrap();
            tokio::task::spawn_local(async move { while server.next().await.is_some() {} });
            while !matches!(
                client.select_next_some().await,
                SwarmEvent::ConnectionEstablished { .. }
            ) {}
            tokio::task::spawn_local(async move { while client.next().await.is_some() {} });

            let network = NetworkState {
                vat_budget: ConnectionBudget::new(1).unwrap(),
                ..NetworkState::new()
            };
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
            assert_eq!(network.vat_budget.active(), 1);
            let rejected = connect(&mut dial, peer, &signer)
                .await
                .err()
                .expect("replacement must refuse the stream while the budget is full");
            assert_eq!(rejected.kind, capnp::ErrorKind::Disconnected);

            original.shutdown_and_join().await.unwrap().unwrap();
            while network.vat_budget.active() != 0 {
                tokio::task::yield_now().await;
            }
            let (mut current, session) = connect(&mut dial, peer, &signer).await.unwrap();
            session.graft_request().send().promise.await.unwrap();
            current.shutdown_and_join().await.unwrap().unwrap();
        }),
    )
    .await
    .expect("replacement and teardown complete");
}
