//! Supervisor doubles and launcher protocol regressions. Never used for a live trial.
use super::*;
struct Double(Case, Rc<std::cell::Cell<usize>>);
impl backend::Server for Double {
    async fn image(
        self: Rc<Self>,
        _: backend::ImageParams,
        mut results: backend::ImageResults,
    ) -> capnp::Result<()> {
        let mut image = results.get();
        let reference = if self.0 == Case::WrongIndex {
            Trial::RUST_BOOKWORM.reference
        } else {
            REF
        };
        image.set_digest(reference.split_once('@').unwrap().1);
        image.set_platform(if self.0 == Case::WrongPlatform {
            "linux/amd64"
        } else {
            "linux/arm64"
        });
        image.set_config_digest(if self.0 == Case::WrongConfig {
            MANIFEST
        } else {
            CONFIG
        });
        image.set_manifest_digest(if self.0 == Case::WrongManifest {
            CONFIG
        } else {
            MANIFEST
        });
        image.set_cell_sha256(if self.0 == Case::WrongAdapter {
            "a".repeat(64)
        } else {
            Trial::ADAPTER_SHA256.into()
        });
        image.set_supports_wall_limit(self.0 != Case::NoDeadline);
        Ok(())
    }

    async fn spawn(
        self: Rc<Self>,
        params: backend::SpawnParams,
        mut results: backend::SpawnResults,
    ) -> capnp::Result<()> {
        self.1.set(self.1.get() + 1);
        let p = params.get()?;
        assert!(p.get_pipe_stderr() && p.get_binds()?.is_empty() && p.get_env()?.is_empty());
        assert_eq!(p.get_cwd()?.to_str()?, "/");
        let args = p
            .get_args()?
            .iter()
            .map(|s| s.unwrap().to_str().unwrap())
            .collect::<Vec<_>>();
        if self.0 == Case::CleanRefusal && self.1.get() == 1 {
            assert_eq!(args, [MISSING]);
        } else {
            assert_eq!(args, ["/bin/sh", "-c", self.0.script()]);
        }
        let l = p.get_limits()?;
        assert_eq!(
            (
                l.get_memory_bytes(),
                l.get_pids_max(),
                l.get_cpu_quota_micros(),
                l.get_cpu_period_micros(),
                l.get_nofile(),
                l.get_wall_millis()
            ),
            (
                67108864,
                16,
                50000,
                100000,
                128,
                if self.0 == Case::Timeout { 1000 } else { 10000 }
            )
        );
        assert!(!p.has_membrane());
        assert!(p.get_accept_clean_refusal());
        if matches!(self.0, Case::CleanRefusal | Case::ConflictingRefusal) && self.1.get() == 1 {
            results
                .get()
                .init_clean_refusal()
                .set_reason("private diagnostics");
            if self.0 == Case::ConflictingRefusal {
                results.get().init_instance_id().set_bytes(&[8; 32]);
            }
            return Ok(());
        }
        if self.0 == Case::StartupError {
            return Err(capnp::Error::failed("startup outcome unknown".into()));
        }
        let child = if self.0 == Case::HandoffError && self.1.get() > 1 {
            Case::Exit
        } else {
            self.0
        };
        let (done, _) = watch::channel(match child {
            Case::Kill
            | Case::Release
            | Case::Streams
            | Case::CallerGone
            | Case::ForcedIo
            | Case::Timeout
            | Case::HandoffError
            | Case::OrphanUnconfirmed => None,
            _ => Some(23),
        });
        if self.0 == Case::Timeout {
            let tx = done.clone();
            tokio::task::spawn_local(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                tx.send_replace(Some(137));
            });
        }
        results.get().init_instance_id().set_bytes(&[7; 32]);
        results.get().set_process(capnp_rpc::new_client(Child(
            child,
            done,
            Default::default(),
        )));
        Ok(())
    }
}

struct Child(
    Case,
    watch::Sender<Option<i32>>,
    std::cell::RefCell<Vec<DuplexStream>>,
);

impl Child {
    // Hold the peer open without draining stdin or producing stdout. Both
    // operations must still complete promptly when the client closes them.
    async fn blocked(&self, mode: rpc::StreamMode, data: &[u8]) -> byte_stream::Client {
        let (host, mut peer) = duplex(64);
        peer.write_all(data).await.unwrap();
        self.2.borrow_mut().push(peer);
        capnp_rpc::new_client(rpc::ByteStreamImpl::new(host, mode))
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        self.1.send_replace(Some(137));
    }
}

pub(super) async fn output(bytes: &[u8]) -> byte_stream::Client {
    let (reader, mut writer) = duplex(64);
    writer.write_all(bytes).await.unwrap();
    capnp_rpc::new_client(rpc::ByteStreamImpl::new(reader, rpc::StreamMode::ReadOnly))
}

impl process::Server for Child {
    async fn stdin(
        self: Rc<Self>,
        _: process::StdinParams,
        mut results: process::StdinResults,
    ) -> capnp::Result<()> {
        if matches!(self.0, Case::HandoffError | Case::OrphanUnconfirmed) {
            return Err(capnp::Error::failed("stdin unavailable".into()));
        }
        if matches!(self.0, Case::Streams | Case::CallerGone | Case::ForcedIo) {
            results
                .get()
                .set_stream(self.blocked(rpc::StreamMode::WriteOnly, &[]).await);
            return Ok(());
        }
        results
            .get()
            .set_stream(capnp_rpc::new_client(rpc::ByteStreamImpl::new(
                duplex(64).0,
                rpc::StreamMode::WriteOnly,
            )));
        Ok(())
    }
    async fn stdout(
        self: Rc<Self>,
        _: process::StdoutParams,
        mut results: process::StdoutResults,
    ) -> capnp::Result<()> {
        if matches!(self.0, Case::Streams | Case::CallerGone | Case::ForcedIo) {
            let ready: &[u8] = if self.0 == Case::Streams { &[] } else { b"R" };
            results
                .get()
                .set_stream(self.blocked(rpc::StreamMode::ReadOnly, ready).await);
            return Ok(());
        }
        results.get().set_stream(
            output(if self.0.script() == TREE {
                b"R"
            } else {
                b"out\0"
            })
            .await,
        );
        Ok(())
    }
    async fn stderr(
        self: Rc<Self>,
        _: process::StderrParams,
        mut results: process::StderrResults,
    ) -> capnp::Result<()> {
        if matches!(self.0, Case::CallerGone | Case::ForcedIo) {
            results
                .get()
                .set_stream(self.blocked(rpc::StreamMode::ReadOnly, &[]).await);
            return Ok(());
        }
        results.get().set_stream(
            output(if self.0 == Case::Streams {
                b"R"
            } else {
                b"err\xff"
            })
            .await,
        );
        Ok(())
    }
    async fn kill(
        self: Rc<Self>,
        _: process::KillParams,
        _: process::KillResults,
    ) -> capnp::Result<()> {
        self.1.send_replace(Some(137));
        Ok(())
    }
    async fn wait(
        self: Rc<Self>,
        _: process::WaitParams,
        mut results: process::WaitResults,
    ) -> capnp::Result<()> {
        if self.0 == Case::CleanupError {
            return Err(capnp::Error::failed("cleanup failed".into()));
        }
        let case = self.0;
        let mut done = self.1.subscribe();
        drop(self);
        let code = done.wait_for(Option::is_some).await.unwrap().unwrap();
        if case == Case::OrphanUnconfirmed {
            return Err(capnp::Error::failed("overlay teardown unconfirmed".into()));
        }
        results.get().set_exit_code(code);
        Ok(())
    }
}

pub(super) async fn simulated(case: Case, shutdown: Option<Shutdown>) -> Result<()> {
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    let (supervisor, stream) = duplex(8192);
    let calls = Rc::new(std::cell::Cell::new(0));
    let double: backend::Client = capnp_rpc::new_client(Double(case, calls.clone()));
    let (r, w) = futures::AsyncReadExt::split(stream.compat());
    let network = VatNetwork::new(r, w, Side::Server, Default::default());
    let server = ManagedRpc::spawn(ManagedRpcSystem::new(
        Box::new(network),
        Some(double.client),
    ));
    if let Some(shutdown) = shutdown {
        let (host, relay) = std::os::unix::net::UnixStream::pair()?;
        host.set_nonblocking(true)?;
        relay.set_nonblocking(true)?;
        let (result, observed) = tokio::join!(
            trial(case, supervisor, Control::Guest(host), None),
            shutdown.relay(
                tokio::net::UnixStream::from_std(relay)?,
                server.shutdown_handle()
            ),
        );
        observed?;
        if let Some(expected) = shutdown.failure() {
            ensure!(
                format!("{:#}", result.unwrap_err()).contains(expected),
                "wrong shutdown failure"
            );
        } else {
            result?;
        }
    } else {
        trial(
            case,
            supervisor,
            if case == Case::Exit {
                Control::Linux
            } else {
                Control::Simulated
            },
            None,
        )
        .await?;
    }
    server.await??;
    assert_eq!(
        calls.get(),
        match case {
            Case::Repeat => 3,
            Case::CleanRefusal | Case::HandoffError => 2,
            Case::Exit
            | Case::Kill
            | Case::Release
            | Case::CleanupError
            | Case::StartupError
            | Case::OrphanUnconfirmed
            | Case::ConflictingRefusal
            | Case::Timeout
            | Case::Streams
            | Case::CallerGone
            | Case::ForcedIo => 1,
            _ => 0,
        }
    );
    Ok(())
}

#[tokio::test]
async fn native_cell_host_and_terminal() {
    for case in [
        Case::InvalidLimits,
        Case::WrongAdapter,
        Case::WrongIndex,
        Case::NoDeadline,
        Case::WrongPlatform,
        Case::WrongManifest,
        Case::WrongConfig,
        Case::Repeat,
        Case::Withheld,
        Case::WrongUser,
        Case::WrongArgs,
        Case::WrongImage,
        Case::Exit,
        Case::CleanupError,
        Case::StartupError,
        Case::HandoffError,
        Case::OrphanUnconfirmed,
        Case::CleanRefusal,
        Case::ConflictingRefusal,
        Case::Streams,
        Case::Kill,
        Case::Release,
    ] {
        timeout(
            Duration::from_secs(10),
            tokio::task::LocalSet::new().run_until(simulated(case, None)),
        )
        .await
        .unwrap_or_else(|_| panic!("timeout: {case:?}"))
        .unwrap_or_else(|err| panic!("{case:?}: {err:#}"));
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shutdown {
    Planned,
    EofAfterRequest,
    LostBeforeIdle,
    UncertainCleanup,
    Unplanned,
    MissingStop,
    FailedExit,
}

impl Shutdown {
    fn failure(self) -> Option<&'static str> {
        match self {
            Self::Planned | Self::EofAfterRequest => None,
            Self::UncertainCleanup => Some("native cleanup unconfirmed"),
            Self::LostBeforeIdle => Some("supervisor connection lost before planned shutdown"),
            Self::Unplanned => Some("unexpected launcher transition"),
            Self::MissingStop => Some("missing or oversized launcher event"),
            Self::FailedExit => Some("launcher failed to exit cleanly"),
        }
    }

    pub(super) async fn relay(
        self,
        mut control: tokio::net::UnixStream,
        rpc: rpc::managed_rpc::ManagedRpcShutdown,
    ) -> Result<()> {
        use tokio::io::AsyncReadExt;
        for (byte, event) in [(b'R', "ready"), (b'B', "busy"), (b'I', "idle")] {
            if byte == b'I' && self == Self::UncertainCleanup {
                ensure!(
                    control.read_u8().await.is_err(),
                    "idle after uncertain cleanup"
                );
                return Ok(());
            }
            ensure!(control.read_u8().await? == byte);
            if byte == b'I' && self == Self::LostBeforeIdle {
                rpc.shutdown();
                ensure!(control.read_u8().await.is_err());
                return Ok(());
            }
            control
                .write_all(format!("{{\"event\":\"{event}\",\"reason\":\"\"}}\n").as_bytes())
                .await?;
        }
        ensure!(control.read_u8().await? == b'Q');
        if self == Self::EofAfterRequest {
            rpc.shutdown();
            tokio::task::yield_now().await;
        }
        if self == Self::Unplanned {
            control
                .write_all(b"{\"event\":\"draining\",\"reason\":\"rpc_lost\"}\n")
                .await?;
            return Ok(());
        }
        control
            .write_all(b"{\"event\":\"draining\",\"reason\":\"requested\"}\n")
            .await?;
        if self != Self::MissingStop {
            control
                .write_all(b"{\"event\":\"stopped\",\"reason\":\"guest\"}\n")
                .await?;
            let code = u8::from(self == Self::FailedExit);
            control
                .write_all(format!("{{\"event\":\"exited\",\"code\":{code}}}\n").as_bytes())
                .await?;
        }
        Ok(())
    }
}

#[tokio::test]
async fn native_cell_launcher_owns_planned_shutdown() {
    for case in [
        Case::Exit,
        Case::Withheld,
        Case::WrongUser,
        Case::WrongArgs,
        Case::WrongImage,
        Case::Kill,
        Case::Release,
        Case::Timeout,
        Case::CleanRefusal,
        Case::StartupError,
        Case::HandoffError,
        Case::OrphanUnconfirmed,
        Case::ConflictingRefusal,
        Case::CleanupError,
    ] {
        let modes: &[Shutdown] = if case == Case::Exit {
            &[
                Shutdown::Planned,
                Shutdown::EofAfterRequest,
                Shutdown::LostBeforeIdle,
                Shutdown::Unplanned,
                Shutdown::MissingStop,
                Shutdown::FailedExit,
            ]
        } else if matches!(
            case,
            Case::StartupError
                | Case::ConflictingRefusal
                | Case::CleanupError
                | Case::OrphanUnconfirmed
        ) {
            &[Shutdown::UncertainCleanup]
        } else {
            &[Shutdown::Planned]
        };
        for &mode in modes {
            timeout(
                Duration::from_secs(5),
                tokio::task::LocalSet::new().run_until(simulated(case, Some(mode))),
            )
            .await
            .unwrap_or_else(|_| panic!("timeout: {case:?} {mode:?}"))
            .unwrap_or_else(|e| panic!("{case:?} {mode:?}: {e:#}"));
        }
    }
}

#[tokio::test]
async fn native_cell_public_caller_loss() {
    for case in [Case::CallerGone, Case::ForcedIo] {
        timeout(
            Duration::from_secs(12),
            tokio::task::LocalSet::new().run_until(simulated(case, Some(Shutdown::Planned))),
        )
        .await
        .unwrap_or_else(|_| panic!("timeout: {case:?}"))
        .unwrap_or_else(|err| panic!("{case:?}: {err:#}"));
    }
}

// Run the actual ignored driver as a separate process with the two live
// socket types. The peer here is a protocol double, never a guest.
#[tokio::test]
#[ignore = "requires the original Alpine store"]
async fn private_relay_rehearsal() -> Result<()> {
    use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
    use std::os::unix::fs::PermissionsExt;
    use tokio::net::UnixListener;
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let rpc = dir.path().join("rpc");
    let control = dir.path().join("control");
    let rpc_listener = UnixListener::bind(&rpc)?;
    let control_listener = UnixListener::bind(&control)?;
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .args(["native_cell_linux_supervisor", "--ignored", "--nocapture"])
        .env_clear()
        .env(
            "WW_TEST_NATIVE_STORE_TAR",
            std::env::var("WW_TEST_NATIVE_STORE_TAR")?,
        )
        .env("WW_TEST_NATIVE_CASE", "exit")
        .env("WW_TEST_NATIVE_SOCKET", rpc)
        .env("WW_TEST_NATIVE_CONTROL", control)
        .env("WW_TEST_NATIVE_ADAPTER_SHA256", Trial::ADAPTER_SHA256)
        .env("WW_TEST_NATIVE_SUPERVISOR_SHA256", Trial::SUPERVISOR_SHA256)
        .kill_on_drop(true)
        .spawn()?;
    timeout(
        Duration::from_secs(15),
        tokio::task::LocalSet::new().run_until(async {
            let (stream, _) = rpc_listener.accept().await?;
            let (relay, _) = control_listener.accept().await?;
            let (r, w) = futures::AsyncReadExt::split(stream.compat());
            let network = VatNetwork::new(r, w, Side::Server, Default::default());
            let count = Rc::new(std::cell::Cell::new(0));
            let backend: backend::Client = capnp_rpc::new_client(Double(Case::Exit, count.clone()));
            let server = ManagedRpc::spawn(ManagedRpcSystem::new(
                Box::new(network),
                Some(backend.client),
            ));
            Shutdown::Planned
                .relay(relay, server.shutdown_handle())
                .await?;
            server.await??;
            ensure!(child.wait().await?.success() && count.get() == 1);
            anyhow::Ok(())
        }),
    )
    .await?
}
