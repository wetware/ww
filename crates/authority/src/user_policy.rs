//! Trusted, Host-local authorization for user sessions.

use std::{collections::HashMap, future::Future, rc::Rc};

use auth::SigningDomain;
use call_guard::{membrane_with_guarded_handoff, Policy};
use ed25519_dalek::VerifyingKey;

use crate::{
    system_capnp::membrane, user_id::valid_key, AuthPolicy, AuthenticatedIdentity,
    AuthorizationError, EpochGuard, LocalPolicyFuture, SessionGrant, SessionTemplate,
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
    Fut: Future<Output = Result<UserGrant, AuthorizationError>> + 'static,
{
    fn authorize<'a>(
        &'a self,
        identity: AuthenticatedIdentity,
        template: SessionTemplate<membrane::Owned>,
    ) -> LocalPolicyFuture<'a, Result<SessionGrant<membrane::Owned>, AuthorizationError>> {
        Box::pin(async move {
            let grant = (self.authorize)(identity, template).await?;
            let session = membrane_with_guarded_handoff(
                grant.session,
                Rc::new(SessionEpoch(self.guard.clone())),
            );
            Ok(SessionGrant::for_user(grant.user_id, session))
        })
    }
}

impl TerminalServer<membrane::Owned> {
    /// Bind one trusted policy and its explicitly supplied authority to the
    /// same generation. Terminal owns proof verification, timeout and commit.
    /// The callback may construct a session locally or await a policy service.
    pub fn with_user_policy<F, Fut>(
        guard: EpochGuard,
        template: membrane::Client,
        authorize: F,
    ) -> Self
    where
        F: Fn(AuthenticatedIdentity, SessionTemplate<membrane::Owned>) -> Fut + 'static,
        Fut: Future<Output = Result<UserGrant, AuthorizationError>> + 'static,
    {
        let seq = guard.issued_seq;
        let receiver = guard.receiver.clone();
        Self::with_policy(
            Box::new(UserPolicy { guard, authorize }),
            template,
            SigningDomain::terminal_membrane(),
            receiver,
        )
        .bound_to_epoch(seq)
    }
}
