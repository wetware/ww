//! Trusted authorization for user sessions.

use std::{collections::HashMap, future::Future, rc::Rc};

use call_guard::{membrane_with_guarded_handoff, Policy};
use ed25519_dalek::VerifyingKey;
use libp2p_identity::PeerId;
use user_id::valid_key;

use crate::{
    system_capnp::{auth_policy, membrane},
    AuthPolicy, AuthenticatedIdentity, AuthorizationError, EpochGuard, ExecutionAttempt,
    ExecutionCommitment, LocalPolicyFuture, RegisteredPolicy, SessionGrant, SessionTemplate,
    TerminalServer, UserId,
};

/// An immutable credential snapshot for in-process policies. A policy Cell
/// can resolve the same verified evidence without using this representation.
pub struct InMemoryUsers(HashMap<[u8; 32], UserId>);

impl InMemoryUsers {
    pub fn new(
        entries: impl IntoIterator<Item = (VerifyingKey, UserId)>,
    ) -> Result<Self, AuthorizationError> {
        let mut users = HashMap::new();
        for (credential, user) in entries {
            if !valid_key(&credential) {
                return Err(AuthorizationError::Denied(
                    "invalid login credential".into(),
                ));
            }
            if users.insert(credential.to_bytes(), user).is_some() {
                return Err(AuthorizationError::Denied(
                    "duplicate login credential".into(),
                ));
            }
        }
        Ok(Self(users))
    }

    /// Resolve only Terminal-verified evidence. Even the identity key needs
    /// explicit enrollment to act as a login credential.
    pub fn authorize(
        &self,
        identity: &AuthenticatedIdentity,
        issue: impl FnOnce(UserId) -> Result<membrane::Client, AuthorizationError>,
    ) -> Result<UserGrant, AuthorizationError> {
        let user_id = self
            .0
            .get(&identity.verifying_key_bytes())
            .copied()
            .ok_or_else(|| AuthorizationError::Denied("unknown login credential".into()))?;
        Ok(UserGrant {
            user_id,
            session: issue(user_id)?,
        })
    }
}

/// A policy decision. Trust comes from selecting the policy capability,
/// never from decoding a UserId or receiving this pair from a caller.
/// Only the session crosses Terminal.login.
pub struct UserGrant {
    pub user_id: UserId,
    pub session: membrane::Client,
}

type Decision = (UserGrant, Option<ExecutionCommitment>);

// Keep the raw response private. UserPolicy adds the epoch guard before
// Terminal can commit the grant.
async fn authorize_with_cell(
    registration: RegisteredPolicy,
    identity: AuthenticatedIdentity,
) -> Result<Decision, AuthorizationError> {
    if !valid_key(identity.verifying_key()) {
        return Err(AuthorizationError::Denied(
            "invalid login credential".into(),
        ));
    }
    let attempt = registration
        .issuer
        .as_ref()
        .map(|issuer| issuer.begin_for(*identity.verifying_key()))
        .transpose()
        .map_err(|_| {
            AuthorizationError::BackendUnavailable("execution issuance unavailable".into())
        })?;
    let mut request = registration.policy.authorize_request();
    if let Some(attempt) = &attempt {
        request.get().set_execution(attempt.issuer.clone());
        request
            .get()
            .set_available_container_store(attempt.container_store);
        if attempt.wasm_runtime.is_some() || attempt.container_runtime {
            let mut template = request.get().init_available_runtime();
            if let Some(acquire) = attempt.wasm_runtime {
                template.reborrow().init_wasm().set_any(());
                template.set_acquire_wasm(acquire);
            }
            if attempt.container_runtime {
                template.init_containers().set_any(());
            }
        }
        if !attempt.applications.is_empty() {
            let mut list = request
                .get()
                .init_applications(attempt.applications.len() as u32);
            for (index, (name, client)) in attempt.applications.iter().enumerate() {
                let mut entry = list.reborrow().get(index as u32);
                entry.set_name(*name);
                entry.init_cap().set_as_capability(client.clone().hook);
            }
        }
    }
    request
        .get()
        .set_verifying_key(&identity.verifying_key_bytes());
    let reply = request.send().promise.await;
    // End issuance before interpreting even the first field of the reply.
    let execution = attempt.map(ExecutionAttempt::seal);
    let response = reply
        .map_err(|_| AuthorizationError::BackendUnavailable("policy Cell unavailable".into()))?;

    // Keep backend diagnostics out of the public login result.
    let malformed = || AuthorizationError::BackendUnavailable("invalid policy response".into());
    let result = response.get().map_err(|_| malformed())?;
    if !result.has_decision() {
        return Err(malformed());
    }
    let decision = result.get_decision().map_err(|_| malformed())?;
    let grant = match decision.which().map_err(|_| malformed())? {
        auth_policy::decision::Denied(()) => {
            return Err(AuthorizationError::Denied("login denied by policy".into()));
        }
        auth_policy::decision::Granted(grant) => grant,
    };
    let bytes = grant
        .get_user_id()
        .and_then(|id| id.get_bytes())
        .map_err(|_| malformed())?;
    let user_id = UserId::from_bytes(bytes).map_err(|_| malformed())?;
    if !grant.has_session() {
        return Err(malformed());
    }
    let session = grant.get_session().map_err(|_| malformed())?;
    Ok((UserGrant { user_id, session }, execution))
}

// The policy Cell supplies the entire grant. The template has no methods
// implemented and never crosses the policy RPC boundary.
struct EmptyTemplate;
impl membrane::Server for EmptyTemplate {}

struct UserPolicy<F> {
    guard: EpochGuard,
    authorize: F,
}

// The policy supplies an already attenuated capability. Preserve its checks
// and add expiry to the entire returned capability graph.
struct SessionEpoch(EpochGuard);

impl Policy for SessionEpoch {
    fn check(&self, _: u64, _: u16) -> capnp::Result<()> {
        self.0.check()
    }
}

impl<F, Fut> AuthPolicy<membrane::Owned> for UserPolicy<F>
where
    F: Fn(AuthenticatedIdentity, SessionTemplate<membrane::Owned>) -> Fut + 'static,
    Fut: Future<Output = Result<Decision, AuthorizationError>> + 'static,
{
    fn authorize<'a>(
        &'a self,
        identity: AuthenticatedIdentity,
        template: SessionTemplate<membrane::Owned>,
    ) -> LocalPolicyFuture<'a, Result<SessionGrant<membrane::Owned>, AuthorizationError>> {
        Box::pin(async move {
            let (grant, execution) = (self.authorize)(identity, template).await?;
            let session = membrane_with_guarded_handoff(
                grant.session,
                Rc::new(SessionEpoch(self.guard.clone())),
            );
            Ok(SessionGrant::for_user(grant.user_id, session, execution))
        })
    }
}

impl TerminalServer<membrane::Owned> {
    /// Use the local Host identity for proof verification.
    /// Select a trusted policy Cell for this generation. Only trusted code
    /// may hold the policy capability. Its holder can request grants for
    /// arbitrary keys without a Terminal challenge. Retain the owning Process
    /// while serving and retire the epoch when the generation stops.
    pub fn with_policy_cell(host: PeerId, guard: EpochGuard, policy: auth_policy::Client) -> Self {
        Self::with_registered_policy(
            host,
            guard,
            RegisteredPolicy {
                policy,
                issuer: None,
            },
        )
    }

    /// The policy and its optional issuer come from one PID0 registration.
    pub fn with_registered_policy(
        host: PeerId,
        guard: EpochGuard,
        registration: RegisteredPolicy,
    ) -> Self {
        Self::with_user_decision(
            host,
            guard,
            capnp_rpc::new_client(EmptyTemplate),
            move |identity, _| authorize_with_cell(registration.clone(), identity),
        )
    }

    /// Bind one trusted policy and its explicitly supplied authority to the
    /// same generation. Terminal owns proof verification, timeout and commit.
    /// The callback may construct a session locally or await a policy service.
    pub fn with_user_policy<F, Fut>(
        host: PeerId,
        guard: EpochGuard,
        template: membrane::Client,
        authorize: F,
    ) -> Self
    where
        F: Fn(AuthenticatedIdentity, SessionTemplate<membrane::Owned>) -> Fut + 'static,
        Fut: Future<Output = Result<UserGrant, AuthorizationError>> + 'static,
    {
        Self::with_user_decision(host, guard, template, move |identity, template| {
            let decision = authorize(identity, template);
            async move { Ok((decision.await?, None)) }
        })
    }

    fn with_user_decision<F, Fut>(
        host: PeerId,
        guard: EpochGuard,
        template: membrane::Client,
        authorize: F,
    ) -> Self
    where
        F: Fn(AuthenticatedIdentity, SessionTemplate<membrane::Owned>) -> Fut + 'static,
        Fut: Future<Output = Result<Decision, AuthorizationError>> + 'static,
    {
        let seq = guard.issued_seq;
        let receiver = guard.receiver.clone();
        Self::with_policy(
            Box::new(UserPolicy { guard, authorize }),
            template,
            crate::user_terminal_domain(&host),
            receiver,
        )
        .bound_to_epoch(seq)
    }
}
