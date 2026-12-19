//! Keep the RPC peer, Terminal and unguarded service alive across PID0 retirement.
use super::*;
use crate::{
    auth_capnp::{self, LoginStatus},
    system_capnp::{membrane, stat},
};
use authority::{call_failure_code, CallFailureCode, TerminalServer, UserGrant, UserId};
use capnp::capability::Rc;
use tokio::sync::Notify;
use tokio_util::compat::TokioAsyncReadCompatExt;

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

struct Service;
impl stat::Server for Service {
    async fn snapshot(
        self: Rc<Self>,
        _: stat::SnapshotParams,
        _: stat::SnapshotResults,
    ) -> capnp::Result<()> {
        Ok(())
    }
}

struct Session {
    stat: stat::Client,
    delegate: Option<membrane::Client>,
}
impl membrane::Server for Session {
    async fn graft(
        self: Rc<Self>,
        _: membrane::GraftParams,
        mut results: membrane::GraftResults,
    ) -> capnp::Result<()> {
        results.get().set_peer_id(b"test");
        results.get().set_stat(self.stat.clone());
        if let Some(session) = &self.delegate {
            let mut export = results.get().init_extras(1).get(0);
            export.set_name("session");
            export
                .init_cap()
                .set_as_capability(session.client.clone().hook);
        }
        Ok(())
    }
}

async fn stat_from(session: &membrane::Client) -> capnp::Result<stat::Client> {
    session
        .graft_request()
        .send()
        .promise
        .await?
        .get()?
        .get_stat()
}

#[derive(Clone, Copy)]
enum Stop {
    Exit,
    Cancel,
    CancelReplacement,
    Replace,
    WorkerFirst,
}

// The miniature kernel fails initialize. Admit it through the real worker,
// keeping the supervisor unpolled until the worker has retired the epoch.
async fn start_worker(deployment: &Deployment, pool: &ExecutorPool) -> Result<RunningGeneration> {
    let resources = pool.filesystem_resources().clone();
    let cache = cache::PinsetCache::new(
        Arc::new(RetainedPinner::new(deployment.ipfs_client.clone())),
        1024,
        resources.clone(),
    )
    .await?;
    let (compile, _compiler) = mpsc::channel(1);
    let (swarm, _commands) = mpsc::channel(1);
    let epoch = deployment.epoch_rx.clone();
    let launcher = KernelLauncher::new(
        pool,
        kernel::IdentityState::pending(epoch.clone()),
        Arc::new(authority::KernelReadyGate::new(epoch.clone())),
        kernel::Bootstrap::new(
            rpc::NetworkState::new(),
            swarm,
            Arc::new(ed25519_dalek::SigningKey::from_bytes(&[7; 32])),
            libp2p_stream::Behaviour::new().new_control(),
            Vec::new(),
        ),
        kernel::RuntimeInputs::new(
            false,
            deployment.runtime_engine.clone(),
            compile,
            rpc::CachePolicy::Shared,
            Arc::new(cache),
            resources,
        ),
        kernel::Stdio::Closed,
    );
    let mut running = launcher.launch(deployment)?;
    let (constructed, admit) = running.admission.take().unwrap();
    constructed.await?;
    admit.send(()).unwrap();
    Ok(running)
}

async fn exercise(stop: Stop) -> Result<()> {
    // Keep replacement preparation pending until supervision is cancelled.
    // A recording server expects a complete HTTP request, but cancellation
    // can close the socket immediately after the TCP handshake.
    let pending;
    let (client, recorder) = if matches!(stop, Stop::CancelReplacement) {
        pending = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", pending.local_addr()?);
        (crate::ipfs::HttpClient::new(url), None)
    } else {
        let (client, _, requests, shutdown, server) = recording_kubo().await;
        (client, Some((requests, shutdown, server)))
    };
    let staging = tempfile::tempdir()?;
    let (source, source_rx) = mpsc::channel(1);
    let (_candidate, candidate_rx) = watch::channel(None);
    let (mut deployment, _tree, epoch) =
        test_deployment(client, staging.path().to_owned(), source_rx, candidate_rx);
    if matches!(stop, Stop::WorkerFirst) {
        // test_deployment starts at OLD_ROOT with a prepared replacement.
        let prepared = PreparedRoot {
            head: None,
            effective: ROOT.parse()?,
            kernel: deployment.active_kernel.clone(),
            pins: PinSet::default(),
        };
        assert!(deployment
            .activate(0, None, prepared, GenerationStopped(()))
            .is_ok());
    }

    let service: stat::Client = capnp_rpc::new_client(Service);
    let raw: membrane::Client = capnp_rpc::new_client(Session {
        stat: service.clone(),
        delegate: None,
    });
    let entered = Rc::new(Notify::new());
    let release = Rc::new(Notify::new());
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let user_id = UserId::from_public_key(&key.verifying_key()).unwrap();
    let terminal: auth_capnp::terminal::Client<membrane::Owned> =
        capnp_rpc::new_client(TerminalServer::with_user_policy(
            EpochGuard {
                issued_seq: 0,
                receiver: epoch.clone(),
            },
            raw,
            {
                let entered = entered.clone();
                let release = release.clone();
                move |_, template| {
                    let release = release.clone();
                    entered.notify_one();
                    async move {
                        release.notified().await;
                        Ok(UserGrant {
                            user_id,
                            session: template.into_session(),
                        })
                    }
                }
            },
        ));
    let login = || {
        let mut req = terminal.login_request();
        req.get().set_signer(capnp_rpc::new_client(FixtureSigner(
            crate::keys::to_libp2p(&key).unwrap(),
        )));
        req.send().promise
    };
    release.notify_one();
    let session = login().await?.get()?.get_session()?;
    entered.notified().await;
    let direct = stat_from(&session).await?;

    // Delegate the session over a separate RPC connection and retain a leaf
    // obtained by the recipient before the generation ends.
    // Export an unguarded control on the same connection. It must still
    // answer after the delegated Stat reports staleEpoch.
    let exports: membrane::Client = capnp_rpc::new_client(Session {
        stat: service,
        delegate: Some(session.clone()),
    });
    let (a, b) = tokio::io::duplex(8192);
    let peer = tokio::task::spawn_local(rpc::vat_listener::handle_vat_connection_serve(
        exports.client,
        a.compat(),
        "delegate",
    ));
    let dial = rpc::vat_dial::connect::<_, membrane::Client>(b.compat());
    let response = dial.bootstrap.graft_request().send().promise.await?;
    let control = response.get()?.get_stat()?;
    let received = authority::get_extra(&response.get()?.get_extras()?, "session")?;
    let delegated = stat_from(&received).await?;
    direct.snapshot_request().send().promise.await?;
    delegated.snapshot_request().send().promise.await?;

    let mut pending = login();
    tokio::select! {
        _ = entered.notified() => {}
        _ = &mut pending => panic!("authorization completed before release"),
    }
    let late_retirement = deployment.retirement(0)?;
    let worker = match stop {
        Stop::WorkerFirst => {
            let (stop_worker, shutdown_rx) = watch::channel(());
            let pool = ExecutorPool::new(1, shutdown_rx, test_filesystem_host());
            let mut observed = epoch.clone();
            observed.borrow_and_update();
            let running = start_worker(&deployment, &pool).await?;
            observed.changed().await?;
            // No supervisor poll or test cleanup can have revoked the grants.
            Some((running, pool, stop_worker))
        }
        Stop::Cancel | Stop::CancelReplacement => {
            let (running, _result, mut terminate) = test_running_generation();
            if matches!(stop, Stop::CancelReplacement) {
                source
                    .send(SourceMessage::Update(Update::Head(Head {
                        cid: ROOT.parse()?,
                    })))
                    .await?;
            }
            let mut supervision = Box::pin(deployment.await_generation(running));
            assert!(futures::poll!(&mut supervision).is_pending());
            if matches!(stop, Stop::CancelReplacement) {
                assert_eq!(epoch.borrow().seq, 1);
                assert!(epoch.borrow().root.is_none());
            }
            drop(supervision);
            terminate
                .changed()
                .await
                .context("supervisor dropped without requesting termination")?;
            None
        }
        Stop::Exit | Stop::Replace => {
            let (running, result, _terminate) = test_running_generation();
            if matches!(stop, Stop::Replace) {
                source
                    .send(SourceMessage::Update(Update::Head(Head {
                        cid: ROOT.parse()?,
                    })))
                    .await?;
            }
            result.send(Ok(kernel::Outcome::Exited(0))).unwrap();
            let outcome = deployment.await_generation(running).await?;
            assert!(matches!(
                (stop, outcome),
                (
                    Stop::Exit,
                    Outcome::Authoritative {
                        epoch: 0,
                        result: Ok(kernel::Outcome::Exited(0))
                    }
                ) | (Stop::Replace, Outcome::Replaced { new_epoch: 1, .. })
            ));
            None
        }
    };
    assert_eq!(epoch.borrow().seq, 1);
    assert_eq!(
        epoch.borrow().root,
        matches!(stop, Stop::Replace).then(|| ROOT.parse().unwrap())
    );
    release.notify_one();
    let reply = pending.await?;
    assert_eq!(reply.get()?.get_status()?, LoginStatus::StaleEpoch);
    assert!(!reply.get()?.has_session());
    for leaf in [direct, delegated] {
        let err = leaf
            .snapshot_request()
            .send()
            .promise
            .await
            .err()
            .expect("retained grant worked");
        assert_eq!(call_failure_code(&err), Some(CallFailureCode::StaleEpoch));
    }
    control.snapshot_request().send().promise.await?;
    assert!(!peer.is_finished());
    if let Some((running, pool, _stop_worker)) = worker {
        source
            .send(SourceMessage::Update(Update::Head(Head {
                cid: ROOT.parse()?,
            })))
            .await?;
        assert!(matches!(
            deployment.await_generation(running).await?,
            Outcome::Replaced { new_epoch: 1, .. }
        ));
        pool.shutdown_and_join().await;
    }

    let mut observer = epoch.clone();
    observer.borrow_and_update();
    drop(late_retirement);
    assert!(!observer.has_changed()?);
    assert_eq!(epoch.borrow().seq, 1);
    if matches!(stop, Stop::Replace | Stop::WorkerFirst) {
        assert_eq!(epoch.borrow().root, Some(ROOT.parse()?));
    }
    dial.abort();
    peer.await??;
    if let Some((_requests, shutdown, server)) = recorder {
        shutdown.send(()).unwrap();
        server.await?;
    }
    Ok(())
}

async fn check(stop: Stop) -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::LocalSet::new().run_until(exercise(stop)),
    )
    .await?
}

#[tokio::test]
async fn pid0_exit_revokes_grants_and_pending_login() -> Result<()> {
    check(Stop::Exit).await
}

#[tokio::test]
async fn cancelled_supervision_revokes_grants_and_pending_login() -> Result<()> {
    check(Stop::Cancel).await
}

#[tokio::test]
async fn concurrent_replacement_revokes_only_the_old_generation() -> Result<()> {
    check(Stop::Replace).await
}

#[tokio::test]
async fn worker_exit_before_queued_replacement_uses_one_epoch() -> Result<()> {
    check(Stop::WorkerFirst).await
}

#[tokio::test]
async fn cancellation_during_replacement_keeps_the_reserved_epoch() -> Result<()> {
    check(Stop::CancelReplacement).await
}
