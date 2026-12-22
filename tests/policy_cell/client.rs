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

pub(super) fn signer(host: libp2p::PeerId, seed: u8) -> auth_capnp::signer::Client {
    authority::user_terminal_signer(&host, ww::keys::to_libp2p(&key(seed)).unwrap())
}

pub(super) async fn login(
    terminal: &Terminal,
    host: libp2p::PeerId,
    seed: u8,
) -> Result<membrane::Client, LoginStatus> {
    try_login(terminal, host, seed).await.unwrap()
}

pub(super) async fn try_login(
    terminal: &Terminal,
    host: libp2p::PeerId,
    seed: u8,
) -> Result<Result<membrane::Client, LoginStatus>> {
    let mut request = terminal.login_request();
    request.get().set_signer(signer(host, seed));
    let response = request.send().promise.await?;
    let result = response.get()?;
    let status = result.get_status()?;
    anyhow::ensure!(result.has_session() == (status == LoginStatus::Granted));
    Ok(if status == LoginStatus::Granted {
        Ok(result.get_session()?)
    } else {
        Err(status)
    })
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
