//! Personal Host policy. Only Terminal supplies the verified login key.
//! The Host peer ID comes from PID0, never from the login connection.

use ed25519_dalek::VerifyingKey;
use libp2p_identity::{ed25519, PeerId, PublicKey};
use system::system_capnp::{auth_policy, membrane};
use user_id::UserId;

#[allow(dead_code)]
mod registration_capnp {
    include!(concat!(env!("OUT_DIR"), "/registration_capnp.rs"));
}
use registration_capnp::policy_service;

struct Policy {
    host: PeerId,
    session: membrane::Client,
}

impl policy_service::Server for Policy {
    async fn ready(
        self: capnp::capability::Rc<Self>,
        _: policy_service::ReadyParams,
        _: policy_service::ReadyResults,
    ) -> capnp::Result<()> {
        // The promised export resolves only after the bootstrap graft succeeds.
        Ok(())
    }
}

fn owner(host: PeerId, verified: &[u8]) -> Option<UserId> {
    let key = ed25519::PublicKey::try_from_bytes(verified).ok()?;
    if PublicKey::from(key).to_peer_id() != host {
        return None;
    }
    let identity = VerifyingKey::from_bytes(verified.try_into().ok()?).ok()?;
    UserId::from_public_key(&identity).ok()
}

impl auth_policy::Server for Policy {
    async fn authorize(
        self: capnp::capability::Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let mut decision = results.get().init_decision();
        match owner(self.host, params.get()?.get_verifying_key()?) {
            Some(id) => {
                let mut grant = decision.init_granted();
                grant.reborrow().init_user_id().set_bytes(&id.to_bytes());
                grant.set_session(self.session.clone());
            }
            None => decision.set_denied(()),
        }
        Ok(())
    }
}

// Keep the bootstrap private. Copy only the approved fields, even if PID0
// later supplies additional capabilities to the policy.
struct OwnerSession(capnp::capability::Response<membrane::graft_results::Owned>);

impl membrane::Server for OwnerSession {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let source = self.0.get()?;
        let mut grant = results.get();
        grant.set_peer_id(source.get_peer_id()?);
        grant.set_stat(source.get_stat()?);
        if source.has_network() {
            grant.set_network(source.get_network()?)?;
        }
        if source.has_routing() {
            grant.set_routing(source.get_routing()?)?;
        }
        if source.has_authority() {
            grant.set_authority(source.get_authority()?);
        }
        Ok(())
    }
}

async fn serve() -> capnp::Result<()> {
    let (send, receive) = futures::channel::oneshot::channel::<Policy>();
    let export: policy_service::Client = capnp_rpc::new_future_client(async move {
        let policy = receive
            .await
            .map_err(|_| capnp::Error::failed("owner policy initialization failed".into()))?;
        Ok(capnp_rpc::new_client(policy))
    });
    system::serve(export.client, |bootstrap: membrane::Client| async move {
        let response = bootstrap.graft_request().send().promise.await?;
        let grant = response.get()?;
        let host = PeerId::from_bytes(grant.get_peer_id()?)
            .map_err(|_| capnp::Error::failed("invalid Host peer ID".into()))?;
        if !grant.has_stat() {
            return Err(capnp::Error::failed("owner policy requires Stat".into()));
        }
        send.send(Policy {
            host,
            session: capnp_rpc::new_client(OwnerSession(response)),
        })
        .map_err(|_| capnp::Error::failed("owner policy export dropped".into()))?;
        std::future::pending().await
    })
    .await
}

struct OwnerPolicy;

impl system::Guest for OwnerPolicy {
    async fn run() -> Result<(), ()> {
        serve().await.map_err(|e| eprintln!("owner policy: {e}"))
    }
}
system::export!(OwnerPolicy);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_matching_credential_resolves_to_its_canonical_user_id() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[1; 32]).verifying_key();
        let other = ed25519_dalek::SigningKey::from_bytes(&[2; 32]).verifying_key();
        let host = PublicKey::from(ed25519::PublicKey::try_from_bytes(key.as_bytes()).unwrap())
            .to_peer_id();
        assert_eq!(
            owner(host, key.as_bytes()),
            Some(UserId::from_public_key(&key).unwrap())
        );
        assert_eq!(owner(host, other.as_bytes()), None);
        assert_eq!(owner(host, &host.to_bytes()), None);
        assert_eq!(owner(host, &[]), None);
    }
}
