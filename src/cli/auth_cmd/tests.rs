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
        assert_eq!(local.port, LocalHost::default().port);
        assert!(crate::Cli::try_parse_from(argv.into_iter().chain(["--port", "0"])).is_err());
    }
}

#[test]
fn host_selection_parses_and_conflicts_with_port() {
    for argv in [
        vec!["ww", "auth", "check", "--host", "office"],
        vec!["ww", "stat", "--host", "office"],
    ] {
        let local = match crate::Cli::try_parse_from(&argv).unwrap().command {
            crate::Commands::Auth {
                action: AuthAction::Check(local),
            }
            | crate::Commands::Stat(local) => local,
            _ => panic!("expected Host command"),
        };
        assert_eq!(local.host.as_deref(), Some("office"));
        assert_eq!(local.port.get(), 2025);
        assert_eq!(
            local.ipfs_url,
            std::env::var("IPFS_API")
                .as_deref()
                .unwrap_or(host::DEFAULT_IPFS_URL)
        );
    }
    for argv in [
        vec!["ww", "stat", "--host", "office", "--port", "2025"],
        vec!["ww", "auth", "check", "--host", "office", "--port", "2025"],
    ] {
        assert!(crate::Cli::try_parse_from(&argv).is_err(), "{argv:?}");
    }
    let run = match crate::Cli::try_parse_from([
        "ww",
        "run",
        "--host",
        "office",
        "--ipfs-url",
        "http://127.0.0.1:5001",
        "hello",
        "--flag",
    ])
    .unwrap()
    .command
    {
        crate::Commands::Run(args) => args,
        _ => panic!("expected run"),
    };
    assert_eq!(run.host.host.as_deref(), Some("office"));
    assert_eq!(run.host.ipfs_url, "http://127.0.0.1:5001");
    assert_eq!(run.argv, ["hello", "--flag"]);
    assert!(crate::Cli::try_parse_from([
        "ww", "run", "--host", "office", "--port", "2025", "hello"
    ])
    .is_err());
    let guest_args = match crate::Cli::try_parse_from(["ww", "run", "hello", "--host", "office"])
        .unwrap()
        .command
    {
        crate::Commands::Run(args) => args,
        _ => panic!("expected run"),
    };
    assert_eq!(guest_args.host.host, None);
    assert_eq!(guest_args.argv, ["hello", "--host", "office"]);
}

#[cfg(unix)]
#[test]
fn glia_commands_share_host_selection() {
    use crate::glia_cmd::Action;
    for args in [
        vec!["ww", "glia", "shell", "--host", "office"],
        vec!["ww", "glia", "compile", "--host", "office", "hello.glia"],
        vec!["ww", "run", "--host", "office", "hello.glia"],
    ] {
        let host = match crate::Cli::try_parse_from(&args).unwrap().command {
            crate::Commands::Glia {
                action: Action::Shell(host) | Action::Compile { host, .. },
            } => host,
            crate::Commands::Run(run) => run.host,
            _ => panic!("expected Glia command"),
        };
        assert_eq!(host.host.as_deref(), Some("office"));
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
        ..LocalHost::default()
    };
    let pin = Keypair::generate_ed25519().public().to_peer_id();
    let try_dial = || async {
        let address = format!("/ip4/127.0.0.1/tcp/{port}").parse().unwrap();
        let error = timeout(SETUP_TIMEOUT, dial(address, pin))
            .await
            .unwrap()
            .err()
            .expect("dial failed");
        host.dial_error(pin, error, host::SelectionKind::Personal)
            .to_string()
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
    let run = |peer, operation: Operation| {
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
        exercise(
            capnp_rpc::new_client(terminal),
            pin,
            ww::keys::to_libp2p(&key).unwrap(),
            std::future::pending(),
            async move |session| operation.invoke(session).await,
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

pub(crate) fn serve(
    terminal: Terminal,
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + 'static,
) -> rpc::managed_rpc::ManagedRpc {
    use tokio_util::compat::TokioAsyncReadCompatExt;

    let (read, write) = futures::AsyncReadExt::split(stream.compat());
    let network = capnp_rpc::twoparty::VatNetwork::new(
        read,
        write,
        capnp_rpc::rpc_twoparty_capnp::Side::Server,
        Default::default(),
    );
    rpc::managed_rpc::ManagedRpc::spawn(rpc::managed_rpc::ManagedRpcSystem::new(
        Box::new(network),
        Some(terminal.client),
    ))
}

// No other tracked workers may start on this thread during the session.
// Execution tests therefore run this client on a separate LocalSet thread.
pub(crate) async fn exercise_client<T>(
    client: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + 'static,
    pin: PeerId,
    key: Keypair,
    interrupt: impl Future<Output = std::io::Result<()>>,
    operation: impl AsyncFnOnce(UserSession<'_>) -> Result<T>,
) -> Result<T> {
    use futures::FutureExt;
    use rpc::local_tasks::LocalTaskScope;
    use tokio_util::compat::TokioAsyncReadCompatExt;

    let scope = LocalTaskScope::enter();
    let vat = rpc::vat_dial::connect(client.compat());
    tokio::pin!(interrupt);
    let result = run_session(vat, pin, key, interrupt, operation).await;
    scope.shutdown();
    assert!(scope.wait().now_or_never().is_some(), "unjoined RPC driver");
    result
}

async fn exercise<T>(
    terminal: Terminal,
    pin: PeerId,
    key: Keypair,
    interrupt: impl Future<Output = std::io::Result<()>>,
    operation: impl AsyncFnOnce(UserSession<'_>) -> Result<T>,
) -> Result<T> {
    tokio::task::LocalSet::new()
        .run_until(async {
            let (client, stream) = tokio::io::duplex(8192);
            let server = serve(terminal, stream);
            let result = exercise_client(client, pin, key, interrupt, operation).await;
            timeout(SETUP_TIMEOUT, server)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            result
        })
        .await
}

#[tokio::test(start_paused = true)]
async fn session_joins_rpc_before_returning_on_every_exit() {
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
        let interrupt = async {
            if cancel {
                started.notified().await;
                Ok(())
            } else {
                std::future::pending().await
            }
        };
        let result = exercise(
            terminal,
            pin,
            ww::keys::to_libp2p(&identity).unwrap(),
            interrupt,
            async move |session| op.invoke(session).await,
        )
        .await;
        match expected {
            None => assert_eq!(result.unwrap(), format!("Authenticated to Host {pin}")),
            Some(message) => assert!(result.unwrap_err().to_string().contains(message)),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_during_policy_lookup_and_denial_never_enter_the_operation() {
    for cancel in [true, false] {
        let key = Keypair::generate_ed25519();
        let pin = key.public().to_peer_id();
        let started = Rc::new(tokio::sync::Notify::new());
        let entered = started.clone();
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        let guard = EpochGuard::fixed(Epoch::zero());
        let terminal = TerminalServer::with_user_policy(
            pin,
            guard.clone(),
            authority::membrane_client(guard.receiver, pin.to_bytes()),
            move |_, _| {
                count.set(count.get() + 1);
                entered.notify_one();
                async move {
                    if cancel {
                        std::future::pending::<()>().await;
                    }
                    Err(authority::AuthorizationError::Denied("withheld".into()))
                }
            },
        );
        let interrupt = async {
            if !cancel {
                std::future::pending::<()>().await;
            }
            started.notified().await;
            Ok(())
        };
        let result: Result<()> = exercise(
            capnp_rpc::new_client(terminal),
            pin,
            key,
            interrupt,
            async |_| panic!("operation ran without a grant"),
        )
        .await;
        let expected = if cancel {
            "cancelled"
        } else {
            "authentication denied"
        };
        assert!(result.unwrap_err().to_string().contains(expected));
        assert_eq!(calls.get(), 1);
    }
}

struct PendingGraft(Rc<Cell<usize>>);

impl membrane::Server for PendingGraft {
    async fn graft(
        self: capnp::capability::Rc<Self>,
        _: membrane::GraftParams,
        _: membrane::GraftResults,
    ) -> capnp::Result<()> {
        self.0.set(self.0.get() + 1);
        std::future::pending().await
    }
}

#[tokio::test(start_paused = true)]
async fn setup_timeout_includes_graft_and_joins_the_driver() {
    let identity = ww::keys::generate().unwrap();
    let key = ww::keys::to_libp2p(&identity).unwrap();
    let pin = key.public().to_peer_id();
    let calls = Rc::new(Cell::new(0));
    let terminal = TerminalServer::new(
        identity.verifying_key(),
        capnp_rpc::new_client(PendingGraft(calls.clone())),
        authority::user_terminal_domain(&pin),
        EpochGuard::fixed(Epoch::zero()).receiver,
    );
    let result: Result<()> = timeout(
        SETUP_TIMEOUT * 2,
        exercise(
            capnp_rpc::new_client(terminal),
            pin,
            key,
            std::future::pending(),
            async |_| panic!("operation ran before graft completed"),
        ),
    )
    .await
    .expect("client did not enforce the setup deadline");
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Terminal timed out"));
    assert_eq!(calls.get(), 1);
}

struct CountingStat(Rc<Cell<u32>>);

impl stat::Server for CountingStat {
    async fn snapshot(
        self: capnp::capability::Rc<Self>,
        _: stat::SnapshotParams,
        mut results: stat::SnapshotResults,
    ) -> capnp::Result<()> {
        self.0.set(self.0.get() + 1);
        results
            .get()
            .init_stat()
            .set_connected_peer_count(self.0.get());
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn session_outlives_setup_and_keeps_rpc_live_for_interrupted_cleanup() {
    let identity = ww::keys::generate().unwrap();
    let key = ww::keys::to_libp2p(&identity).unwrap();
    let pin = key.public().to_peer_id();
    let user_id = UserId::from_public_key(&identity.verifying_key()).unwrap();
    let calls = Rc::new(Cell::new(0));
    let (epochs, receiver) = tokio::sync::watch::channel(Epoch::zero());
    let terminal = TerminalServer::with_user_policy(
        pin,
        EpochGuard {
            issued_seq: 0,
            receiver,
        },
        capnp_rpc::new_client(Session {
            peer: pin,
            stat: capnp_rpc::new_client(CountingStat(calls.clone())),
        }),
        move |_, template| {
            std::future::ready(Ok(UserGrant {
                user_id,
                session: template.into_session(),
            }))
        },
    );
    let interrupt = async {
        tokio::time::sleep(SETUP_TIMEOUT * 2).await;
        Ok(())
    };
    let output = exercise(
        capnp_rpc::new_client(terminal),
        pin,
        key,
        interrupt,
        async |session| {
            assert_eq!(session.peer, pin);
            assert!(!session.grant.has_runtime());
            let stat = session.grant.get_stat()?;
            let snapshot = || stat.snapshot_request().send().promise;
            assert_eq!(
                snapshot()
                    .await?
                    .get()?
                    .get_stat()?
                    .get_connected_peer_count(),
                1
            );
            session.interrupt.await?;
            assert!(Instant::now() > session.setup_deadline);
            // The caller can still perform asynchronous cleanup before returning.
            let count = snapshot()
                .await?
                .get()?
                .get_stat()?
                .get_connected_peer_count();
            epochs.send_modify(|epoch| epoch.seq += 1);
            let error = snapshot().await.err().expect("retired capability");
            assert_eq!(rpc_error("Stat.snapshot", error).to_string(), STALE);
            Ok(count)
        },
    )
    .await
    .unwrap();
    assert_eq!(output, 2);
    assert_eq!(calls.get(), 2);
}
