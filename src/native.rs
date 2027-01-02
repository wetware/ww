//! Native grants use Terminal's committed owner and the Host's Process facade.
//! One private supervisor can enforce limits for one process tree at a time.
mod control;
mod operator;
mod output;
mod receipt;
pub use operator::Operator;
use receipt::Receipt;
use serde_json::json;
#[cfg(test)]
mod driver;
#[cfg(test)]
mod lending_tests;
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

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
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
#[derive(Clone)]
pub struct Job {
    pub reference: String,
    pub manifest_digest: String,
    pub config_digest: String,
    pub adapter_sha256: String,
    pub default_argv: Vec<String>,
    pub(crate) fixed_command: bool,
    receipt: Option<Arc<Receipt>>,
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
    pub(crate) fn prepared(operator: Arc<Operator>, limits: Limits) -> Self {
        let mut job = operator.job.clone();
        job.limits = limits;
        Self(Rc::new(Binding {
            job,
            permit: operator.slot.clone(),
            endpoint: Endpoint::Prepared(operator),
            _driver: None,
        }))
    }

    pub(crate) fn single_use(&self) -> bool {
        matches!(&self.0.endpoint, Endpoint::Prepared(op) if op.once())
    }

    pub(crate) fn limits(&self) -> Limits {
        self.0.job.limits
    }

    pub(crate) fn identity(&self) -> capnp::Result<cid::Cid> {
        self.0.job.identity()
    }
}

enum Endpoint {
    Prepared(Arc<Operator>),
    Connected(supervisor::Client),
}

struct Binding {
    job: Job,
    // All grants and their descendants share this reservation and endpoint.
    permit: Arc<Semaphore>,
    endpoint: Endpoint,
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
            receipt: None,
        }
    }

    fn image(&self) -> capnp::Result<native_oci::ContainerImage> {
        native_oci::ContainerImage::from_digest(&self.manifest_digest, native_oci::PLATFORM)
            .map_err(failed)
    }

    fn identity(&self) -> capnp::Result<cid::Cid> {
        Ok(self.image()?.manifest())
    }

    fn validate(&self) -> Result<&str> {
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
        self.identity()?;
        Ok(index)
    }

    async fn verify(
        &self,
        stream: impl futures::AsyncRead + futures::AsyncWrite + 'static,
    ) -> Result<rpc::vat_dial::VatDial<supervisor::Client>> {
        let index = self.validate()?;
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
            endpoint: Endpoint::Connected(bootstrap),
            _driver: driver,
        }))
    }
}

#[derive(Clone)]
pub(crate) struct Grant {
    allocation: Allocation,
    // A portable identity belongs to the grant, never to a shared allocation.
    // Only exact prepared bindings are issuable today.
    portable_root: Option<cid::Cid>,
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
            portable_root: None,
            guard,
            owner,
            registry,
            dispatch: Dispatch::default(),
        }
    }

    fn identity(&self) -> capnp::Result<(cid::Cid, native_oci::ContainerImage)> {
        let image = self.allocation.0.job.image()?;
        Ok((
            self.portable_root.unwrap_or_else(|| image.manifest()),
            image,
        ))
    }

    pub(crate) fn write_loaded(
        &self,
        mut loaded: crate::system_capnp::load_outcome::loaded::Builder<'_>,
    ) -> capnp::Result<()> {
        let (cid, image) = self.identity()?;
        loaded.reborrow().set_executable_cid(&cid.to_bytes());
        let mut resolved = loaded.init_resolved_container();
        resolved.set_manifest(&image.manifest().to_bytes());
        resolved.set_platform(image.platform());
        Ok(())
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
        let (cid, _) = capnp_rpc::pry!(self.identity());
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
            let call = Invocation {
                args,
                env,
                parent,
                pipe_stderr: p.get_pipe_stderr(),
            };
            let (id, host) = match &binding.endpoint {
                Endpoint::Connected(bootstrap) => self.send(bootstrap, call, permit, None).await?,
                Endpoint::Prepared(operator) => self.launch(operator.clone(), call, permit).await?,
            };
            let _current = current_epoch(&self.guard)?;
            results.get().init_instance_id().set_bytes(id.as_bytes());
            results.get().set_process(capnp_rpc::new_client(host));
            Ok(())
        })
    }
}

struct Invocation {
    args: Vec<String>,
    env: Vec<String>,
    parent: Option<CellInstanceId>,
    pipe_stderr: bool,
}

type Spawned = (CellInstanceId, rpc::ProcessImpl);
type Deferred = tokio::sync::oneshot::Sender<(rpc::CleanupPublisher, i32)>;

impl Grant {
    fn reservation_detail(&self) -> capnp::Result<serde_json::Value> {
        let (cid, image) = self.identity()?;
        Ok(json!({
            "owner": hex::encode(self.owner.to_bytes()),
            "manifest": self.allocation.0.job.manifest_digest,
            "executable_cid": cid.to_string(),
            "manifest_cid": image.manifest().to_string(),
            "platform": image.platform(),
        }))
    }

    // An owning task spans private dispatch through launcher reap. Abandoning
    // the public spawn cannot abandon the transaction or release its slot.
    async fn launch(
        self: &Rc<Self>,
        op: Arc<Operator>,
        call: Invocation,
        permit: OwnedSemaphorePermit,
    ) -> capnp::Result<Spawned> {
        let detail = self.reservation_detail()?;
        let reservation = Reservation(Some(permit));
        let (reply, result) = tokio::sync::oneshot::channel();
        let mut grant = (**self).clone();
        let mut job = grant.allocation.0.job.clone();
        let task = tokio::task::spawn_local(async move {
            if reply.is_closed() || grant.guard.check().is_err() {
                reservation.release();
                return;
            }
            let receipt = Receipt::new(op.clone());
            receipt.note("reserved", detail);
            job.receipt = Some(receipt.clone());
            let (finish, mut deferred) = tokio::sync::oneshot::channel();
            let outcome = op
                .run(job, move |allocation| async move {
                    if reply.is_closed() {
                        return Ok(());
                    }
                    grant.allocation = allocation;
                    let binding = &grant.allocation.0;
                    let Endpoint::Connected(bootstrap) = &binding.endpoint else {
                        anyhow::bail!("missing supervisor");
                    };
                    let inner = binding.permit.clone().try_acquire_owned()?;
                    let spawned = grant.send(bootstrap, call, inner, Some(finish)).await;
                    // An unpublished Process requests termination on drop.
                    let _ = reply.send(spawned);
                    Ok(())
                })
                .await;
            match outcome {
                Ok(()) => {
                    receipt.note("reaped", json!(null));
                    reservation.release();
                    receipt.note("released", json!(null));
                    receipt.save();
                    if let Ok((publish, code)) = deferred.try_recv() {
                        publish.cleaned(code);
                    }
                    tracing::debug!("native launcher reaped, capacity released");
                }
                Err(error) => {
                    drop(reservation);
                    receipt.note("quarantined", json!(null));
                    receipt.save();
                    tracing::warn!(%error, "native launcher unconfirmed, capacity quarantined");
                }
            }
        });
        let result = result
            .await
            .unwrap_or_else(|_| Err(failed("native launcher unavailable")));
        if result.is_err() {
            // Complete a typed refusal's launcher teardown before allowing a retry.
            task.await.map_err(failed)?;
        }
        result
    }

    async fn send(
        &self,
        bootstrap: &supervisor::Client,
        call: Invocation,
        permit: OwnedSemaphorePermit,
        deferred: Option<Deferred>,
    ) -> capnp::Result<Spawned> {
        let Invocation {
            args,
            env,
            parent,
            pipe_stderr,
        } = call;
        let mut request = bootstrap.spawn_request();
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
            out.set_pipe_stderr(pipe_stderr);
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
            if let Some(log) = &self.allocation.0.job.receipt {
                log.note("dispatch", json!({"parent":parent.map(|p| p.to_string()),"wall_millis":self.limits.wall_millis}));
            }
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
            deferred,
        };
        tokio::task::spawn_local(admission.start(pending))
            .await
            .map_err(failed)?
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
    deferred: Option<Deferred>,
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
            deferred,
            allocation,
            permit,
            owner,
            parent,
        } = self;
        let receipt = allocation.0.job.receipt.clone();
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
            if let Some(log) = &receipt {
                log.note("clean-refusal", json!(null));
            }
            permit.release();
            return Err(failed("native supervisor refused startup"));
        }
        let id =
            CellInstanceId::from_bytes(child.get_instance_id()?.get_bytes()?).map_err(failed)?;
        let process = child.get_process()?;
        if let Some(log) = &receipt {
            log.note("admitted", json!(id.to_string()));
        }
        let (publish, cleanup) = rpc::cleanup_channel();
        let (tx, mut terminate) = tokio::sync::watch::channel(false);
        let terminate_handle = rpc::TerminationHandle::new(tx);
        let mut drains = Vec::new();
        let handoff = async {
            let (stdin, stdout, stderr) = tokio::try_join!(
                process.stdin_request().send().promise,
                process.stdout_request().send().promise,
                process.stderr_request().send().promise,
            )?;
            let stdin = stdin.get()?.get_stream()?;
            let stdout = stdout.get()?.get_stream()?;
            let stderr = stderr.get()?.get_stream()?;
            let (stdout, stderr) = if deferred.is_some() {
                (
                    output::buffer(stdout, &mut drains),
                    output::buffer(stderr, &mut drains),
                )
            } else {
                (stdout, stderr)
            };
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
            let observe = async {
                let result = tokio::select! {
                    result = &mut wait => result,
                    _ = terminate.changed() => {
                        if let Some(log) = &receipt { log.note("termination-request", json!(id.to_string())); }
                        let kill = process.kill_request().send().promise;
                        tokio::select! { result = &mut wait => result, _ = kill => wait.await }
                    }
                };
                let code = result?.get()?.get_exit_code();
                if let Some(log) = &receipt {
                    log.note("private-wait", json!(code));
                }
                Ok(code)
            };
            let (result, delivered) =
                output::observe(observe, drains, Duration::from_secs(5)).await;
            match result {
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
                    if let Some(deferred) = deferred {
                        if let Some(log) = &receipt {
                            log.note("output-complete", json!(delivered));
                        }
                        let _ = deferred.send((publish, code));
                        permit.release();
                    } else {
                        permit.release();
                        publish.cleaned(code);
                    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn portable_identity_stays_with_each_grant_and_its_descendants() -> anyhow::Result<()> {
        use crate::system_capnp::load_outcome;
        let allocation = Trial::allocation();
        let manifest = allocation.identity()?;
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let prepared = Grant::new(
            allocation.clone(),
            allocation.limits(),
            EpochGuard::fixed(authority::Epoch::zero()),
            UserId::from_public_key(&key.verifying_key())?,
            OutboundRegistry::default(),
        );
        // Model already verified bindings only in this test. No resolver or
        // issuance path accepts these roots and no supervisor is reachable.
        let root = native_oci::digest_cid(native_oci::pinned(&allocation.0.job.reference)?.1)?;
        assert_ne!(root, manifest);
        let other = native_oci::digest_cid(&format!("sha256:{}", "ab".repeat(32)))?;
        for portable_root in [Some(root), Some(other), Some(manifest), None] {
            let grant = Grant {
                portable_root,
                ..prepared.clone()
            };
            let public = portable_root.unwrap_or(manifest);
            let expected = public.to_bytes();
            let detail = grant.reservation_detail()?;
            assert_eq!(detail["executable_cid"], public.to_string());
            assert_eq!(detail["manifest_cid"], manifest.to_string());
            assert_eq!(detail["platform"], "linux/arm64");
            assert_eq!(detail["manifest"], allocation.0.job.manifest_digest);
            assert_eq!(detail["owner"], hex::encode(prepared.owner.to_bytes()));
            let mut message = capnp::message::Builder::new_default();
            grant.write_loaded(message.init_root::<load_outcome::Builder>().init_loaded())?;
            let load_outcome::Loaded(loaded) = message
                .get_root_as_reader::<load_outcome::Reader>()?
                .which()?
            else {
                panic!("expected a loaded container");
            };
            assert_eq!(loaded.get_executable_cid()?, expected);
            let resolved = loaded.get_resolved_container()?;
            assert_eq!(resolved.get_manifest()?, manifest.to_bytes());
            assert_eq!(resolved.get_platform()?.to_str()?, "linux/arm64");
            let executor: executor::Client = capnp_rpc::new_client(grant);
            let mut narrow = executor.with_limits_request();
            narrow.get().set_single_use(true);
            let child = narrow.send().promise.await?.get()?.get_executor()?;
            for binding in [executor, child] {
                let reply = binding.executable_cid_request().send().promise.await?;
                assert_eq!(reply.get()?.get_cid()?, expected);
            }
        }
        Ok(())
    }

    const LIMITS: Limits = Limits {
        memory_bytes: 64 << 20,
        pids_max: 16,
        cpu_quota_micros: 50_000,
        cpu_period_micros: 100_000,
        nofile: 128,
        wall_millis: 10_000,
    };

    #[test]
    fn with_limits_can_only_narrow_the_operator_ceiling() {
        let wider = Restrictions {
            memory_bytes: Some(1 << 30),
            pids_max: Some(1024),
            rate: Some((200_000, 100_000)),
            nofile: Some(4096),
            wall_millis: Some(90_000),
        };
        assert_eq!(LIMITS.restrict(wider).unwrap(), LIMITS);
        let narrower = Restrictions {
            memory_bytes: Some(32 << 20),
            pids_max: Some(8),
            rate: Some((25_000, 100_000)),
            nofile: Some(64),
            wall_millis: Some(5_000),
        };
        assert_eq!(
            LIMITS.restrict(narrower).unwrap(),
            Limits {
                memory_bytes: 32 << 20,
                pids_max: 8,
                cpu_quota_micros: 25_000,
                cpu_period_micros: 100_000,
                nofile: 64,
                wall_millis: 5_000,
            }
        );
        let changed_period = Restrictions {
            rate: Some((50_000, 50_000)),
            ..Default::default()
        };
        assert!(LIMITS.restrict(changed_period).is_err());
        let zero = Restrictions {
            pids_max: Some(0),
            ..Default::default()
        };
        assert!(LIMITS.restrict(zero).is_err());
    }
}
