pub(super) use super::policy_client::config;
use super::{
    fixture_capnp::{delegate, leaf},
    fixture_host,
    policy_client::{read, user, write, Terminal},
    Fixture,
};
use anyhow::{Context, Result};
use authority::{
    auth_capnp::LoginStatus,
    call_failure_code,
    system_capnp::{auth_policy, membrane},
    CallFailureCode, TerminalServer, UserId,
};
use std::{rc::Rc, time::Duration};
use tokio::{task::LocalSet, time::timeout};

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

pub(super) async fn login(terminal: &Terminal, seed: u8) -> Result<membrane::Client, LoginStatus> {
    super::policy_client::login(terminal, fixture_host(), seed).await
}

async fn bound_login(fixture: &Fixture, seed: u8, expected: UserId) -> Result<membrane::Client> {
    let terminal = capnp_rpc::new_client(TerminalServer::with_policy_cell(
        fixture_host(),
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
    super::policy_client::open(session, stat, &fixture_host().to_bytes()).await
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
        let wasm = std::fs::read("target/policy-cell/delegate.wasm")?;
        load.get().init_executable().set_bytecode(&wasm);
        let executor = cell::executable::loaded_bytecode(&wasm, load.send().promise.await?.get()?)?;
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
