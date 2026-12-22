use super::*;
use crate::{
    call_failure_code, get_extra, membrane_client, system_capnp::membrane, CallFailureCode,
    EpochGuard, InMemoryUsers,
};
use call_guard::{membrane_with_guarded_handoff, Allowlist};
use capnp::traits::HasTypeId;

type Terminal = auth_capnp::terminal::Client<membrane::Owned>;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn credential(seed: u8) -> libp2p_identity::Keypair {
    libp2p_identity::Keypair::ed25519_from_bytes([seed; 32]).unwrap()
}

pub(super) fn host() -> libp2p_identity::PeerId {
    credential(77).public().to_peer_id()
}

fn user(seed: u8) -> UserId {
    UserId::from_public_key(&key(seed).verifying_key()).unwrap()
}

fn snapshot(entries: &[(u8, UserId)]) -> Result<InMemoryUsers, AuthorizationError> {
    InMemoryUsers::new(
        entries
            .iter()
            .map(|&(seed, id)| (key(seed).verifying_key(), id)),
    )
}

#[test]
fn ambiguous_or_weak_credentials_fail_closed() {
    let alice = user(1);
    assert!(snapshot(&[(3, alice), (3, user(2))]).is_err());
    assert!(snapshot(&[(3, alice), (3, alice)]).is_err());
    assert!(InMemoryUsers::new([(VerifyingKey::from_bytes(&[0; 32]).unwrap(), alice)]).is_err());
}

struct Session(&'static str);

impl membrane::Server for Session {
    async fn graft(
        self: CapRc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let leaf: leaf::Client = capnp_rpc::new_client(LeafServer(self.0));
        let mut grant = results.get();
        grant.set_peer_id(b"same-host");
        let mut extra = grant.init_extras(1).get(0);
        extra.set_name("service");
        extra.init_cap().set_as_capability(leaf.client.hook);
        Ok(())
    }
}

fn guard(receiver: &watch::Receiver<Epoch>) -> EpochGuard {
    EpochGuard {
        issued_seq: receiver.borrow().seq,
        receiver: receiver.clone(),
    }
}

fn terminal(
    peer: libp2p_identity::PeerId,
    receiver: &watch::Receiver<Epoch>,
    users: InMemoryUsers,
    grants: Vec<(UserId, &'static str)>,
) -> Terminal {
    capnp_rpc::new_client(TerminalServer::with_user_policy(
        peer,
        guard(receiver),
        membrane_client(receiver.clone(), b"unused-template"),
        move |identity, _| {
            let result = users.authorize(&identity, |user_id| {
                let (_, service) = grants
                    .iter()
                    .find(|(id, _)| *id == user_id)
                    .ok_or_else(|| AuthorizationError::Denied("no grant".into()))?;
                let session: membrane::Client = capnp_rpc::new_client(Session(service));
                let methods = Allowlist::new()
                    .allow(membrane::Client::TYPE_ID, 0)
                    .allow(leaf::Client::TYPE_ID, 0);
                Ok(membrane_with_guarded_handoff(session, Rc::new(methods)))
            });
            std::future::ready(result)
        },
    ))
}

async fn login(terminal: &Terminal, seed: u8) -> Result<membrane::Client, auth_capnp::LoginStatus> {
    login_with(
        terminal,
        crate::user_terminal_signer(&host(), credential(seed)),
    )
    .await
}

async fn login_with(
    terminal: &Terminal,
    signer: auth_capnp::signer::Client,
) -> Result<membrane::Client, auth_capnp::LoginStatus> {
    let mut request = terminal.login_request();
    request.get().set_signer(signer);
    let response = request.send().promise.await.unwrap();
    let result = response.get().unwrap();
    let status = result.get_status().unwrap();
    if status == auth_capnp::LoginStatus::Granted {
        Ok(result.get_session().unwrap())
    } else {
        assert!(!result.has_session());
        Err(status)
    }
}

#[derive(Clone, Copy, Debug)]
enum InvalidProof {
    Host,
    Service,
    Application,
    DomainOnly,
    PayloadTypeOnly,
    Nonce,
    Epoch,
    TrailingByte,
    Malformed,
}

impl auth_capnp::signer::Server for InvalidProof {
    async fn sign(
        self: CapRc<Self>,
        params: auth_capnp::signer::SignParams,
        mut results: auth_capnp::signer::SignResults,
    ) -> capnp::Result<()> {
        let challenge = params.get()?;
        let expected = crate::user_terminal_domain(&host());
        let application = SigningDomain::terminal_membrane();
        let domain = match *self {
            Self::Host => crate::user_terminal_domain(&credential(78).public().to_peer_id()),
            Self::Service => SigningDomain::new(format!(
                "ww-user-login/ww/0.2.0/other/peer/{}",
                hex::encode(host().to_bytes())
            )),
            Self::Application | Self::DomainOnly => application.clone(),
            Self::Malformed => {
                results.get().set_sig(b"invalid");
                return Ok(());
            }
            _ => expected.clone(),
        };
        let payload_type = match *self {
            Self::DomainOnly => expected.payload_type(),
            Self::PayloadTypeOnly => application.payload_type(),
            _ => domain.payload_type(),
        };
        let mut payload = [
            challenge.get_nonce().to_be_bytes(),
            challenge.get_epoch_seq().to_be_bytes(),
        ]
        .concat();
        match *self {
            Self::Nonce => payload[0] ^= 1,
            Self::Epoch => payload[8] ^= 1,
            Self::TrailingByte => payload.push(0),
            _ => {}
        }
        let proof = SignedEnvelope::new(
            &credential(3),
            domain.as_str().into(),
            payload_type.to_vec(),
            payload,
        )
        .unwrap();
        results.get().set_sig(&proof.into_protobuf_encoding());
        Ok(())
    }
}

#[tokio::test]
async fn invalid_user_proofs_never_reach_policy() {
    use InvalidProof::*;

    let (_tx, rx) = watch::channel(test_epoch(42));
    let terminal: Terminal = capnp_rpc::new_client(TerminalServer::with_user_policy(
        host(),
        guard(&rx),
        membrane_client(rx.clone(), b"unused"),
        |_, _| async { panic!("invalid proof reached policy") },
    ));
    for case in [
        Host,
        Service,
        Application,
        DomainOnly,
        PayloadTypeOnly,
        Nonce,
        Epoch,
        TrailingByte,
        Malformed,
    ] {
        assert_eq!(
            login_with(&terminal, capnp_rpc::new_client(case))
                .await
                .err(),
            Some(auth_capnp::LoginStatus::InvalidProof),
            "{case:?}"
        );
    }
}

async fn service(session: &membrane::Client, expected: &str) -> leaf::Client {
    let response = session.graft_request().send().promise.await.unwrap();
    let grant = response.get().unwrap();
    assert_eq!(grant.get_peer_id().unwrap(), b"same-host");
    let leaf: leaf::Client = get_extra(&grant.get_extras().unwrap(), "service").unwrap();
    let result = leaf.read_request().send().promise.await.unwrap();
    assert_eq!(
        result.get().unwrap().get_value().unwrap().to_str().unwrap(),
        expected
    );
    let error = leaf.write_request().send().promise.await.err().unwrap();
    assert_eq!(
        call_failure_code(&error),
        Some(CallFailureCode::PermissionDenied)
    );
    leaf
}

#[tokio::test]
async fn rotation_preserves_user_and_retires_old_sessions() {
    use auth_capnp::LoginStatus::{Denied, StaleEpoch};

    tokio::task::LocalSet::new()
        .run_until(async {
            let (tx, rx) = watch::channel(test_epoch(1));
            let (alice, bob) = (user(1), user(2));
            let grants = vec![(alice, "alice"), (bob, "bob")];
            let first = terminal(
                host(),
                &rx,
                snapshot(&[(3, alice), (4, alice), (5, bob)]).unwrap(),
                grants.clone(),
            );
            let session = login(&first, 3).await.unwrap();
            let delegated = service(&session, "alice").await;
            service(&login(&first, 4).await.unwrap(), "alice").await;
            service(&login(&first, 5).await.unwrap(), "bob").await;
            // The identity key has no implicit login authority.
            assert_eq!(login(&first, 1).await.err(), Some(Denied));
            assert_eq!(login(&first, 6).await.err(), Some(Denied));

            tx.send_replace(test_epoch(2));
            assert_eq!(login(&first, 3).await.err(), Some(StaleEpoch));
            let expired = session.graft_request().send().promise.await.err().unwrap();
            assert_eq!(
                call_failure_code(&expired),
                Some(CallFailureCode::StaleEpoch)
            );
            let expired = delegated.read_request().send().promise.await.err().unwrap();
            assert_eq!(
                call_failure_code(&expired),
                Some(CallFailureCode::StaleEpoch)
            );

            let next = terminal(
                host(),
                &rx,
                snapshot(&[(6, alice), (4, alice), (5, bob)]).unwrap(),
                grants,
            );
            assert_eq!(login(&next, 3).await.err(), Some(Denied));
            service(&login(&next, 6).await.unwrap(), "alice").await;
            service(&login(&next, 4).await.unwrap(), "alice").await;
        })
        .await;
}

#[tokio::test]
async fn hosts_choose_grants_independently_for_the_same_user() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let alice = user(1);
            let users = || snapshot(&[(1, alice)]).unwrap();
            let (_tx, rx) = watch::channel(test_epoch(1));
            let (_other_tx, other) = watch::channel(test_epoch(1));
            let remote = credential(78).public().to_peer_id();
            let first = terminal(host(), &rx, users(), vec![(alice, "local")]);
            let second = terminal(remote, &other, users(), vec![]);
            service(&login(&first, 1).await.unwrap(), "local").await;
            // Same principal and epoch. Only the correctly addressed proof
            // reaches the second Host's grant decision.
            assert_eq!(
                login(&second, 1).await.err(),
                Some(auth_capnp::LoginStatus::InvalidProof)
            );
            let signer = crate::user_terminal_signer(&remote, credential(1));
            assert_eq!(
                login_with(&second, signer).await.err(),
                Some(auth_capnp::LoginStatus::Denied)
            );
        })
        .await;
}

#[tokio::test]
async fn epoch_change_during_user_lookup_blocks_commit() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (tx, rx) = watch::channel(test_epoch(1));
            let users = snapshot(&[(3, user(1))]).unwrap();
            let terminal = capnp_rpc::new_client(TerminalServer::with_user_policy(
                host(),
                guard(&rx),
                membrane_client(rx.clone(), b"first"),
                move |identity, template| {
                    let grant = users.authorize(&identity, |_| Ok(template.into_session()));
                    let tx = tx.clone();
                    async move {
                        tokio::task::yield_now().await;
                        tx.send_replace(test_epoch(2));
                        grant
                    }
                },
            ));
            assert_eq!(
                login(&terminal, 3).await.err(),
                Some(auth_capnp::LoginStatus::StaleEpoch)
            );
        })
        .await;
}

#[tokio::test]
async fn trusted_grant_keeps_user_until_commit_without_changing_fixed_sessions() {
    let (alice, bob) = (user(1), user(2));
    let users = snapshot(&[(3, alice), (4, alice), (5, bob)]).unwrap();
    let (_tx, rx) = watch::channel(test_epoch(1));
    let session = membrane_client(rx.clone(), b"host");
    let server = TerminalServer::with_user_policy(
        host(),
        guard(&rx),
        session.clone(),
        move |identity, template| {
            std::future::ready(users.authorize(&identity, |_| Ok(template.into_session())))
        },
    );
    for (seed, expected) in [(3, alice), (4, alice), (5, bob)] {
        let identity = AuthenticatedIdentity {
            verifying_key: key(seed).verifying_key(),
        };
        let grant = server
            .policy
            .authorize(identity, server.template.clone())
            .await
            .unwrap();
        assert_eq!(grant.user_id(), Some(expected));
    }
    let fixed = SessionGrant::<membrane::Owned>::new(session);
    assert_eq!(fixed.user_id(), None);
}

#[tokio::test]
async fn caller_supplied_method_policy_cannot_bind_a_user() {
    // Authority.guard and VatListener.serveAuthenticated both compile this
    // wire type. Even a profile named after a user is just a method selector.
    let credential = key(3).verifying_key();
    let name = hex::encode(user(1).to_bytes());
    let mut message = capnp::message::Builder::new_default();
    let mut policy = message.init_root::<auth_capnp::authority_policy::Builder>();
    let mut profile = policy.reborrow().init_profiles(1).get(0);
    profile.set_name(&name);
    let mut method = profile.init_methods(1).get(0);
    method.set_interface_id(membrane::Client::TYPE_ID);
    method.set_ordinal(0);
    let mut recipient = policy.reborrow().init_recipients(1).get(0);
    recipient.set_verifying_key(credential.as_bytes());
    recipient.set_profile(&name);

    let (_tx, rx) = watch::channel(test_epoch(1));
    let policy =
        crate::KeyMethodAuthorization::from_policy(rx.clone(), policy.into_reader()).unwrap();
    let session = auth_capnp::opaque_session::Client {
        client: membrane_client(rx, b"host").client,
    };
    let grant = policy
        .authorize(
            AuthenticatedIdentity {
                verifying_key: credential,
            },
            SessionTemplate::new(session),
        )
        .await
        .unwrap();
    assert_eq!(grant.user_id(), None);
}

#[tokio::test]
async fn asynchronous_policy_can_supply_a_live_session_without_a_profile() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (_tx, rx) = watch::channel(test_epoch(1));
            let online = Cell::new(true);
            let terminal = capnp_rpc::new_client(TerminalServer::with_user_policy(
                host(),
                guard(&rx),
                membrane_client(rx.clone(), b"unused-template"),
                move |identity, _| {
                    let available = online.replace(false);
                    async move {
                        tokio::task::yield_now().await;
                        assert_eq!(identity.verifying_key(), &key(3).verifying_key());
                        if !available {
                            return Err(AuthorizationError::BackendUnavailable("offline".into()));
                        }
                        Ok(crate::UserGrant {
                            user_id: user(1),
                            session: capnp_rpc::new_client(Session("live")),
                        })
                    }
                },
            ));

            let session = login(&terminal, 3).await.unwrap();
            let response = session.graft_request().send().promise.await.unwrap();
            let extras = response.get().unwrap().get_extras().unwrap();
            let service: leaf::Client = get_extra(&extras, "service").unwrap();
            let result = service.read_request().send().promise.await.unwrap();
            assert_eq!(
                result.get().unwrap().get_value().unwrap().to_str().unwrap(),
                "live"
            );
            assert_eq!(
                login(&terminal, 3).await.err(),
                Some(auth_capnp::LoginStatus::BackendUnavailable)
            );
        })
        .await;
}

mod issuance;

mod policy_cell {
    use super::*;
    use crate::system_capnp::auth_policy;

    pub(super) enum Reply {
        PauseFirst(Rc<tokio::sync::Notify>, Rc<tokio::sync::Notify>, Cell<bool>),
        Denied,
        DefaultDecision,
        MissingDecision,
        MissingId,
        InvalidId,
        MissingSession,
        Disconnected,
        Pending,
        Advance(watch::Sender<Epoch>),
        Granted,
    }

    impl auth_policy::Server for Reply {
        async fn authorize(
            self: CapRc<Self>,
            params: auth_policy::AuthorizeParams,
            mut results: auth_policy::AuthorizeResults,
        ) -> capnp::Result<()> {
            assert_eq!(
                params.get()?.get_verifying_key()?,
                key(3).verifying_key().as_bytes()
            );
            match &*self {
                Self::PauseFirst(entered, resume, first) if first.replace(false) => {
                    assert!(params.get()?.has_execution());
                    entered.notify_one();
                    resume.notified().await;
                }
                Self::Denied => {
                    results.get().init_decision().set_denied(());
                    return Ok(());
                }
                Self::DefaultDecision => {
                    results.get().init_decision();
                    return Ok(());
                }
                Self::MissingDecision => return Ok(()),
                Self::Disconnected => return Err(Error::disconnected("policy offline".into())),
                Self::Pending => return std::future::pending().await,
                Self::Advance(tx) => {
                    tokio::task::yield_now().await;
                    tx.send_replace(test_epoch(2));
                }
                _ => {}
            }
            let mut grant = results.get().init_decision().init_granted();
            if !matches!(*self, Self::MissingId) {
                let mut bytes = user(1).to_bytes();
                if matches!(*self, Self::InvalidId) {
                    bytes[2] ^= 1;
                }
                grant.reborrow().init_user_id().set_bytes(&bytes);
            }
            if !matches!(*self, Self::MissingSession) {
                grant.set_session(capnp_rpc::new_client(Session("issued")));
            }
            Ok(())
        }
    }

    fn server(rx: &watch::Receiver<Epoch>, reply: Reply) -> TerminalServer<membrane::Owned> {
        TerminalServer::with_policy_cell(host(), guard(rx), capnp_rpc::new_client(reply))
    }

    #[tokio::test(start_paused = true)]
    async fn rejects_incomplete_or_unavailable_decisions() {
        use auth_capnp::LoginStatus::{BackendUnavailable, Denied, TimedOut};
        tokio::task::LocalSet::new()
            .run_until(async {
                let (_tx, rx) = watch::channel(test_epoch(1));
                for (reply, expected) in [
                    (Reply::Denied, Denied),
                    (Reply::DefaultDecision, Denied),
                    (Reply::MissingDecision, BackendUnavailable),
                    (Reply::MissingId, BackendUnavailable),
                    (Reply::InvalidId, BackendUnavailable),
                    (Reply::MissingSession, BackendUnavailable),
                    (Reply::Disconnected, BackendUnavailable),
                    (Reply::Pending, TimedOut),
                ] {
                    let terminal = capnp_rpc::new_client(server(&rx, reply));
                    assert_eq!(login(&terminal, 3).await.err(), Some(expected));
                }
            })
            .await;
    }

    #[tokio::test]
    async fn epoch_change_during_rpc_blocks_commit() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (tx, rx) = watch::channel(test_epoch(1));
                let terminal = capnp_rpc::new_client(server(&rx, Reply::Advance(tx)));
                assert_eq!(
                    login(&terminal, 3).await.err(),
                    Some(auth_capnp::LoginStatus::StaleEpoch)
                );
            })
            .await;
    }

    #[tokio::test]
    async fn binds_the_returned_user_and_guards_the_issued_session() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let (tx, rx) = watch::channel(test_epoch(1));
                let server = server(&rx, Reply::Granted);
                let identity = AuthenticatedIdentity {
                    verifying_key: key(3).verifying_key(),
                };
                let grant = server
                    .policy
                    .authorize(identity, server.template.clone())
                    .await
                    .unwrap();
                assert_eq!(grant.user_id(), Some(user(1)));

                let terminal = capnp_rpc::new_client(server);
                let session = login(&terminal, 3).await.unwrap();
                let response = session.graft_request().send().promise.await.unwrap();
                let leaf: leaf::Client =
                    get_extra(&response.get().unwrap().get_extras().unwrap(), "service").unwrap();
                let value = leaf.read_request().send().promise.await.unwrap();
                assert_eq!(
                    value.get().unwrap().get_value().unwrap().to_str().unwrap(),
                    "issued"
                );
                tx.send_replace(test_epoch(2));
                let error = leaf.read_request().send().promise.await.err().unwrap();
                assert_eq!(call_failure_code(&error), Some(CallFailureCode::StaleEpoch));
            })
            .await;
    }
}
