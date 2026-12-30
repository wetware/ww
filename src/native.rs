//! Native grants use Terminal's committed owner and the Host's Process facade.
//! One private supervisor can enforce limits for one process tree at a time.
mod control;
#[cfg(test)]
mod driver;
#[cfg(test)]
mod trial;
#[cfg(test)]
use trial::TrialImage;

use crate::launcher::{current_epoch, Dispatch};
use crate::native_capnp::native_executor as supervisor;
use crate::system_capnp::executor;
use anyhow::{ensure, Result};
use authority::{EpochGuard, UserId};
use capnp::capability::Promise;
use rpc::{outbound::OutboundRegistry, CellInstanceId};
#[cfg(test)]
use std::cell::Cell;
use std::{rc::Rc, sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[cfg(all(feature = "native-cells", target_os = "linux"))]
pub use native_protocol::launcher;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub memory_bytes: u64,
    pub pids_max: u64,
    pub cpu_quota_micros: u64,
    pub cpu_period_micros: u64,
    pub nofile: u64,
    pub wall_millis: u64,
}

fn failed(message: impl ToString) -> capnp::Error {
    capnp::Error::failed(message.to_string())
}

impl Limits {
    fn check(&self) -> capnp::Result<()> {
        if (1..=i64::MAX as u64).contains(&self.memory_bytes)
            && (1..=i64::MAX as u64).contains(&self.pids_max)
            && (1000..=i64::MAX as u64).contains(&self.cpu_quota_micros)
            && (1000..=1_000_000).contains(&self.cpu_period_micros)
            && (32..=1_048_576).contains(&self.nofile)
            && (1..=86_400_000).contains(&self.wall_millis)
        {
            Ok(())
        } else {
            Err(failed("invalid native ceilings"))
        }
    }

    pub(crate) fn restrict(self, request: Restrictions) -> capnp::Result<Self> {
        let (quota, period) = request
            .rate
            .unwrap_or((self.cpu_quota_micros, self.cpu_period_micros));
        if period != self.cpu_period_micros {
            return Err(failed("native CPU period mismatch"));
        }
        let requested = Self {
            memory_bytes: request.memory_bytes.unwrap_or(self.memory_bytes),
            pids_max: request.pids_max.unwrap_or(self.pids_max),
            cpu_quota_micros: quota,
            cpu_period_micros: period,
            nofile: request.nofile.unwrap_or(self.nofile),
            wall_millis: request.wall_millis.unwrap_or(self.wall_millis),
        };
        // Invalid values must not disappear behind a smaller inherited limit.
        requested.check()?;
        Ok(Self {
            memory_bytes: self.memory_bytes.min(requested.memory_bytes),
            pids_max: self.pids_max.min(requested.pids_max),
            cpu_quota_micros: self.cpu_quota_micros.min(quota),
            cpu_period_micros: period,
            nofile: self.nofile.min(requested.nofile),
            wall_millis: self.wall_millis.min(requested.wall_millis),
        })
    }

    pub(crate) fn intersect(
        self,
        wire: crate::system_capnp::resource_limits::Reader<'_>,
    ) -> capnp::Result<Self> {
        if wire.has_wasm() {
            return Err(failed("Wasm limits unavailable for native"));
        }
        self.restrict(Restrictions::read(wire)?)
    }
}

impl Restrictions {
    pub(crate) fn read(
        wire: crate::system_capnp::resource_limits::Reader<'_>,
    ) -> capnp::Result<Self> {
        let p = wire.get_native()?;
        let rate = if p.has_rate() {
            let rate = p.get_rate()?;
            Some((rate.get_quota_micros(), rate.get_period_micros()))
        } else {
            None
        };
        use crate::launcher::read_limit as read;
        Ok(Restrictions {
            memory_bytes: read(p.get_memory_bytes()?)?,
            pids_max: read(p.get_pids_max()?)?,
            rate,
            nofile: read(p.get_nofile()?)?,
            wall_millis: read(p.get_wall_millis()?)?,
        })
    }
}

#[derive(Default)]
pub(crate) struct Restrictions {
    pub memory_bytes: Option<u64>,
    pub pids_max: Option<u64>,
    pub rate: Option<(u64, u64)>,
    pub nofile: Option<u64>,
    pub wall_millis: Option<u64>,
}

/// Operator-selected prepared linux/arm64 profile. Prepared archives never receive a Membrane.
pub struct Job {
    pub reference: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub adapter_sha256: String,
    pub default_argv: Vec<String>,
    pub(crate) fixed_command: bool,
    pub limits: Limits,
}

fn sha256(hex: &str) -> bool {
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(sha256)
}

#[derive(Clone)]
pub struct Allocation(Rc<Binding>);

impl Allocation {
    pub(crate) fn limits(&self) -> Limits {
        self.0.job.limits
    }

    pub(crate) fn identity(&self) -> capnp::Result<cid::Cid> {
        self.0.job.identity()
    }
}

struct Binding {
    job: Job,
    // All grants and their descendants share this reservation and endpoint.
    permit: Arc<Semaphore>,
    bootstrap: supervisor::Client,
    // A controlled transaction owns the driver outside the grant.
    _driver: Option<rpc::managed_rpc::ManagedRpc>,
}

impl Job {
    /// Bind an ordinary command to operator-approved prepared inputs.
    /// The public spawn request can omit argv or repeat the exact command.
    pub fn fixed(
        reference: String,
        manifest_digest: String,
        config_digest: String,
        adapter_sha256: String,
        default_argv: Vec<String>,
        limits: Limits,
    ) -> Self {
        Self {
            reference,
            manifest_digest,
            config_digest,
            adapter_sha256,
            default_argv,
            limits,
            fixed_command: true,
        }
    }

    fn identity(&self) -> capnp::Result<cid::Cid> {
        Ok(
            native_oci::ContainerImage::from_digest(&self.manifest_digest, "linux/arm64")
                .map_err(failed)?
                .manifest(),
        )
    }

    async fn verify(
        &self,
        stream: impl futures::AsyncRead + futures::AsyncWrite + 'static,
    ) -> Result<rpc::vat_dial::VatDial<supervisor::Client>> {
        let (_, index) = native_oci::pinned(&self.reference)?;
        ensure!(
            digest(&self.manifest_digest)
                && digest(&self.config_digest)
                && sha256(&self.adapter_sha256),
            "invalid native image pins"
        );
        ensure!(
            self.default_argv
                .first()
                .is_some_and(|s| s.starts_with('/'))
                && self.default_argv.iter().all(|s| !s.contains('\0')),
            "invalid prepared command"
        );
        self.limits.check()?;
        let vat = rpc::vat_dial::connect::<_, supervisor::Client>(stream);
        let reply = tokio::time::timeout(
            Duration::from_secs(10),
            vat.bootstrap.image_request().send().promise,
        )
        .await??;
        let image = reply.get()?;
        ensure!(
            image.get_digest()?.to_str()? == index
                && image.get_platform()?.to_str()? == "linux/arm64"
                && image.get_manifest_digest()?.to_str()? == self.manifest_digest
                && image.get_config_digest()?.to_str()? == self.config_digest
                && image.get_cell_sha256()?.to_str()? == self.adapter_sha256
                && image.get_supports_wall_limit(),
            "native supervisor does not match approved profile"
        );
        Ok(vat)
    }

    /// The caller must pin the supervisor and choose the matching bootstrap mode
    /// before supplying the private stream. Every allocation gets one slot.
    pub async fn connect(
        self,
        stream: impl futures::AsyncRead + futures::AsyncWrite + 'static,
    ) -> Result<Allocation> {
        let vat = self.verify(stream).await?;
        Ok(self.bind(vat.bootstrap, Some(vat.driver)))
    }

    fn bind(
        self,
        bootstrap: supervisor::Client,
        driver: Option<rpc::managed_rpc::ManagedRpc>,
    ) -> Allocation {
        Allocation(Rc::new(Binding {
            job: self,
            permit: Arc::new(Semaphore::new(1)),
            bootstrap,
            _driver: driver,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct Grant {
    allocation: Allocation,
    guard: EpochGuard,
    owner: UserId,
    registry: OutboundRegistry,
    limits: Limits,
    dispatch: Dispatch,
}

impl Grant {
    pub(crate) fn with_single_use(mut self, single_use: bool) -> Self {
        self.dispatch = self.dispatch.restrict(single_use);
        self
    }

    pub(crate) fn new(
        allocation: Allocation,
        limits: Limits,
        guard: EpochGuard,
        owner: UserId,
        registry: OutboundRegistry,
    ) -> Self {
        Self {
            limits,
            allocation,
            guard,
            owner,
            registry,
            dispatch: Dispatch::default(),
        }
    }
}

#[allow(refining_impl_trait)]
impl executor::Server for Grant {
    fn executable_cid(
        self: Rc<Self>,
        _: executor::ExecutableCidParams,
        mut results: executor::ExecutableCidResults,
    ) -> Promise<(), capnp::Error> {
        capnp_rpc::pry!(self.guard.check());
        let cid = capnp_rpc::pry!(self.allocation.identity());
        results.get().set_cid(&cid.to_bytes());
        Promise::ok(())
    }

    fn with_limits(
        self: Rc<Self>,
        params: executor::WithLimitsParams,
        mut results: executor::WithLimitsResults,
    ) -> Promise<(), capnp::Error> {
        let p = capnp_rpc::pry!(params.get());
        let mut grant = (*self).clone();
        grant.limits = capnp_rpc::pry!(grant.limits.intersect(capnp_rpc::pry!(p.get_limits())));
        grant = grant.with_single_use(p.get_single_use());
        let _current = capnp_rpc::pry!(current_epoch(&self.guard));
        results.get().set_executor(capnp_rpc::new_client(grant));
        Promise::ok(())
    }

    fn spawn(
        self: Rc<Self>,
        params: executor::SpawnParams,
        mut results: executor::SpawnResults,
    ) -> Promise<(), capnp::Error> {
        capnp_rpc::pry!(self.guard.check());
        let parent = params
            .hook
            .invocation_origin()
            .as_ref()
            .and_then(|origin| self.registry.resolve_instance_id(origin));
        Promise::from_future(async move {
            let binding = &self.allocation.0;
            let job = &binding.job;
            let p = params.get()?;
            if p.has_membrane() {
                return Err(failed("native launch denied"));
            }
            let mut args = crate::launcher::read_text_list(p.get_args()?)?;
            let env = crate::launcher::read_text_list(p.get_env()?)?;
            if args.is_empty() {
                args.clone_from(&job.default_argv);
            }
            let mut keys = std::collections::HashSet::new();
            if job.fixed_command && (args != job.default_argv || !env.is_empty()) {
                return Err(failed("native launch denied"));
            }
            if !env.iter().all(|entry| {
                entry
                    .split_once('=')
                    .is_some_and(|(key, _)| !key.is_empty() && keys.insert(key))
            }) || !args.first().is_some_and(|s| s.starts_with('/'))
                || args.iter().chain(&env).any(|s| s.contains('\0'))
            {
                return Err(failed("native launch denied"));
            }
            self.guard.check()?;
            self.dispatch.check()?;
            let permit = binding
                .permit
                .clone()
                .try_acquire_owned()
                .map_err(|_| capnp::Error::overloaded("native capacity exhausted".into()))?;
            let mut request = binding.bootstrap.spawn_request();
            {
                let mut out = request.get();
                let mut argv = out.reborrow().init_args(args.len() as u32);
                for (i, s) in args.into_iter().enumerate() {
                    argv.set(i as u32, s);
                }
                let mut overrides = out.reborrow().init_env(env.len() as u32);
                for (i, s) in env.into_iter().enumerate() {
                    overrides.set(i as u32, s);
                }
                out.set_cwd("/");
                out.set_accept_clean_refusal(true);
                out.set_pipe_stderr(p.get_pipe_stderr());
                let mut limits = out.init_limits();
                limits.set_memory_bytes(self.limits.memory_bytes);
                limits.set_pids_max(self.limits.pids_max);
                limits.set_cpu_quota_micros(self.limits.cpu_quota_micros);
                limits.set_cpu_period_micros(self.limits.cpu_period_micros);
                limits.set_nofile(self.limits.nofile);
                limits.set_wall_millis(self.limits.wall_millis);
            }
            let pending = {
                let _current = current_epoch(&self.guard)?;
                self.dispatch.consume()?;
                #[cfg(test)]
                EVENTS.with(|events| events.borrow_mut().dispatches += 1);
                request.send().promise
            };
            // Keep driving the private handoff even if the caller disconnects.
            // Dropping an unpublished ProcessImpl requests tree termination.
            let admission = Admission {
                allocation: self.allocation.clone(),
                permit: Reservation(Some(permit)),
                owner: self.owner,
                parent,
            };
            let (id, host) = tokio::task::spawn_local(admission.start(pending))
                .await
                .map_err(failed)??;
            let _current = current_epoch(&self.guard)?;
            results.get().init_instance_id().set_bytes(id.as_bytes());
            results.get().set_process(capnp_rpc::new_client(host));
            Ok(())
        })
    }
}

// Unwinding, cancellation, a malformed response and uncertain cleanup all
// quarantine this slot. Only positive supervisor evidence releases it.
struct Reservation(Option<OwnedSemaphorePermit>);

impl Reservation {
    fn release(mut self) {
        drop(self.0.take());
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            permit.semaphore().close();
            permit.forget();
        }
    }
}

struct Admission {
    allocation: Allocation,
    permit: Reservation,
    owner: UserId,
    parent: Option<CellInstanceId>,
}

// Observe the actual slot and private outcomes on
// the controlled fixture's dedicated LocalSet, without using logs for control.
#[cfg(test)]
#[derive(Default, Debug, Clone, Copy, PartialEq)]
struct Events {
    dispatches: usize,
    refusals: usize,
    waits: usize,
    exit: Option<i32>,
    closed: bool,
}

#[cfg(test)]
thread_local! {
    static EVENTS: std::cell::RefCell<Events> = Default::default();
    pub(crate) static CLEANED_IDENTITY: Cell<Option<(UserId, Option<CellInstanceId>)>> = const { Cell::new(None) };
}

impl Admission {
    async fn start(
        self,
        pending: Promise<
            capnp::capability::Response<supervisor::spawn_results::Owned>,
            capnp::Error,
        >,
    ) -> capnp::Result<(CellInstanceId, rpc::ProcessImpl)> {
        let Self {
            allocation,
            permit,
            owner,
            parent,
        } = self;
        let reply = pending.await?;
        let child = reply.get()?;
        if child.has_clean_refusal() {
            if child.has_process() || child.has_instance_id() {
                return Err(failed("ambiguous native spawn result"));
            }
            // Validate the refusal pointer. Private diagnostics may contain
            // provider paths and are never forwarded or used for admission.
            child.get_clean_refusal()?.get_reason()?.to_str()?;
            #[cfg(test)]
            EVENTS.with(|events| events.borrow_mut().refusals += 1);
            permit.release();
            return Err(failed("native supervisor refused startup"));
        }
        let id =
            CellInstanceId::from_bytes(child.get_instance_id()?.get_bytes()?).map_err(failed)?;
        let process = child.get_process()?;
        let (publish, cleanup) = rpc::cleanup_channel();
        let (tx, mut terminate) = tokio::sync::watch::channel(false);
        let terminate_handle = rpc::TerminationHandle::new(tx);
        let handoff = async {
            let (stdin, stdout, stderr) = tokio::try_join!(
                process.stdin_request().send().promise,
                process.stdout_request().send().promise,
                process.stderr_request().send().promise,
            )?;
            let stdin = stdin.get()?.get_stream()?;
            let stdout = stdout.get()?.get_stream()?;
            let stderr = stderr.get()?.get_stream()?;
            capnp::Result::Ok(rpc::ProcessImpl::new(
                stdin,
                stdout,
                stderr,
                cleanup,
                terminate_handle.clone(),
            ))
        };
        // A valid private Process already owns a writable tree. Even if a
        // stream cannot be handed off, keep observing that same Process.
        let host = match tokio::time::timeout(Duration::from_secs(5), handoff)
            .await
            .unwrap_or_else(|_| Err(failed("native stream handoff timed out")))
        {
            Ok(host) => Ok(host),
            Err(error) => {
                terminate_handle.request();
                Err(error)
            }
        };
        let mut wait = process.wait_request().send().promise;
        let lifecycle = async move {
            // Keep the private driver alive independently of the granting epoch.
            let _allocation = allocation;
            let result = tokio::select! {
                result = &mut wait => result,
                _ = terminate.changed() => {
                    let kill = process.kill_request().send().promise;
                    tokio::select! { result = &mut wait => result, _ = kill => wait.await }
                }
            };
            match result.and_then(|r| Ok(r.get()?.get_exit_code())) {
                Ok(code) => {
                    tracing::debug!(%id,?owner,?parent,code,"native Cell cleaned");
                    #[cfg(test)]
                    CLEANED_IDENTITY.set(Some((owner, parent)));
                    #[cfg(test)]
                    EVENTS.with(|events| {
                        let mut events = events.borrow_mut();
                        events.waits += 1;
                        events.exit = Some(code);
                    });
                    permit.release();
                    publish.cleaned(code);
                }
                Err(error) => {
                    tracing::warn!(%id,?owner,?parent,%error,"native cleanup unconfirmed")
                }
            }
        };
        match host {
            Ok(host) => {
                tokio::task::spawn_local(lifecycle);
                Ok((id, host))
            }
            Err(error) => {
                // There is no public wait observer. A timeout drops the
                // reservation without releasing the supervisor slot.
                if tokio::time::timeout(Duration::from_secs(10), lifecycle)
                    .await
                    .is_err()
                {
                    tracing::warn!(%id, "unpublished native Cell cleanup timed out");
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
pub(crate) struct Trial;

#[cfg(test)]
impl Trial {
    fn check_sockets(paths: Vec<std::path::PathBuf>) -> Result<()> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if paths.is_empty() {
            anyhow::bail!("missing private socket");
        }
        let mut unique = std::collections::HashSet::new();

        for path in paths {
            let path = path.canonicalize()?;
            let dir = path
                .parent()
                .ok_or_else(|| anyhow::anyhow!("invalid native socket"))?
                .metadata()?;
            let socket = path.metadata()?;
            // SAFETY: geteuid has no preconditions.
            let uid = unsafe { libc::geteuid() };
            ensure!(
                dir.uid() == uid
                    && dir.mode() & 0o077 == 0
                    && socket.uid() == uid
                    && socket.file_type().is_socket()
                    && unique.insert((socket.dev(), socket.ino())),
                "expected distinct private native trial sockets"
            );
        }
        Ok(())
    }

    pub(crate) fn job() -> Job {
        Self::ALPINE.job()
    }

    pub(crate) fn allocation() -> Allocation {
        Self::job().bind(
            capnp_rpc::new_future_client(async { Err(failed("unreachable supervisor")) }),
            None,
        )
    }
}
