//! Test-only PID0 installation of a live policy Cell. No public registration RPC.
#[path = "policy_cell/acceptance.rs"]
mod acceptance;
#[path = "policy_cell/image.rs"]
mod image;
mod support;
#[path = "support/ticked_executor.rs"]
mod ticked_executor;
pub mod fixture_capnp {
    include!(concat!(env!("OUT_DIR"), "/fixture_capnp.rs"));
}

use anyhow::{ensure, Context, Result};
use authority::{
    auth_capnp::{self, LoginStatus},
    system_capnp::{auth_policy, membrane, runtime},
    Epoch, EpochGuard, KernelReadyGate, TerminalServer,
};
use fixture_capnp::{barrier, registrar};
use rpc::{local_tasks::LocalTaskScope, managed_rpc::ManagedRpc};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, watch, Notify},
    task::{JoinHandle, LocalSet},
    time::timeout,
};

struct Registrar {
    guard: EpochGuard,
    installed: RefCell<Option<oneshot::Sender<auth_policy::Client>>>,
}

impl registrar::Server for Registrar {
    async fn install(
        self: Rc<Self>,
        params: registrar::InstallParams,
        _: registrar::InstallResults,
    ) -> capnp::Result<()> {
        let policy = params.get()?.get_policy()?;
        let epoch = self.guard.receiver.borrow();
        if self.guard.issued_seq != epoch.seq {
            return Err(capnp::Error::failed("stale registration".into()));
        }
        self.installed
            .borrow_mut()
            .take()
            .ok_or_else(|| capnp::Error::failed("duplicate registration".into()))?
            .send(policy)
            .map_err(|_| capnp::Error::disconnected("registration closed".into()))
    }
}

struct Barrier {
    entered: Rc<Notify>,
    epoch: watch::Receiver<Epoch>,
}

impl barrier::Server for Barrier {
    async fn entered(
        self: Rc<Self>,
        _: barrier::EnteredParams,
        _: barrier::EnteredResults,
    ) -> capnp::Result<()> {
        let mut epoch = self.epoch.clone();
        self.entered.notify_one();
        epoch
            .changed()
            .await
            .map_err(|_| capnp::Error::disconnected("epoch closed".into()))
    }
}

struct Kernel {
    worker: JoinHandle<Result<i32>>,
    rpc: ManagedRpc,
    gate: Arc<KernelReadyGate>,
    filesystem: cache::FsCompletion,
    tasks: LocalTaskScope,
    _scope: watch::Sender<()>,
    _image: image::Image,
    _ticked: ticked_executor::TickedExecutor,
}

impl Kernel {
    async fn join(mut self) -> Result<()> {
        let result = self.worker.await;
        self.gate.clear();
        // Outer success certifies RPC teardown even when PID0 disconnected.
        let _driver = self.rpc.shutdown_and_join().await?;
        self.tasks.shutdown();
        self.tasks.wait().await;
        self.filesystem.wait().await?;
        match result {
            Err(e) if e.is_cancelled() => Ok(()),
            other => {
                let status = other??;
                ensure!(status == 0, "PID0 exited {status}");
                Ok(())
            }
        }
    }
}

struct Fixture {
    kernel: Kernel,
    epoch: watch::Sender<Epoch>,
    guard: EpochGuard,
    policy: auth_policy::Client,
    runtime: runtime::Client,
    entered: Rc<Notify>,
}

impl Fixture {
    async fn boot(mode: &str) -> Result<Self> {
        let image = image::Image::new(mode).await?;
        let (epoch, receiver) = watch::channel(Epoch {
            seq: 1,
            head: vec![],
            root: Some(image.root),
        });
        let guard = EpochGuard {
            issued_seq: 1,
            receiver: receiver.clone(),
        };
        let gate = Arc::new(KernelReadyGate::new(receiver.clone()));
        let ticked = ticked_executor::TickedExecutor::new();
        let host = support::filesystem_resources();
        let ownership = support::filesystem_ownership();
        let tree = Arc::new(cell::vfs::CidTree::new(
            image.root,
            image.backend.clone(),
            image.staging.path().to_owned(),
            host.clone(),
            ownership.test_scope().clone(),
        ));
        let cache = cache::PinsetCache::new(
            Arc::new(ww::deployment::RetainedPinner::new(image.backend.clone())),
            1024,
            host.clone(),
        )
        .await?;
        let (builder, mut handles) = cell::Builder::kernel(
            cell::Program::Bytes(std::fs::read("target/policy-cell/kernel.wasm")?),
            tokio::io::empty(),
            tokio::io::sink(),
            tokio::io::stderr(),
            tree,
            gate.clone(),
            ownership,
        );
        let filesystem = builder.filesystem_completion();
        let mut pid0 = builder
            .with_runtime_engine(ticked.runtime_engine())
            .with_cache(cache::CacheMode::Shared(Arc::new(cache)))
            .with_env(vec![format!("WW_ROOT=/ipfs/{}", image.root)])
            .build()
            .await?;
        let runtime = ww::launcher::create_runtime_client(
            false,
            guard.clone(),
            ticked.runtime_engine(),
            None,
            rpc::CachePolicy::Shared,
            host,
        );
        let (install, mut installed) = oneshot::channel();
        let registrar: registrar::Client = capnp_rpc::new_client(Registrar {
            guard: guard.clone(),
            installed: RefCell::new(Some(install)),
        });
        let entered = Rc::new(Notify::new());
        let barrier: barrier::Client = capnp_rpc::new_client(Barrier {
            entered: entered.clone(),
            epoch: receiver.clone(),
        });
        let extras = rpc::NamedCapabilities::try_from_pairs([
            ("register", registrar.client),
            ("barrier", barrier.client),
        ])?;
        let (reader, writer) = handles
            .take_host_split()
            .context("missing PID0 transport")?;
        let (scope, scope_rx) = watch::channel(());
        let tasks = LocalTaskScope::enter();
        let rpc = rpc::graft::build_kernel_membrane_rpc(
            reader,
            writer,
            rpc::NetworkState::from_peer_id(vec![1, 2, 3]),
            tokio::sync::mpsc::channel(1).0,
            receiver,
            gate.clone(),
            None,
            libp2p_stream::Behaviour::new().new_control(),
            None,
            runtime.clone(),
            extras,
            vec![],
            guard.issued_seq,
            scope_rx,
        );
        let (committed, ready) = oneshot::channel();
        let worker = tokio::task::spawn_local(async move {
            pid0.run_status_borrowed(|| {
                let _ = committed.send(());
            })
            .await
        });
        let kernel = Kernel {
            worker,
            rpc,
            gate,
            filesystem,
            tasks,
            _scope: scope,
            _image: image,
            _ticked: ticked,
        };
        // Initialization must include successful registration. Never wait for
        // a late registration once the kernel has declared readiness.
        if ready.await.is_err() {
            assert!(!kernel.gate.is_ready());
            assert!(installed.try_recv().is_err());
            kernel.join().await.context("PID0 initialization failed")?;
            anyhow::bail!("PID0 returned success without initialization");
        }
        ensure!(kernel.gate.is_ready(), "PID0 did not commit readiness");
        let policy = installed
            .try_recv()
            .context("PID0 omitted policy registration")?;
        Ok(Self {
            kernel,
            epoch,
            guard,
            policy,
            runtime,
            entered,
        })
    }

    fn terminal(&self) -> auth_capnp::terminal::Client<membrane::Owned> {
        capnp_rpc::new_client(TerminalServer::with_policy_cell(
            self.guard.clone(),
            self.policy.clone(),
        ))
    }

    async fn entered(&self) {
        self.entered.notified().await;
    }

    fn advance_epoch(&self) {
        self.epoch.send_modify(|epoch| epoch.seq += 1);
        assert!(!self.kernel.gate.is_ready());
    }

    async fn shutdown(self) -> Result<()> {
        self.kernel.worker.abort();
        self.kernel.join().await
    }
}

#[tokio::test]
async fn stale_registrar_rejects_first_install() {
    struct Policy;
    impl auth_policy::Server for Policy {}
    let (epoch, receiver) = watch::channel(Epoch::zero());
    let (tx, mut installed) = oneshot::channel();
    let register: registrar::Client = capnp_rpc::new_client(Registrar {
        guard: EpochGuard {
            issued_seq: 0,
            receiver,
        },
        installed: RefCell::new(Some(tx)),
    });
    let mut request = register.install_request();
    request.get().set_policy(capnp_rpc::new_client(Policy));
    epoch.send_modify(|epoch| epoch.seq += 1);
    let error = request.send().promise.await.err().expect("stale install");
    assert!(error.to_string().contains("stale registration"));
    assert!(installed.try_recv().is_err());
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn failed_policy_start_never_commits_readiness() -> Result<()> {
    timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(async {
            let err = Fixture::boot("fail-start")
                .await
                .err()
                .context("unexpected readiness")?;
            ensure!(
                format!("{err:#}").contains("policy exited before readiness"),
                "{err:#}"
            );
            Ok(())
        }),
    )
    .await?
}

#[tokio::test]
#[ignore = "requires make policy-cell-probes"]
async fn policy_exit_fails_closed() -> Result<()> {
    timeout(
        Duration::from_secs(120),
        LocalSet::new().run_until(async {
            let fixture = Fixture::boot("exit").await?;
            let terminal = fixture.terminal();
            assert_eq!(
                acceptance::login(&terminal, 3).await.err(),
                Some(LoginStatus::BackendUnavailable)
            );
            let gate = fixture.kernel.gate.clone();
            let failure = fixture
                .kernel
                .join()
                .await
                .expect_err("policy exit must stop PID0");
            ensure!(
                failure
                    .to_string()
                    .contains("guest returned non-zero exit status"),
                "{failure:#}"
            );
            assert!(!gate.is_ready());
            assert_eq!(
                acceptance::login(&terminal, 3).await.err(),
                Some(LoginStatus::BackendUnavailable)
            );
            Ok(())
        }),
    )
    .await?
}
