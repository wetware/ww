use super::*;
use authority::{Epoch, EpochGuard, TerminalServer, UserGrant, UserId};
use clap::Parser;
use std::{cell::Cell, rc::Rc};
use ww::system_capnp::stat;

#[test]
fn local_commands_default_to_the_boot_port() {
    for argv in [vec!["ww", "auth", "check"], vec!["ww", "stat"]] {
        let local = match crate::Cli::try_parse_from(&argv).unwrap().command {
            crate::Commands::Auth {
                action: AuthAction::Check(local),
            }
            | crate::Commands::Stat(local) => local,
            _ => panic!("expected local user command"),
        };
        assert_eq!(local.port.get(), 2025);
        assert!(crate::Cli::try_parse_from(argv.into_iter().chain(["--port", "0"])).is_err());
    }
}

#[test]
fn authentication_failures_are_distinct_from_transport_and_session_errors() {
    for (status, message) in [
        (LoginStatus::StaleEpoch, "stale epoch"),
        (LoginStatus::Denied, "authentication denied"),
        (LoginStatus::BackendUnavailable, "policy unavailable"),
        (LoginStatus::InvalidProof, "proof rejected"),
        (LoginStatus::Overloaded, "busy"),
        (LoginStatus::TimedOut, "timed out"),
        (LoginStatus::Uninitialized, "invalid login"),
        (LoginStatus::InvalidRequest, "invalid login"),
    ] {
        assert!(check_login(status)
            .unwrap_err()
            .to_string()
            .contains(message));
    }
    let lost = capnp::Error::disconnected("peer closed".into());
    assert!(rpc_error("Terminal.login", lost)
        .to_string()
        .contains("transport failure"));
}

#[tokio::test]
async fn refused_port_and_broken_handshake_have_different_diagnostics() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let host = LocalHost {
        port: port.try_into().unwrap(),
    };
    let pin = Keypair::generate_ed25519().public().to_peer_id();
    let try_dial = || async {
        let address = format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap();
        let error = timeout(SETUP_TIMEOUT, dial(address, pin))
            .await
            .unwrap()
            .err()
            .expect("dial failed");
        host.dial_error(pin, error).to_string()
    };
    let close = tokio::spawn(async move { drop(listener.accept().await.unwrap()) });
    assert!(try_dial().await.contains("transport failure"));
    close.await.unwrap();
    assert!(try_dial().await.contains("Host unavailable"));
}

struct Session {
    peer: PeerId,
    stat: stat::Client,
}

impl membrane::Server for Session {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        let mut grant = results.get();
        grant.set_peer_id(&self.peer.to_bytes());
        grant.set_stat(self.stat.clone());
        Ok(())
    }
}

struct ExpiredStat(Rc<Cell<usize>>);

impl stat::Server for ExpiredStat {
    async fn snapshot(
        self: capnp::capability::Rc<Self>,
        _: stat::SnapshotParams,
        _: stat::SnapshotResults,
    ) -> capnp::Result<()> {
        self.0.set(self.0.get() + 1);
        Err(authority::stale_epoch_error("retired"))
    }
}

#[tokio::test]
async fn verify_graft_before_stat_and_never_retry_on_retirement() {
    let key = ww::keys::generate().unwrap();
    let pin = ww::keys::to_libp2p(&key).unwrap().public().to_peer_id();
    let wrong = Keypair::generate_ed25519().public().to_peer_id();
    let calls = Rc::new(Cell::new(0));
    let logins = Rc::new(Cell::new(0));
    let user_id = UserId::from_public_key(&key.verifying_key()).unwrap();
    let run = |peer, operation| {
        let session = capnp_rpc::new_client(Session {
            peer,
            stat: capnp_rpc::new_client(ExpiredStat(calls.clone())),
        });
        let logins = logins.clone();
        let terminal = TerminalServer::with_user_policy(
            pin,
            EpochGuard::fixed(Epoch::zero()),
            session,
            move |_, template| {
                logins.set(logins.get() + 1);
                std::future::ready(Ok(UserGrant {
                    user_id,
                    session: template.into_session(),
                }))
            },
        );
        login_and_graft(
            capnp_rpc::new_client(terminal),
            pin,
            ww::keys::to_libp2p(&key).unwrap(),
            operation,
        )
    };
    for op in [Operation::Check, Operation::Stat] {
        assert!(run(wrong, op)
            .await
            .unwrap_err()
            .to_string()
            .contains("Host identity mismatch"));
    }
    run(pin, Operation::Check).await.unwrap();
    assert_eq!(calls.get(), 0);
    let expired = run(pin, Operation::Stat).await.unwrap_err();
    assert_eq!(expired.to_string(), STALE);
    assert_eq!(calls.get(), 1);
    assert_eq!(logins.get(), 4);
}

struct PendingStat(Rc<tokio::sync::Notify>);

impl stat::Server for PendingStat {
    async fn snapshot(
        self: capnp::capability::Rc<Self>,
        _: stat::SnapshotParams,
        _: stat::SnapshotResults,
    ) -> capnp::Result<()> {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn session_joins_rpc_before_returning_on_every_exit() {
    use futures::FutureExt;
    use rpc::local_tasks::LocalTaskScope;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    tokio::task::LocalSet::new()
        .run_until(async {
            let identity = ww::keys::generate().unwrap();
            let pin = ww::keys::to_libp2p(&identity)
                .unwrap()
                .public()
                .to_peer_id();
            let wrong = Keypair::generate_ed25519().public().to_peer_id();
            for (op, peer, cancel, expected) in [
                (Operation::Check, pin, false, None),
                (Operation::Stat, wrong, false, Some("identity mismatch")),
                (Operation::Stat, pin, true, Some("cancelled")),
                (Operation::Stat, pin, false, Some("timed out")),
            ] {
                let started = Rc::new(tokio::sync::Notify::new());
                let session = capnp_rpc::new_client(Session {
                    peer,
                    stat: capnp_rpc::new_client(PendingStat(started.clone())),
                });
                let terminal: Terminal = capnp_rpc::new_client(TerminalServer::new(
                    identity.verifying_key(),
                    session,
                    authority::user_terminal_domain(&pin),
                    EpochGuard::fixed(Epoch::zero()).receiver,
                ));
                let (client, server) = tokio::io::duplex(8192);
                let (read, write) = futures::AsyncReadExt::split(server.compat());
                let network = capnp_rpc::twoparty::VatNetwork::new(
                    read,
                    write,
                    capnp_rpc::rpc_twoparty_capnp::Side::Server,
                    Default::default(),
                );
                let server =
                    rpc::managed_rpc::ManagedRpc::spawn(rpc::managed_rpc::ManagedRpcSystem::new(
                        Box::new(network),
                        Some(terminal.client),
                    ));
                // Track only the client's worker. It must already be gone when
                // run_session returns, before this test yields to the LocalSet.
                let scope = LocalTaskScope::enter();
                let vat = rpc::vat_dial::connect(client.compat());
                let interrupt = async {
                    if cancel {
                        started.notified().await;
                        Ok(())
                    } else {
                        std::future::pending().await
                    }
                };
                let result = run_session(
                    vat,
                    pin,
                    ww::keys::to_libp2p(&identity).unwrap(),
                    op,
                    interrupt,
                )
                .await;
                scope.shutdown();
                assert!(scope.wait().now_or_never().is_some(), "{expected:?}");
                match expected {
                    None => assert!(result.unwrap().contains("Authenticated")),
                    Some(message) => assert!(result.unwrap_err().to_string().contains(message)),
                }
                timeout(SETUP_TIMEOUT, server)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
            }
        })
        .await;
}
