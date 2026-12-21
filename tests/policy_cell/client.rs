//! Signed Terminal logins and shared service checks for test and stock PID0.
use super::fixture_capnp::{leaf, service};
use anyhow::Result;
use authority::{
    auth_capnp::{self, LoginStatus},
    system_capnp::membrane,
    UserId,
};
use ed25519_dalek::SigningKey;

pub(super) type Terminal = auth_capnp::terminal::Client<membrane::Owned>;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

pub(super) fn user(seed: u8) -> UserId {
    UserId::from_public_key(&key(seed).verifying_key()).unwrap()
}

// Only public data travels to the fixture. The policy Cell performs lookup.
pub(super) fn config() -> Vec<u8> {
    [
        user(1).to_bytes(),
        user(2).to_bytes(),
        key(3).verifying_key().to_bytes().to_vec(),
        key(4).verifying_key().to_bytes().to_vec(),
        key(5).verifying_key().to_bytes().to_vec(),
        key(6).verifying_key().to_bytes().to_vec(),
    ]
    .map(hex::encode)
    .join(" ")
    .into_bytes()
}

struct FixtureSigner(libp2p::identity::Keypair);

impl auth_capnp::signer::Server for FixtureSigner {
    async fn sign(
        self: capnp::capability::Rc<Self>,
        params: auth_capnp::signer::SignParams,
        mut results: auth_capnp::signer::SignResults,
    ) -> capnp::Result<()> {
        let params = params.get()?;
        let payload = [
            params.get_nonce().to_be_bytes(),
            params.get_epoch_seq().to_be_bytes(),
        ]
        .concat();
        let domain = auth::SigningDomain::terminal_membrane();
        let envelope = libp2p::core::SignedEnvelope::new(
            &self.0,
            domain.as_str().into(),
            domain.payload_type().to_vec(),
            payload,
        )
        .map_err(|e| capnp::Error::failed(e.to_string()))?;
        results.get().set_sig(&envelope.into_protobuf_encoding());
        Ok(())
    }
}

pub(super) fn signer(seed: u8) -> auth_capnp::signer::Client {
    signer_for(&key(seed))
}

pub(super) fn signer_for(key: &SigningKey) -> auth_capnp::signer::Client {
    capnp_rpc::new_client(FixtureSigner(ww::keys::to_libp2p(key).unwrap()))
}

pub(super) async fn login(terminal: &Terminal, seed: u8) -> Result<membrane::Client, LoginStatus> {
    let mut request = terminal.login_request();
    request.get().set_signer(signer(seed));
    let response = request.send().promise.await.unwrap();
    let result = response.get().unwrap();
    let status = result.get_status().unwrap();
    if status == LoginStatus::Granted {
        Ok(result.get_session().unwrap())
    } else {
        assert!(!result.has_session());
        Err(status)
    }
}

pub(super) async fn open(
    session: &membrane::Client,
    stat: bool,
    peer: &[u8],
) -> Result<leaf::Client> {
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    assert_eq!(grant.get_peer_id()?, peer);
    assert_eq!(grant.has_stat(), stat);
    if stat {
        grant.get_stat()?.snapshot_request().send().promise.await?;
    }
    assert!(!grant.has_identity() && !grant.has_runtime() && !grant.has_authority());
    assert!(!grant.has_network() && !grant.has_routing());
    let extras = grant.get_extras()?;
    assert_eq!(extras.len(), 1);
    let service: service::Client = authority::get_extra(&extras, "service")?;
    Ok(service
        .open_request()
        .send()
        .promise
        .await?
        .get()?
        .get_leaf()?)
}

pub(super) async fn read(leaf: &leaf::Client) -> capnp::Result<u32> {
    Ok(leaf.read_request().send().promise.await?.get()?.get_value())
}

pub(super) async fn write(leaf: &leaf::Client, value: u32) -> capnp::Result<()> {
    let mut request = leaf.write_request();
    request.get().set_value(value);
    request.send().promise.await?;
    Ok(())
}
