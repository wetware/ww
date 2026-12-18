use super::{
    fixture_capnp::{delegate, leaf, service},
    Fixture,
};
use anyhow::{Context, Result};
use authority::{
    auth_capnp::{self, LoginStatus},
    call_failure_code,
    system_capnp::{auth_policy, membrane},
    CallFailureCode, TerminalServer, UserId,
};
use ed25519_dalek::SigningKey;
use std::{rc::Rc, time::Duration};
use tokio::{task::LocalSet, time::timeout};

type Terminal = auth_capnp::terminal::Client<membrane::Owned>;

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn user(seed: u8) -> UserId {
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
    capnp_rpc::new_client(FixtureSigner(ww::keys::to_libp2p(&key(seed)).unwrap()))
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

async fn run_test(future: impl std::future::Future<Output = Result<()>>) -> Result<()> {
    timeout(Duration::from_secs(120), LocalSet::new().run_until(future)).await?
}

// Check the Cell's response on the trusted side. All logins still go
// through the same Terminal adapter and its native UserId validation.
struct ExpectBinding {
    policy: auth_policy::Client,
    expected: UserId,
}

impl auth_policy::Server for ExpectBinding {
    async fn authorize(
        self: Rc<Self>,
        params: auth_policy::AuthorizeParams,
        mut results: auth_policy::AuthorizeResults,
    ) -> capnp::Result<()> {
        let mut request = self.policy.authorize_request();
        request
            .get()
            .set_verifying_key(params.get()?.get_verifying_key()?);
        let response = request.send().promise.await?;
        let decision = response.get()?.get_decision()?;
        if let auth_policy::decision::Granted(grant) = decision.which()? {
            assert_eq!(grant.get_user_id()?.get_bytes()?, self.expected.to_bytes());
        }
        results.get().set_decision(decision)
    }
}

async fn bound_login(fixture: &Fixture, seed: u8, expected: UserId) -> Result<membrane::Client> {
    let terminal = capnp_rpc::new_client(TerminalServer::with_policy_cell(
        fixture.guard.clone(),
        capnp_rpc::new_client(ExpectBinding {
            policy: fixture.policy.clone(),
            expected,
        }),
    ));
    login(&terminal, seed)
        .await
        .map_err(|s| anyhow::anyhow!("login: {s:?}"))
}

async fn open(session: &membrane::Client, stat: bool) -> Result<leaf::Client> {
    let response = session.graft_request().send().promise.await?;
    let grant = response.get()?;
    assert_eq!(grant.get_peer_id()?, &[1, 2, 3]);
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

async fn read(leaf: &leaf::Client) -> capnp::Result<u32> {
    Ok(leaf.read_request().send().promise.await?.get()?.get_value())
}

async fn write(leaf: &leaf::Client, value: u32) -> capnp::Result<()> {
    let mut request = leaf.write_request();
    request.get().set_value(value);
    request.send().promise.await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn users_share_service_and_delegate_only_their_rights() -> Result<()> {
    run_test(async {
        let fixture = Fixture::boot("normal").await?;
        let terminal = fixture.terminal();
        for unknown in [1, 6, 9] {
            assert_eq!(
                login(&terminal, unknown).await.err(),
                Some(LoginStatus::Denied)
            );
        }
        let alice = bound_login(&fixture, 3, user(1)).await?;
        let alice_second = bound_login(&fixture, 4, user(1)).await?;
        let bob = bound_login(&fixture, 5, user(2)).await?;
        let delegated = login(&terminal, 5).await.expect("Bob can log in again");
        let writer = open(&alice, true).await?;
        assert_eq!(read(&writer).await?, 7);
        write(&writer, 41).await?;
        assert_eq!(read(&open(&alice_second, true).await?).await?, 41);
        let reader = open(&bob, false).await?;
        assert_eq!(read(&reader).await?, 41);
        // A second graft must expose exactly the same restricted surface.
        let reopened = open(&bob, false).await?;
        assert_eq!(
            call_failure_code(&write(&reopened, 99).await.unwrap_err()),
            Some(CallFailureCode::PermissionDenied)
        );
        assert_eq!(
            call_failure_code(&write(&reader, 99).await.unwrap_err()),
            Some(CallFailureCode::PermissionDenied)
        );

        // The harness supplies only Bob's session as the delegate's bootstrap.
        let mut load = fixture.runtime.load_request();
        load.get()
            .set_wasm(&std::fs::read("target/policy-cell/delegate.wasm")?);
        let executor = load.send().promise.await?.get()?.get_executor()?;
        let mut spawn = executor.spawn_request();
        spawn.get().set_membrane(delegated);
        let child = spawn.send().promise.await?.get()?.get_process()?;
        let bootstrap = child.bootstrap_request().send().promise.await?;
        let delegate: delegate::Client = bootstrap.get()?.get_cap().get_as_capability()?;
        let response = delegate
            .check_request()
            .send()
            .promise
            .await
            .context("delegate check")?;
        assert_eq!(response.get()?.get_value(), 41);
        let returned = response.get()?.get_leaf()?;
        assert_eq!(
            call_failure_code(&write(&returned, 100).await.unwrap_err()),
            Some(CallFailureCode::PermissionDenied)
        );
        assert_eq!(read(&writer).await?, 41);
        write(&writer, 42).await?;
        assert_eq!(read(&returned).await?, 42);

        fixture.advance_epoch();
        assert_eq!(
            login(&terminal, 3).await.err(),
            Some(LoginStatus::StaleEpoch)
        );
        let stale = bob
            .graft_request()
            .send()
            .promise
            .await
            .err()
            .context("stale session granted")?;
        assert_eq!(call_failure_code(&stale), Some(CallFailureCode::StaleEpoch));
        for leaf in [writer, reader, reopened, returned] {
            assert_eq!(
                call_failure_code(&read(&leaf).await.unwrap_err()),
                Some(CallFailureCode::StaleEpoch)
            );
        }
        child.kill_request().send().promise.await?;
        child.wait_request().send().promise.await?;
        fixture.shutdown().await
    })
    .await
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn replacement_credential_keeps_identity() -> Result<()> {
    run_test(async {
        let fixture = Fixture::boot("rotated").await?;
        assert_eq!(
            login(&fixture.terminal(), 3).await.err(),
            Some(LoginStatus::Denied)
        );
        let session = bound_login(&fixture, 6, user(1)).await?;
        let leaf = open(&session, true).await?;
        fixture.shutdown().await?;
        assert_eq!(
            call_failure_code(&read(&leaf).await.unwrap_err()),
            Some(CallFailureCode::StaleEpoch)
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn malformed_identity_never_commits_a_session() -> Result<()> {
    run_test(async {
        let fixture = Fixture::boot("malformed").await?;
        assert_eq!(
            login(&fixture.terminal(), 3).await.err(),
            Some(LoginStatus::BackendUnavailable)
        );
        fixture.shutdown().await
    })
    .await
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn epoch_change_during_policy_rpc_rejects_the_result() -> Result<()> {
    run_test(async {
        let fixture = Fixture::boot("pending").await?;
        let terminal = fixture.terminal();
        let login = login(&terminal, 3);
        tokio::pin!(login);
        tokio::select! {
            _ = fixture.entered() => fixture.advance_epoch(),
            _ = &mut login => anyhow::bail!("login completed before the policy barrier"),
        }
        assert_eq!(login.await.err(), Some(LoginStatus::StaleEpoch));
        fixture.shutdown().await
    })
    .await
}
