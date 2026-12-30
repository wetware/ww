//! Explicit deployer-side construction of policy-bound Terminal capabilities.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::rc::Rc;

use auth::SigningDomain;
use call_guard::{
    membrane_with_guarded_handoff, Allowlist, GuardedPolicy, MethodKey, MethodProfile, Policy,
    RevocationGuard,
};
use capnp::capability::{FromClientHook, Promise};
use capnp_rpc::pry;

use crate::auth_capnp;
use crate::{
    AuthPolicy, AuthenticatedIdentity, AuthorizationError, Epoch, EpochGuard, LocalPolicyFuture,
    SessionGrant, SessionTemplate, TerminalServer,
};
use tokio::sync::watch;

/// Restrict one executor and its descendants before placing it in a session.
///
/// A recipient profile applies to the whole session. When two grants use the
/// same interface with different permissions, build each grant independently
/// and combine only the returned method keys for the outer recipient profile.
/// Export only the returned client. Its recursive guard survives handoff to
/// listeners, pipelined calls and subsequent derivations.
///
/// Omit permissions with an empty profile. Other interfaces (including guest
/// bootstrap interfaces) remain inaccessible through this grant.
#[must_use]
pub fn guard_executor<C: FromClientHook>(
    client: C,
    executor: MethodProfile<C>,
    process: MethodProfile<crate::system_capnp::process::Client>,
    stream: MethodProfile<crate::system_capnp::byte_stream::Client>,
) -> (C, Vec<MethodKey>) {
    let mut keys = executor.method_keys();
    keys.extend(process.method_keys());
    keys.extend(stream.method_keys());
    let policy = method_allowlist(&keys);
    (membrane_with_guarded_handoff(client, Rc::new(policy)), keys)
}

fn method_allowlist<'a>(keys: impl IntoIterator<Item = &'a MethodKey>) -> Allowlist {
    keys.into_iter().fold(Allowlist::new(), |policy, method| {
        policy.allow(method.interface_id, method.method_id)
    })
}

type RecipientMethods = (String, Rc<HashSet<MethodKey>>);
type CompiledPolicy = HashMap<[u8; 32], RecipientMethods>;

#[derive(Clone)]
struct Binding {
    profile_name: Rc<str>,
    methods: Rc<HashSet<MethodKey>>,
    revocation: Rc<RevocationGuard>,
}

/// A compiled map from verified signing keys to method-level authority.
///
/// This is the production-baseline map policy. It is intentionally narrower
/// than a general policy language: it does not inspect method arguments or
/// infer identity from the transport peer.
#[derive(Clone)]
pub struct KeyMethodAuthorization {
    bindings: Rc<RefCell<HashMap<[u8; 32], Binding>>>,
    epoch_rx: watch::Receiver<Epoch>,
}

impl KeyMethodAuthorization {
    /// Compile the wire policy used by trusted publication configuration.
    pub fn from_policy(
        epoch_rx: watch::Receiver<Epoch>,
        policy: auth_capnp::authority_policy::Reader<'_>,
    ) -> Result<Self, PolicyCompileError> {
        let bindings = compile_policy(policy)?;
        Ok(Self::from_shared(
            epoch_rx,
            bindings
                .into_iter()
                .map(|(key, (profile_name, methods))| (key, profile_name, methods)),
        ))
    }

    pub fn new(
        epoch_rx: watch::Receiver<Epoch>,
        bindings: impl IntoIterator<Item = ([u8; 32], String, HashSet<MethodKey>)>,
    ) -> Self {
        Self::from_shared(
            epoch_rx,
            bindings
                .into_iter()
                .map(|(key, profile_name, methods)| (key, profile_name, Rc::new(methods))),
        )
    }

    fn from_shared(
        epoch_rx: watch::Receiver<Epoch>,
        bindings: impl IntoIterator<Item = ([u8; 32], String, Rc<HashSet<MethodKey>>)>,
    ) -> Self {
        let bindings = bindings
            .into_iter()
            .map(|(key, profile_name, methods)| {
                (
                    key,
                    Binding {
                        profile_name: profile_name.into(),
                        methods,
                        revocation: RevocationGuard::new(),
                    },
                )
            })
            .collect();
        Self {
            bindings: Rc::new(RefCell::new(bindings)),
            epoch_rx,
        }
    }

    pub fn revoke(&self, key: &[u8; 32]) -> bool {
        let binding = self.bindings.borrow_mut().remove(key);
        if let Some(binding) = binding {
            binding.revocation.revoke();
            true
        } else {
            false
        }
    }
}

impl AuthPolicy<auth_capnp::opaque_session::Owned> for KeyMethodAuthorization {
    fn authorize<'a>(
        &'a self,
        identity: AuthenticatedIdentity,
        template: SessionTemplate<auth_capnp::opaque_session::Owned>,
    ) -> LocalPolicyFuture<
        'a,
        Result<SessionGrant<auth_capnp::opaque_session::Owned>, AuthorizationError>,
    > {
        let key = identity.verifying_key_bytes();
        let binding = self.bindings.borrow().get(&key).cloned();
        let epoch_rx = self.epoch_rx.clone();
        Box::pin(async move {
            let binding = binding.ok_or_else(|| {
                tracing::warn!(
                    recipient_key = %hex::encode(key),
                    "Terminal login denied: no authority profile"
                );
                AuthorizationError::Denied("signing key has no authority profile".into())
            })?;
            tracing::info!(
                recipient_key = %hex::encode(key),
                profile = %binding.profile_name,
                method_count = binding.methods.len(),
                "Terminal authority profile issued"
            );
            let allowlist = method_allowlist(binding.methods.iter());
            let issued_seq = epoch_rx.borrow().seq;
            let guarded = GuardedPolicy::new(Box::new(allowlist))
                .with_guard(Rc::new(EpochGuard {
                    issued_seq,
                    receiver: epoch_rx,
                }))
                .with_guard(binding.revocation);
            let session = membrane_with_guarded_handoff(
                template.into_session(),
                Rc::new(guarded) as Rc<dyn Policy>,
            );
            Ok(SessionGrant::new(session))
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyCompileError {
    EmptyProfileName,
    DuplicateProfile(String),
    EmptyProfile(String),
    NoRecipients,
    InvalidKeyLength { length: usize },
    DuplicateRecipient([u8; 32]),
    UnknownProfile(String),
    Malformed(String),
}

impl fmt::Display for PolicyCompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyProfileName => formatter.write_str("profile name must not be empty"),
            Self::DuplicateProfile(name) => write!(formatter, "duplicate profile '{name}'"),
            Self::EmptyProfile(name) => write!(formatter, "profile '{name}' has no methods"),
            Self::NoRecipients => formatter.write_str("policy has no recipients"),
            Self::InvalidKeyLength { length } => {
                write!(
                    formatter,
                    "recipient verifying key must be 32 bytes, got {length}"
                )
            }
            Self::DuplicateRecipient(key) => {
                write!(formatter, "duplicate recipient {}", hex::encode(key))
            }
            Self::UnknownProfile(name) => write!(formatter, "unknown profile '{name}'"),
            Self::Malformed(detail) => write!(formatter, "malformed policy: {detail}"),
        }
    }
}

impl std::error::Error for PolicyCompileError {}

fn malformed(error: impl fmt::Display) -> PolicyCompileError {
    PolicyCompileError::Malformed(error.to_string())
}

fn compile_policy(
    policy: auth_capnp::authority_policy::Reader<'_>,
) -> Result<CompiledPolicy, PolicyCompileError> {
    let mut profiles = HashMap::<String, Rc<HashSet<MethodKey>>>::new();
    let profile_list = policy.get_profiles().map_err(malformed)?;
    for profile in profile_list {
        let name = profile
            .get_name()
            .map_err(malformed)?
            .to_str()
            .map_err(malformed)?
            .to_string();
        if name.is_empty() {
            return Err(PolicyCompileError::EmptyProfileName);
        }
        let mut methods = HashSet::new();
        let method_list = profile.get_methods().map_err(malformed)?;
        for method in method_list {
            methods.insert(MethodKey::new(
                method.get_interface_id(),
                method.get_ordinal(),
            ));
        }
        if methods.is_empty() {
            return Err(PolicyCompileError::EmptyProfile(name));
        }
        if profiles.insert(name.clone(), Rc::new(methods)).is_some() {
            return Err(PolicyCompileError::DuplicateProfile(name));
        }
    }

    let mut bindings = HashMap::new();
    let recipients = policy.get_recipients().map_err(malformed)?;
    if recipients.is_empty() {
        return Err(PolicyCompileError::NoRecipients);
    }
    for recipient in recipients {
        let raw_key = recipient.get_verifying_key().map_err(malformed)?;
        let key: [u8; 32] =
            raw_key
                .try_into()
                .map_err(|_| PolicyCompileError::InvalidKeyLength {
                    length: raw_key.len(),
                })?;
        let profile_name = recipient
            .get_profile()
            .map_err(malformed)?
            .to_str()
            .map_err(malformed)?
            .to_string();
        let methods = profiles
            .get(&profile_name)
            .cloned()
            .ok_or_else(|| PolicyCompileError::UnknownProfile(profile_name.clone()))?;
        if bindings
            .insert(key, (profile_name.clone(), methods))
            .is_some()
        {
            return Err(PolicyCompileError::DuplicateRecipient(key));
        }
    }
    Ok(bindings)
}

/// Trusted constructor that explicitly attaches one policy before publication.
pub struct AuthorityServer {
    guard: EpochGuard,
}

impl AuthorityServer {
    pub fn new(guard: EpochGuard) -> Self {
        Self { guard }
    }
}

#[allow(refining_impl_trait)]
impl auth_capnp::authority::Server for AuthorityServer {
    fn guard(
        self: capnp::capability::Rc<Self>,
        params: auth_capnp::authority::GuardParams,
        mut results: auth_capnp::authority::GuardResults,
    ) -> Promise<(), capnp::Error> {
        pry!(self.guard.check());
        let params = pry!(params.get());
        let session = pry!(params.get_session());
        let policy = pry!(params.get_policy());
        let authorization = pry!(KeyMethodAuthorization::from_policy(
            self.guard.receiver.clone(),
            policy
        )
        .map_err(|error| { capnp::Error::failed(format!("invalid authority policy: {error}")) }));
        let terminal: auth_capnp::terminal::Client<auth_capnp::opaque_session::Owned> =
            capnp_rpc::new_client(TerminalServer::with_policy(
                Box::new(authorization),
                session,
                SigningDomain::terminal_membrane(),
                self.guard.receiver.clone(),
            ));
        results.get().set_terminal(terminal);
        Promise::ok(())
    }
}

#[cfg(test)]
mod tests {
    mod mixed;

    use auth::SigningDomain;
    use call_guard::{call_failure_code, CallFailureCode};
    use capnp::capability::Promise;
    use capnp::traits::HasTypeId;
    use capnp_rpc::pry;
    use ed25519_dalek::SigningKey;
    use libp2p_core::SignedEnvelope;

    use super::*;
    use crate::{membrane_client, system_capnp};

    fn epoch(seq: u64) -> Epoch {
        Epoch {
            seq,
            head: format!("head-{seq}").into_bytes(),
            root: None,
        }
    }

    fn write_policy(
        mut policy: auth_capnp::authority_policy::Builder<'_>,
        key: &[u8],
        profile_name: &str,
        recipient_profile: &str,
    ) {
        let mut profiles = policy.reborrow().init_profiles(1);
        let mut profile = profiles.reborrow().get(0);
        profile.set_name(profile_name);
        let mut methods = profile.init_methods(1);
        let mut method = methods.reborrow().get(0);
        method.set_interface_id(system_capnp::membrane::Client::TYPE_ID);
        method.set_ordinal(0);

        let mut recipients = policy.init_recipients(1);
        let mut recipient = recipients.reborrow().get(0);
        recipient.set_verifying_key(key);
        recipient.set_profile(recipient_profile);
    }

    struct TestSigner {
        keypair: libp2p_identity::Keypair,
    }

    impl TestSigner {
        fn from_ed25519(key: &SigningKey) -> Self {
            let keypair =
                libp2p_identity::ed25519::Keypair::try_from_bytes(&mut key.to_keypair_bytes())
                    .expect("valid signing key");
            Self {
                keypair: keypair.into(),
            }
        }
    }

    #[allow(refining_impl_trait)]
    impl auth_capnp::signer::Server for TestSigner {
        fn sign(
            self: capnp::capability::Rc<Self>,
            params: auth_capnp::signer::SignParams,
            mut results: auth_capnp::signer::SignResults,
        ) -> Promise<(), capnp::Error> {
            let params = pry!(params.get());
            let domain = SigningDomain::terminal_membrane();
            let mut payload = Vec::with_capacity(16);
            payload.extend_from_slice(&params.get_nonce().to_be_bytes());
            payload.extend_from_slice(&params.get_epoch_seq().to_be_bytes());
            let envelope = pry!(SignedEnvelope::new(
                &self.keypair,
                domain.as_str().to_string(),
                domain.payload_type().to_vec(),
                payload,
            )
            .map_err(|error| capnp::Error::failed(format!("signing failed: {error}"))));
            results.get().set_sig(&envelope.into_protobuf_encoding());
            Promise::ok(())
        }
    }

    #[test]
    fn policy_compilation_rejects_unknown_profiles_and_bad_keys() {
        let mut message = capnp::message::Builder::new_default();
        let policy = message.init_root::<auth_capnp::authority_policy::Builder>();
        write_policy(policy, &[7; 32], "reader", "missing");
        let policy = message
            .get_root_as_reader::<auth_capnp::authority_policy::Reader>()
            .unwrap();
        assert_eq!(
            compile_policy(policy),
            Err(PolicyCompileError::UnknownProfile("missing".into()))
        );

        let mut message = capnp::message::Builder::new_default();
        let policy = message.init_root::<auth_capnp::authority_policy::Builder>();
        write_policy(policy, &[7; 31], "reader", "reader");
        let policy = message
            .get_root_as_reader::<auth_capnp::authority_policy::Reader>()
            .unwrap();
        assert_eq!(
            compile_policy(policy),
            Err(PolicyCompileError::InvalidKeyLength { length: 31 })
        );
    }

    fn serialized_policy() -> Vec<u8> {
        let mut message = capnp::message::Builder::new_default();
        write_policy(
            message.init_root::<auth_capnp::authority_policy::Builder>(),
            &[0xa5; 32],
            "selected-profile",
            "selected-profile",
        );
        capnp::serialize::write_message_to_words(&message)
    }

    fn truncate_before(mut message: Vec<u8>, payload: &[u8], occurrence: usize) -> Vec<u8> {
        assert_eq!(
            &message[0..4],
            &[0, 0, 0, 0],
            "helper assumes a single-segment message"
        );
        let offset = message
            .windows(payload.len())
            .enumerate()
            .filter_map(|(offset, candidate)| (candidate == payload).then_some(offset))
            .nth(occurrence)
            .expect("payload occurrence exists");
        assert_eq!(offset % 8, 0, "payload starts on a word boundary");
        assert!(offset >= 16, "truncation must leave at least one data word");
        let segment_words = u32::try_from(offset / 8 - 1).expect("segment length fits u32");
        message[4..8].copy_from_slice(&segment_words.to_le_bytes());
        message.truncate(offset);
        message
    }

    fn compile_serialized_policy(message: &[u8]) -> Result<CompiledPolicy, PolicyCompileError> {
        let mut input = message;
        let message = capnp::serialize::read_message_from_flat_slice(
            &mut input,
            capnp::message::ReaderOptions::new(),
        )
        .expect("truncated fixture must still parse as a Cap'n Proto message");
        let policy = message
            .get_root::<auth_capnp::authority_policy::Reader>()
            .expect("truncated fixture must still expose an authority-policy root");
        compile_policy(policy)
    }

    #[test]
    fn policy_compilation_reports_truncated_nested_fields_as_malformed() {
        let profile = b"selected-profile\0";
        let interface_id = system_capnp::membrane::Client::TYPE_ID.to_le_bytes();

        let cases = [
            (
                "profile name",
                truncate_before(serialized_policy(), profile, 0),
            ),
            (
                "profile methods",
                truncate_before(serialized_policy(), &interface_id, 0),
            ),
            (
                "recipient verifying key",
                truncate_before(serialized_policy(), &[0xa5; 32], 0),
            ),
            (
                "recipient profile",
                truncate_before(serialized_policy(), profile, 1),
            ),
        ];

        for (field, policy) in cases {
            assert!(
                matches!(
                    compile_serialized_policy(&policy),
                    Err(PolicyCompileError::Malformed(_))
                ),
                "truncated {field} should be reported as malformed"
            );
        }
    }

    #[test]
    fn compiled_policy_interns_large_profiles_across_recipients() {
        const METHOD_COUNT: u32 = 2_048;
        const RECIPIENT_COUNT: u32 = 128;

        fn recipient_key(index: u32) -> [u8; 32] {
            let mut key = [0u8; 32];
            key[..4].copy_from_slice(&index.to_be_bytes());
            key
        }

        let mut message = capnp::message::Builder::new_default();
        let mut policy = message.init_root::<auth_capnp::authority_policy::Builder>();
        let mut profiles = policy.reborrow().init_profiles(1);
        let mut profile = profiles.reborrow().get(0);
        profile.set_name("large");
        let mut methods = profile.init_methods(METHOD_COUNT);
        for index in 0..METHOD_COUNT {
            let mut method = methods.reborrow().get(index);
            method.set_interface_id(system_capnp::membrane::Client::TYPE_ID);
            method.set_ordinal(u16::try_from(index).expect("fixture method ordinal fits u16"));
        }
        let mut recipients = policy.init_recipients(RECIPIENT_COUNT);
        for index in 0..RECIPIENT_COUNT {
            let mut recipient = recipients.reborrow().get(index);
            recipient.set_verifying_key(&recipient_key(index));
            recipient.set_profile("large");
        }

        let policy = message
            .get_root_as_reader::<auth_capnp::authority_policy::Reader>()
            .expect("policy reader");
        let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
        let authorization =
            KeyMethodAuthorization::from_policy(epoch_rx, policy).expect("compiled policy");

        {
            let bindings = authorization.bindings.borrow();
            assert_eq!(bindings.len(), RECIPIENT_COUNT as usize);
            let first = bindings.get(&recipient_key(0)).expect("first recipient");
            assert_eq!(first.methods.len(), METHOD_COUNT as usize);
            assert!(first.methods.contains(&MethodKey::new(
                system_capnp::membrane::Client::TYPE_ID,
                u16::try_from(METHOD_COUNT - 1).expect("fixture method ordinal fits u16"),
            )));

            for index in 1..RECIPIENT_COUNT {
                let binding = bindings
                    .get(&recipient_key(index))
                    .expect("recipient binding");
                assert!(
                    Rc::ptr_eq(&first.methods, &binding.methods),
                    "recipients selecting one profile must share its method allocation"
                );
                assert!(
                    !Rc::ptr_eq(&first.revocation, &binding.revocation),
                    "recipient revocation state must remain independent"
                );
            }
        }

        assert!(authorization.revoke(&recipient_key(0)));
        let bindings = authorization.bindings.borrow();
        assert!(!bindings.contains_key(&recipient_key(0)));
        assert!(bindings.contains_key(&recipient_key(1)));
    }

    #[tokio::test]
    async fn authority_constructs_terminal_from_explicit_policy() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
                let guard = EpochGuard {
                    issued_seq: 1,
                    receiver: epoch_rx.clone(),
                };
                let authority: auth_capnp::authority::Client =
                    capnp_rpc::new_client(AuthorityServer::new(guard));
                let session = membrane_client(epoch_rx, b"test-peer");
                let mut request = authority.guard_request();
                request
                    .get()
                    .set_session(auth_capnp::opaque_session::Client {
                        client: session.client,
                    });
                write_policy(request.get().init_policy(), &[9; 32], "reader", "reader");
                let response = request
                    .send()
                    .promise
                    .await
                    .expect("explicit policy compiles");
                assert!(
                    response.get().expect("guard results").has_terminal(),
                    "authority constructor returns a Terminal capability"
                );
            })
            .await;
    }

    #[tokio::test]
    async fn compiled_policy_revokes_issued_session_and_denies_new_login() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let key = SigningKey::generate(&mut rand::rngs::OsRng);
                let key_bytes = key.verifying_key().to_bytes();
                let (_epoch_tx, epoch_rx) = watch::channel(epoch(1));
                let mut message = capnp::message::Builder::new_default();
                write_policy(
                    message.init_root::<auth_capnp::authority_policy::Builder>(),
                    &key_bytes,
                    "reader",
                    "reader",
                );
                let policy = message
                    .get_root_as_reader::<auth_capnp::authority_policy::Reader>()
                    .expect("policy reader");
                let authorization = KeyMethodAuthorization::from_policy(epoch_rx.clone(), policy)
                    .expect("compiled policy");
                let session = membrane_client(epoch_rx.clone(), b"test-peer");
                let terminal: auth_capnp::terminal::Client<auth_capnp::opaque_session::Owned> =
                    capnp_rpc::new_client(TerminalServer::with_policy(
                        Box::new(authorization.clone()),
                        auth_capnp::opaque_session::Client {
                            client: session.client,
                        },
                        SigningDomain::terminal_membrane(),
                        epoch_rx,
                    ));

                let signer: auth_capnp::signer::Client =
                    capnp_rpc::new_client(TestSigner::from_ed25519(&key));
                let mut login = terminal.login_request();
                login.get().set_signer(signer);
                let login = login.send().promise.await.expect("initial login");
                let login = login.get().expect("initial login results");
                assert_eq!(
                    login.get_status().expect("known status"),
                    auth_capnp::LoginStatus::Granted
                );
                let issued = system_capnp::membrane::Client {
                    client: login.get_session().expect("issued session").client,
                };
                issued
                    .graft_request()
                    .send()
                    .promise
                    .await
                    .expect("issued session works before revocation");

                assert!(authorization.revoke(&key_bytes), "binding must exist");
                let revoked = match issued.graft_request().send().promise.await {
                    Ok(_) => panic!("already-issued session must be revoked"),
                    Err(error) => error,
                };
                assert_eq!(
                    call_failure_code(&revoked),
                    Some(CallFailureCode::TargetRevoked)
                );

                let signer: auth_capnp::signer::Client =
                    capnp_rpc::new_client(TestSigner::from_ed25519(&key));
                let mut retry = terminal.login_request();
                retry.get().set_signer(signer);
                let retry = retry.send().promise.await.expect("typed retry denial");
                let retry = retry.get().expect("retry login results");
                assert_eq!(
                    retry.get_status().expect("known status"),
                    auth_capnp::LoginStatus::Denied
                );
                assert!(!retry.has_session(), "revoked binding denies new sessions");
            })
            .await;
    }
}
