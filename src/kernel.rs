//! Host-side prepared kernel generations and runtime identity.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use authority::EpochGuard;
use cid::Cid;
use ed25519_dalek::SigningKey;
use tokio::io::{stderr, stdout};
use tokio::sync::{mpsc, watch};
use tracing::Instrument;

use crate::cell::{Builder, Program};
use crate::host::SwarmCommand;
use crate::services::CompileRequest;

mod compilation;
pub use compilation::Compilation;
mod preparation;
mod registration;
#[cfg(test)]
pub(crate) use preparation::test_support;
pub use preparation::PreparedKernel;

/// Content identity computed during preparation, before a generation runs.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct Identity {
    pub cid: String,
    pub source: String,
    pub wasm_blake3: String,
    pub source_cid: Option<String>,
    pub size: usize,
}

/// Identity of a running generation, distinct from its readiness state.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct RunningIdentity {
    #[serde(flatten)]
    pub content: Identity,
    pub epoch_seq: u64,
    pub effective_root: Cid,
}

#[derive(Debug)]
struct PublishedIdentity {
    identity: RunningIdentity,
    owner: Arc<()>,
}

/// Shared identity state keeps `/version` available before Kubo and PID0.
/// Reads hide any snapshot that no longer matches the authoritative epoch.
#[derive(Clone, Debug)]
pub struct IdentityState {
    epoch_rx: watch::Receiver<authority::Epoch>,
    current: Arc<Mutex<Option<PublishedIdentity>>>,
}

impl IdentityState {
    pub fn pending(epoch_rx: watch::Receiver<authority::Epoch>) -> Self {
        Self {
            epoch_rx,
            current: Arc::new(Mutex::new(None)),
        }
    }

    pub fn pending_source(&self) -> String {
        "<pending: /boot/kernel.wasm>".to_owned()
    }

    pub fn get(&self) -> Option<RunningIdentity> {
        // Keep the epoch read fence until the coherent identity is copied.
        let epoch = self.epoch_rx.borrow();
        let current = self
            .current
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        current.as_ref().and_then(|published| {
            let identity = &published.identity;
            (epoch.seq == identity.epoch_seq && epoch.root == Some(identity.effective_root))
                .then(|| identity.clone())
        })
    }

    /// Confirm the epoch/root approved by Deployment's source admission.
    /// A later revocation can race admitted execution; epoch-bound authority
    /// still rejects that execution's capabilities and readiness commit.
    fn publish(
        &self,
        content: Identity,
        issued_seq: u64,
        effective_root: Cid,
        terminate_rx: &watch::Receiver<()>,
    ) -> Option<IdentityGuard> {
        let epoch = self.epoch_rx.borrow();
        if epoch.seq != issued_seq
            || epoch.root != Some(effective_root)
            || terminate_rx.has_changed().unwrap_or(true)
        {
            return None;
        }
        let owner = Arc::new(());
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *current = Some(PublishedIdentity {
            identity: RunningIdentity {
                content,
                epoch_seq: issued_seq,
                effective_root,
            },
            owner: Arc::clone(&owner),
        });
        Some(IdentityGuard {
            current: Arc::clone(&self.current),
            owner,
        })
    }

    #[cfg(test)]
    pub(crate) fn publish_for_test(
        &self,
        content: Identity,
        issued_seq: u64,
        effective_root: Cid,
    ) -> impl Drop {
        let (_terminate_tx, terminate_rx) = watch::channel(());
        self.publish(content, issued_seq, effective_root, &terminate_rx)
            .expect("test identity must match its authoritative epoch")
    }
}

/// The generation owns this guard from admission through exit or cancellation.
/// Pointer identity also distinguishes two generations with identical content.
struct IdentityGuard {
    current: Arc<Mutex<Option<PublishedIdentity>>>,
    owner: Arc<()>,
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        let mut current = self
            .current
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if current
            .as_ref()
            .is_some_and(|published| Arc::ptr_eq(&published.owner, &self.owner))
        {
            *current = None;
        }
    }
}

impl serde::Serialize for IdentityState {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serde::Serialize::serialize(&self.get(), serializer)
    }
}

pub fn runtime_cid(bytes: &[u8]) -> Cid {
    cell::routing_key::derive(bytes)
}

/// Prepared filesystem root for one kernel generation.
#[derive(Clone)]
pub struct Root {
    cid: Cid,
    path: String,
    tree: Arc<cell::vfs::CidTree>,
}

impl Root {
    pub fn new(cid: Cid, tree: Arc<cell::vfs::CidTree>) -> Self {
        Self {
            cid,
            path: format!("/ipfs/{cid}"),
            tree,
        }
    }
}

/// Privileged Membrane bootstrap dependencies for one kernel generation.
#[derive(Clone)]
pub struct Bootstrap {
    network_state: rpc::NetworkState,
    swarm_cmd_tx: mpsc::Sender<SwarmCommand>,
    signing_key: Arc<SigningKey>,
    stream_control: libp2p_stream::Control,
    route_registry: Option<crate::dispatcher::server::RouteRegistry>,
    http_dial: rpc::http_client::HttpDialGrants,
    discovery_dialer: Option<crate::host::discovery::DiscoveryDialer>,
    discovery: Option<String>,
}

impl Bootstrap {
    pub fn new(
        network_state: rpc::NetworkState,
        swarm_cmd_tx: mpsc::Sender<SwarmCommand>,
        signing_key: Arc<SigningKey>,
        stream_control: libp2p_stream::Control,
        http_dial: impl Into<rpc::http_client::HttpDialGrants>,
    ) -> Self {
        Self {
            network_state,
            swarm_cmd_tx,
            signing_key,
            stream_control,
            route_registry: None,
            http_dial: http_dial.into(),
            discovery_dialer: None,
            discovery: None,
        }
    }

    /// Supply the Host admission handle used by production discovery.
    pub fn with_discovery_dialer(
        mut self,
        dialer: crate::host::discovery::DiscoveryDialer,
    ) -> Self {
        self.discovery_dialer = Some(dialer);
        self
    }

    /// Supply the explicit CLI discovery selection, which overrides
    /// `WW_DISCOVER` only when an effective discovery component exists.
    pub fn with_discovery(mut self, discovery: impl Into<String>) -> Self {
        self.discovery = Some(discovery.into());
        self
    }

    pub fn discovery(&self) -> Option<&str> {
        self.discovery.as_deref()
    }

    pub fn with_route_registry(
        mut self,
        registry: crate::dispatcher::server::RouteRegistry,
    ) -> Self {
        self.route_registry = Some(registry);
        self
    }
}

// A trusted embedder may further restrict a registered policy for one
// generation. No policy client or pending execution grant crosses threads.
type PolicyClient = authority::system_capnp::auth_policy::Client;
type PolicyBinding = dyn Fn(EpochGuard, PolicyClient) -> PolicyClient + Send + Sync;

#[derive(Clone)]
struct Binding {
    guard: EpochGuard,
    ceiling: crate::launcher::issuance::ExecutionCeiling,
    bind: Arc<PolicyBinding>,
}

/// Runtime construction inputs shared by the kernel and its child Executors.
#[derive(Clone)]
pub struct RuntimeInputs {
    #[cfg(native_cells)]
    operator: Option<Arc<crate::native::Operator>>,
    #[cfg(native_pull)]
    container_pull: Option<crate::container_pull::Settings>,
    applications: Option<Arc<crate::launcher::issuance::Applications>>,
    binding: Option<Binding>,
    content_client: Option<ipfs::HttpClient>,
    wasm_debug: bool,
    runtime_engine: cell::engine::RuntimeEngine,
    compile_tx: mpsc::Sender<CompileRequest>,
    cache_policy: rpc::CachePolicy,
    pinset_cache: Arc<cache::PinsetCache>,
    filesystem_resources: Arc<cache::HostResources>,
}

impl RuntimeInputs {
    #[cfg(native_cells)]
    pub fn with_native_profile(mut self, operator: Option<Arc<crate::native::Operator>>) -> Self {
        self.operator = operator;
        self
    }

    /// Permit PID0 to request container acquisition for authenticated Runtime grants.
    #[cfg(native_pull)]
    pub fn with_container_pull(mut self, settings: crate::container_pull::Settings) -> Self {
        self.container_pull = Some(settings);
        self
    }

    /// Native, generation-local constructors. The active policy chooses exports.
    pub fn with_applications(
        mut self,
        applications: Arc<crate::launcher::issuance::Applications>,
    ) -> Self {
        self.applications = Some(applications);
        self
    }

    /// Compose an application policy only for this exact registration epoch.
    /// The issuer intersects its ceiling with both PID0 and Host restrictions.
    pub fn with_policy_binding(
        mut self,
        guard: EpochGuard,
        ceiling: crate::launcher::issuance::ExecutionCeiling,
        bind: impl Fn(EpochGuard, PolicyClient) -> PolicyClient + Send + Sync + 'static,
    ) -> Self {
        self.binding = Some(Binding {
            guard,
            ceiling,
            bind: Arc::new(bind),
        });
        self
    }

    /// Use the same retrieval facility for PID0 and issued Runtime grants.
    pub fn with_content_client(mut self, client: ipfs::HttpClient) -> Self {
        self.content_client = Some(client);
        self
    }

    pub fn new(
        wasm_debug: bool,
        runtime_engine: cell::engine::RuntimeEngine,
        compile_tx: mpsc::Sender<CompileRequest>,
        cache_policy: rpc::CachePolicy,
        pinset_cache: Arc<cache::PinsetCache>,
        filesystem_resources: Arc<cache::HostResources>,
    ) -> Self {
        Self {
            #[cfg(native_cells)]
            operator: None,
            #[cfg(native_pull)]
            container_pull: None,
            applications: None,
            binding: None,
            content_client: None,
            wasm_debug,
            runtime_engine,
            compile_tx,
            cache_policy,
            pinset_cache,
            filesystem_resources,
        }
    }
}

/// Keeps kernel HTTP registrations live for exactly one generation.
#[must_use = "dropping the scope owner invalidates this kernel generation's registrations"]
pub struct RegistrationScope {
    sender: watch::Sender<()>,
}

impl RegistrationScope {
    fn new() -> Self {
        let (sender, _receiver) = watch::channel(());
        Self { sender }
    }

    fn receiver(&self) -> watch::Receiver<()> {
        self.sender.subscribe()
    }
}

/// Outcome of one kernel generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    StartupFailed(cell::proc::KernelStartupFailure),
    Exited(i32),
    Terminated,
}

/// Construction-to-launch handshake with the deployment's source observer.
/// Deployment drains authoritative updates before acknowledging admission.
pub struct LaunchAdmission {
    pub constructed: tokio::sync::oneshot::Sender<()>,
    pub admitted: tokio::sync::oneshot::Receiver<()>,
}

/// Host-owned lifecycle of one kernel Cell within one deployment epoch.
pub struct Generation {
    prepared: PreparedKernel,
    root: Root,
    guard: EpochGuard,
    identity_state: IdentityState,
    readiness_gate: Arc<authority::KernelReadyGate>,
    bootstrap: Bootstrap,
    runtime_inputs: RuntimeInputs,
    terminate_rx: watch::Receiver<()>,
    filesystem_ownership: cell::FilesystemOwnership,
    effects_publication: rpc::outbound::EffectsPublisher,
    effects_completion: rpc::outbound::EffectsCompletion,
    rpc_publication: UnboundRootRpc,
    rpc_completion: rpc::CleanupObserver,
    admission: LaunchAdmission,
}

struct GenerationCleanup {
    effects: rpc::outbound::CellEffects,
    proc_abort: tokio::task::AbortHandle,
    rpc: RootRpcOwner,
    readiness_gate: Arc<authority::KernelReadyGate>,
    identity: Option<IdentityGuard>,
}

impl Drop for GenerationCleanup {
    fn drop(&mut self) {
        self.effects.close();
        self.identity.take();
        self.readiness_gate.clear();
        self.proc_abort.abort();
        self.rpc.shutdown();
    }
}

/// Before binding, no root RPC exists and dropping this certifies an empty set.
struct UnboundRootRpc(Option<rpc::CleanupPublisher>);

impl Drop for UnboundRootRpc {
    fn drop(&mut self) {
        if let Some(publication) = self.0.take() {
            publication.cleaned(0);
        }
    }
}

struct RootRpcOwner(rpc::managed_rpc::ManagedRpcShutdown);

impl RootRpcOwner {
    fn shutdown(&self) {
        self.0.shutdown();
    }
}

impl Drop for RootRpcOwner {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl UnboundRootRpc {
    fn bind(
        mut self,
        driver: rpc::managed_rpc::ManagedRpc,
        terminal: Option<rpc::user_terminal::UserTerminal>,
    ) -> RootRpcOwner {
        let publication = self.0.take().expect("root RPC completion binds once");
        let owner = RootRpcOwner(driver.shutdown_handle());
        tokio::task::spawn_local(rpc::local_tasks::track(async move {
            // Outer Ok proves terminalization even when the protocol failed.
            // Losing this actual join task drops the publisher to Lost.
            let joined = driver.await;
            // Deployment waits for this proof even if the generation future
            // was cancelled. A successor must be able to bind immediately.
            if let Some(terminal) = terminal {
                if terminal.shutdown().await.is_err() {
                    return;
                }
            }
            if joined.is_ok() {
                publication.cleaned(0);
            }
        }));
        owner
    }
}

/// The worker closes native effect admission before dropping its borrowed Store.
struct KernelExecution {
    proc: cell::Proc,
    effects_close: rpc::outbound::EffectsCloseHandle,
}

impl KernelExecution {
    async fn run(mut self, _retirement: Option<crate::deployment::Retirement>) -> Result<()> {
        // Retire when PID0 returns, traps or is cancelled, before the
        // generation waits for filesystem, RPC and outbound cleanup.
        self.proc.run_borrowed().await
    }
}

impl Drop for KernelExecution {
    fn drop(&mut self) {
        self.effects_close.close();
    }
}

impl Generation {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        prepared: PreparedKernel,
        root: Root,
        guard: EpochGuard,
        identity_state: IdentityState,
        readiness_gate: Arc<authority::KernelReadyGate>,
        bootstrap: Bootstrap,
        runtime_inputs: RuntimeInputs,
        terminate_rx: watch::Receiver<()>,
        admission: LaunchAdmission,
    ) -> Result<Self, cache::AdmissionError> {
        let filesystem_resources = cache::CellResources::new(
            Arc::clone(&runtime_inputs.filesystem_resources),
            cache::CellLimits::default(),
        );
        let filesystem_ownership = cell::FilesystemOwnership::try_new(filesystem_resources)?;
        let (effects_publication, effects_completion) = rpc::outbound::effects_completion();
        let (rpc_publication, rpc_completion) = rpc::cleanup_channel();
        Ok(Self {
            prepared,
            root,
            guard,
            identity_state,
            readiness_gate,
            bootstrap,
            runtime_inputs,
            terminate_rx,
            filesystem_ownership,
            effects_publication,
            effects_completion,
            rpc_publication: UnboundRootRpc(Some(rpc_publication)),
            rpc_completion,
            admission,
        })
    }

    /// Repeatable proof that this generation's filesystem work and private
    /// cleanup have completed. Available before `run` is first polled.
    pub fn filesystem_completion(&self) -> cache::FsCompletion {
        self.filesystem_ownership.completion()
    }

    /// Completion of outbound effects, available before executor admission.
    pub fn effects_completion(&self) -> rpc::outbound::EffectsCompletion {
        self.effects_completion.clone()
    }

    /// Independent proof that the root RPC worker has actually joined.
    pub fn rpc_completion(&self) -> rpc::CleanupObserver {
        self.rpc_completion.clone()
    }

    /// Instantiate and run the kernel Cell, its privileged RPC system, and
    /// its generation-scoped registration lifetime.
    pub async fn run(self) -> Result<Outcome> {
        self.run_with_retirement(None).await
    }

    pub(crate) async fn run_with_retirement(
        self,
        retirement: Option<crate::deployment::Retirement>,
    ) -> Result<Outcome> {
        let Self {
            prepared,
            root,
            guard,
            identity_state,
            readiness_gate,
            bootstrap,
            runtime_inputs,
            mut terminate_rx,
            filesystem_ownership,
            effects_publication,
            effects_completion,
            rpc_publication,
            rpc_completion,
            admission,
        } = self;
        let outbound_registry = rpc::outbound::OutboundRegistry::default();
        let effects = outbound_registry.register_with_completion(effects_publication)?;

        anyhow::ensure!(
            identity_state.epoch_rx.same_channel(&guard.receiver),
            "kernel identity and generation must share the authoritative epoch channel"
        );
        if !generation_is_current(&guard, root.cid, &terminate_rx) {
            return Ok(Outcome::Terminated);
        }
        // The Host retains its guard across generations. A standalone Kernel
        // invocation retains the first-initialization guard until this run ends.
        let _telemetry_guard = crate::config::init_tracing();
        let discovery_activation = if bootstrap.discovery_dialer.is_some() {
            crate::host::discovery::HostDiscoveryActivation::resolve(
                &root.tree,
                bootstrap.discovery(),
            )
            .await?
        } else {
            crate::host::discovery::HostDiscoveryActivation::Absent
        };

        anyhow::ensure!(
            prepared.effective_root() == root.cid,
            "prepared kernel belongs to a different effective root"
        );
        tokio::select! {
            biased;
            _ = terminate_rx.changed() => return Ok(Outcome::Terminated),
            _ = generation_revoked(&guard, root.cid) => return Ok(Outcome::Terminated),
            result = prepared.check_execution_generation(
                root.tree.ipfs(), bootstrap.route_registry.is_some(),
                discovery_activation.config().is_some(),
                #[cfg(native_cells)]
                runtime_inputs.operator.as_deref(),
            ) => if let Err(error) = result {
                return match error.downcast::<cell::proc::KernelStartupFailure>() {
                    Ok(failure) => Ok(Outcome::StartupFailed(failure)),
                    Err(error) => Err(error),
                };
            },
        }
        if !generation_is_current(&guard, root.cid, &terminate_rx) {
            return Ok(Outcome::Terminated);
        }
        let identity = prepared.identity();
        tracing::info!(
            kernel_source = %identity.source,
            kernel_cid = %identity.cid,
            source_cid = %prepared.source_file(),
            bytes = identity.size,
            "Loaded selected kernel artifact"
        );
        let mut guest_env = prepare_guest_env(&root.path, &prepared.runtime_cid())?;
        #[cfg(native_cells)]
        if let Some(operator) = &runtime_inputs.operator {
            guest_env.push(operator.selection()?);
        }
        #[cfg(native_pull)]
        if runtime_inputs.container_pull.is_some() {
            guest_env.push("WW_CONTAINER_PULL=1".to_owned());
        }
        if let Some(value) = discovery_activation.discovery_env() {
            guest_env.push(format!("WW_DISCOVER={value}"));
        }
        let readiness_gate =
            Arc::new(readiness_gate.for_generation(guard.issued_seq, prepared.auth_required()));
        let stdin = kernel_stdin();
        let (mut builder, mut handles) = Builder::kernel(
            Program::ValidatedKernel(prepared.validated()),
            stdin,
            stdout(),
            stderr(),
            root.tree,
            readiness_gate.clone(),
            filesystem_ownership,
        );
        builder = builder
            .with_runtime_engine(runtime_inputs.runtime_engine.clone())
            .with_wasm_debug(runtime_inputs.wasm_debug)
            .with_env(guest_env)
            .with_cache(cache::CacheMode::Shared(
                runtime_inputs.pinset_cache.clone(),
            ));

        let filesystem_completion = builder.filesystem_completion();
        let filesystem_finalizer = builder
            .take_filesystem_finalizer()
            .expect("generation filesystem finalizer was already registered");
        tokio::task::spawn_local(
            rpc::local_tasks::track(async move {
                let _ = filesystem_finalizer.run().await;
            })
            .in_current_span(),
        );
        let construction = tokio::select! {
            biased;
            _ = terminate_rx.changed() => return Ok(Outcome::Terminated),
            _ = generation_revoked(&guard, root.cid) => return Ok(Outcome::Terminated),
            constructed = builder.build() => constructed,
        };
        let execution = match construction {
            Ok(mut proc) => {
                let abandon_effects = effects.close_handle();
                proc.set_abandon_cleanup(move || abandon_effects.close());
                KernelExecution {
                    proc,
                    effects_close: effects.close_handle(),
                }
            }
            Err(error) => {
                filesystem_completion.wait().await.map_err(|cleanup_error| {
                    anyhow::anyhow!(
                        "kernel Cell construction failed ({error:#}) and filesystem cleanup failed: {cleanup_error}"
                    )
                })?;
                return Err(error);
            }
        };
        let (reader, writer) = handles
            .take_host_split()
            .ok_or_else(|| anyhow::anyhow!("host stream was already consumed"))?;

        // The executor cannot observe Deployment's queued source messages.
        // Ask the authoritative owner to drain those messages after async
        // construction, then recheck the published epoch before launch.
        if admission.constructed.send(()).is_err() {
            return Ok(Outcome::Terminated);
        }
        tokio::select! {
            biased;
            _ = terminate_rx.changed() => return Ok(Outcome::Terminated),
            _ = generation_revoked(&guard, root.cid) => return Ok(Outcome::Terminated),
            admitted = admission.admitted => {
                if admitted.is_err() {
                    return Ok(Outcome::Terminated);
                }
            }
        }

        // Construction can await filesystem work. Recheck epoch, root, and
        // termination after it completes and before executable guest work or
        // a privileged Membrane is admitted. No await separates publication
        // from spawning the admitted process.
        let Some(identity_guard) =
            identity_state.publish(identity, guard.issued_seq, root.cid, &terminate_rx)
        else {
            drop(execution);
            filesystem_completion.wait().await.map_err(|error| {
                anyhow::anyhow!("canceled kernel construction filesystem cleanup failed: {error}")
            })?;
            return Ok(Outcome::Terminated);
        };

        let registration_scope = RegistrationScope::new();
        let policy = prepared
            .auth_required()
            .then(|| std::rc::Rc::new(std::cell::OnceCell::new()));
        let mut extras = if let Some(policy) = &policy {
            registration::root_export(
                readiness_gate.clone(),
                policy.clone(),
                effects.origin(),
                guard.clone(),
                runtime_inputs.clone(),
                outbound_registry.clone(),
            )?
        } else {
            rpc::NamedCapabilities::default()
        };
        let mut discovery = None;
        if let Some(config) = discovery_activation.config() {
            let dialer = bootstrap
                .discovery_dialer
                .clone()
                .expect("discovery config requires a Host dialer");
            let runtime = crate::host::discovery::HostDiscovery::start(
                guard.clone(),
                bootstrap.network_state.clone(),
                dialer,
                config,
            )?;
            let previous = extras;
            let combined = runtime
                .named_capabilities()
                .and_then(|caps| merge_named_capabilities(previous, caps));
            extras = match combined {
                Ok(combined) => combined,
                Err(error) => {
                    runtime.shutdown().await;
                    return Err(error.into());
                }
            };
            discovery = Some(runtime);
        }
        // Reserve the Host protocol before PID0 can initialize. The listener
        // admits no streams until the same generation commits readiness.
        let user_terminal = if let Some(policy) = policy {
            match bootstrap.network_state.bind_user_terminal(
                bootstrap.stream_control.clone(),
                guard.clone(),
                readiness_gate.clone(),
                policy,
            ) {
                Ok(listener) => Some(listener),
                Err(error) => {
                    if let Some(discovery) = discovery.take() {
                        discovery.shutdown().await;
                    }
                    return Err(error.into());
                }
            }
        } else {
            None
        };
        let runtime_client = crate::launcher::create_runtime_client_with_outbound_registry(
            runtime_inputs.wasm_debug,
            guard.clone(),
            runtime_inputs.runtime_engine,
            Some(runtime_inputs.compile_tx),
            runtime_inputs.cache_policy,
            Some(runtime_inputs.pinset_cache),
            runtime_inputs.filesystem_resources,
            outbound_registry.clone(),
            runtime_inputs.content_client,
        );
        let rpc_system = rpc::graft::build_kernel_membrane_rpc_owned(
            reader,
            writer,
            bootstrap.network_state,
            bootstrap.swarm_cmd_tx,
            guard.receiver.clone(),
            readiness_gate.clone(),
            Some(bootstrap.signing_key),
            bootstrap.stream_control,
            bootstrap.route_registry,
            runtime_client,
            extras,
            prepared.bin_directory(),
            bootstrap.http_dial,
            guard.issued_seq,
            registration_scope.receiver(),
            outbound_registry,
            effects.origin(),
        );

        let mut proc_task = tokio::spawn(execution.run(retirement).in_current_span());
        let mut cleanup = GenerationCleanup {
            effects,
            proc_abort: proc_task.abort_handle(),
            rpc: rpc_publication.bind(rpc_system, user_terminal),
            readiness_gate: readiness_gate.clone(),
            identity: Some(identity_guard),
        };
        let outcome = tokio::select! {
            joined = &mut proc_task => map_join_outcome(joined),
            changed = terminate_rx.changed() => {
                if changed.is_ok() {
                    readiness_gate.clear();
                    cleanup.effects.close();
                    proc_task.abort();
                    let _ = (&mut proc_task).await;
                    Outcome::Terminated
                } else {
                    map_join_outcome(proc_task.await)
                }
            }
        };

        cleanup.effects.close();
        cleanup.identity.take();
        readiness_gate.clear();
        drop(registration_scope);
        cleanup.rpc.shutdown();
        if let Some(discovery) = discovery.take() {
            discovery.shutdown().await;
        }
        let (filesystem_result, rpc_result, effects_result) = tokio::join!(
            filesystem_completion.wait(),
            rpc_completion.wait(),
            effects_completion.wait(),
        );
        let _rpc_outcome =
            rpc_result.map_err(|error| anyhow::anyhow!("kernel RPC worker was lost: {error}"))?;
        effects_result.map_err(|error| {
            tracing::error!(
                event_code = rpc::observability::EventCode::CellCleanupFailed as u16,
                error = &error as &dyn std::error::Error,
                "kernel outbound cleanup was not certified"
            );
            anyhow::anyhow!("kernel outbound cleanup failed: {error}")
        })?;
        filesystem_result.map_err(|error| {
            anyhow::anyhow!("kernel generation filesystem cleanup failed: {error}")
        })?;
        tracing::debug!(?outcome, "Kernel generation exited");
        Ok(outcome)
    }
}

fn merge_named_capabilities(
    first: rpc::NamedCapabilities,
    second: rpc::NamedCapabilities,
) -> capnp::Result<rpc::NamedCapabilities> {
    let entries = first
        .iter()
        .chain(second.iter())
        .map(|entry| (entry.name().to_owned(), entry.capability().clone()))
        .collect::<Vec<_>>();
    rpc::NamedCapabilities::try_from_pairs(entries)
}

fn generation_is_current(
    guard: &EpochGuard,
    root: Cid,
    terminate_rx: &watch::Receiver<()>,
) -> bool {
    let epoch = guard.receiver.borrow();
    epoch.seq == guard.issued_seq
        && epoch.root == Some(root)
        && !terminate_rx.has_changed().unwrap_or(true)
}

async fn generation_revoked(guard: &EpochGuard, root: Cid) {
    let mut receiver = guard.receiver.clone();
    loop {
        {
            let epoch = receiver.borrow_and_update();
            if epoch.seq != guard.issued_seq || epoch.root != Some(root) {
                return;
            }
        }
        if receiver.changed().await.is_err() {
            // A fixed guard has no sender. Closing a watch channel alone does
            // not change its last authoritative epoch; termination is separate.
            std::future::pending::<()>().await;
        }
    }
}

/// Kernel stdin is never bridged from the host terminal. Give the kernel
/// Cell an immediately closed stdin stream.
fn kernel_stdin() -> Box<dyn tokio::io::AsyncRead + Send + Sync + Unpin + 'static> {
    let (reader, writer) = tokio::io::duplex(1);
    drop(writer);
    Box::new(reader)
}

fn prepare_guest_env(root: &str, artifact_cid: &Cid) -> Result<Vec<String>> {
    let mut env = vec!["PATH=/bin".to_string(), format!("WW_ROOT={root}")];
    env.push(format!("WW_CELL_CID={artifact_cid}"));
    Ok(env)
}

fn map_join_outcome(joined: Result<Result<()>, tokio::task::JoinError>) -> Outcome {
    match joined {
        Ok(Ok(())) => Outcome::Exited(0),
        Ok(Err(error)) => {
            tracing::error!(
                event_code = rpc::observability::EventCode::CellFailed as u16,
                error = error.as_ref() as &dyn std::error::Error,
                "Kernel Cell error"
            );
            match error.downcast_ref::<cell::proc::KernelStartupFailure>() {
                Some(failure) => Outcome::StartupFailed(failure.clone()),
                None => Outcome::Exited(1),
            }
        }
        Err(error) => {
            tracing::error!(
                event_code = rpc::observability::EventCode::CellFailed as u16,
                error = &error as &dyn std::error::Error,
                "Kernel Cell task join error"
            );
            Outcome::Exited(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const TEST_CID: &str = "bafkr4if3s6yv23hd3hgfvftj2g2uwdrqazv53p36p5lqyy7n77d5t5p54a";

    struct KernelBootstrap {
        _dropped: tokio::sync::oneshot::Sender<()>,
    }
    impl authority::system_capnp::membrane::Server for KernelBootstrap {}

    #[test]
    fn discovery_extras_merge_with_auth_and_reject_duplicates() {
        struct ExtraStub;
        impl authority::system_capnp::stat::Server for ExtraStub {}
        let client: authority::system_capnp::stat::Client = capnp_rpc::new_client(ExtraStub);
        let auth =
            rpc::NamedCapabilities::try_from_pairs([("auth.register", client.client.clone())])
                .unwrap();
        let discovery = rpc::NamedCapabilities::try_from_pairs([
            ("discovery.interfaces", client.client.clone()),
            ("discovery.connectivity", client.client.clone()),
        ])
        .unwrap();
        let merged = merge_named_capabilities(auth.clone(), discovery).unwrap();
        let names: Vec<_> = merged.iter().map(|entry| entry.name()).collect();
        assert_eq!(
            names,
            [
                "auth.register",
                "discovery.interfaces",
                "discovery.connectivity"
            ]
        );
        assert!(merge_named_capabilities(auth.clone(), auth).is_err());
    }

    #[test]
    fn root_rpc_completion_distinguishes_unstarted_from_lost_worker() {
        let (publication, empty) = rpc::cleanup_channel();
        drop(UnboundRootRpc(Some(publication)));
        assert_eq!(empty.state(), rpc::CleanupState::Cleaned(0));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _runtime = runtime.enter();
        let local = tokio::task::LocalSet::new();
        let (publication, bound) = rpc::cleanup_channel();
        let owner = {
            use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
            use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
            let _local = local.enter();
            let (stream, _peer) = tokio::io::duplex(1024);
            let (reader, writer) = tokio::io::split(stream);
            let rpc = rpc::managed_rpc::ManagedRpc::spawn(rpc::managed_rpc::ManagedRpcSystem::new(
                Box::new(VatNetwork::new(
                    reader.compat(),
                    writer.compat_write(),
                    Side::Server,
                    Default::default(),
                )),
                None,
            ));
            UnboundRootRpc(Some(publication)).bind(rpc, None)
        };
        assert_eq!(bound.state(), rpc::CleanupState::Running);
        drop(local);
        assert_eq!(
            bound.state(),
            rpc::CleanupState::Lost(rpc::LostReason::OwnerDropped)
        );
        drop(owner);
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn generation_owner_loss_cancels_host_process_and_disconnects_rpc() {
        use capnp_rpc::{rpc_twoparty_capnp::Side, twoparty::VatNetwork};
        use rpc::managed_rpc::{ManagedRpc, ManagedRpcSystem};
        use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
        tokio::task::LocalSet::new()
            .run_until(async {
                let root = runtime_cid(b"root");
                let (_epoch_tx, epoch_rx) = watch::channel(authority::Epoch {
                    seq: 1,
                    head: vec![],
                    root: Some(root),
                });
                let identity_state = IdentityState::pending(epoch_rx.clone());
                let (_terminate_tx, terminate_rx) = watch::channel(());
                let identity = identity_state
                    .publish(test_identity(), 1, root, &terminate_rx)
                    .unwrap();
                let ready = Arc::new(authority::KernelReadyGate::new(epoch_rx.clone()));
                let behaviour = libp2p_stream::Behaviour::new();
                let mut control = behaviour.new_control();
                let protocol = libp2p::StreamProtocol::new(rpc::user_terminal::PROTOCOL);
                let terminal = rpc::NetworkState::new()
                    .bind_user_terminal(
                        control.clone(),
                        EpochGuard {
                            issued_seq: 1,
                            receiver: epoch_rx,
                        },
                        ready.clone(),
                        Default::default(),
                    )
                    .unwrap();
                assert!(control.accept(protocol.clone()).is_err());
                ready.bind_generation(1);
                ready.kernel_ready().unwrap();
                let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
                let bootstrap: authority::system_capnp::membrane::Client =
                    capnp_rpc::new_client(KernelBootstrap {
                        _dropped: dropped_tx,
                    });
                let (stream, _peer) = tokio::io::duplex(8192);
                let (reader, writer) = tokio::io::split(stream);
                let mut rpc = ManagedRpcSystem::new(
                    Box::new(VatNetwork::new(
                        reader.compat(),
                        writer.compat_write(),
                        Side::Server,
                        Default::default(),
                    )),
                    Some(bootstrap.client),
                );
                let retained: authority::system_capnp::membrane::Client =
                    rpc.bootstrap(Side::Client);
                let proc = tokio::spawn(std::future::pending::<()>());
                let (rpc_publication, rpc_completion) = rpc::cleanup_channel();
                let owner = GenerationCleanup {
                    effects: rpc::outbound::OutboundRegistry::default()
                        .register()
                        .unwrap(),
                    proc_abort: proc.abort_handle(),
                    rpc: UnboundRootRpc(Some(rpc_publication))
                        .bind(ManagedRpc::spawn(rpc), Some(terminal)),
                    readiness_gate: ready.clone(),
                    identity: Some(identity),
                };
                drop(owner);
                assert!(identity_state.get().is_none());
                assert!(!ready.is_ready());
                assert!(proc.await.unwrap_err().is_cancelled());
                assert!(
                    tokio::time::timeout(std::time::Duration::from_secs(2), dropped_rx)
                        .await
                        .unwrap()
                        .is_err()
                );
                assert!(retained.graft_request().send().promise.await.is_err());
                assert_eq!(rpc_completion.wait().await, Ok(0));
                assert!(control.accept(protocol).is_ok());
            })
            .await;
    }

    fn test_identity() -> Identity {
        Identity {
            cid: runtime_cid(b"kernel").to_string(),
            source: "/ipfs/root/boot/kernel.wasm".to_owned(),
            wasm_blake3: blake3::hash(b"kernel").to_hex().to_string(),
            source_cid: Some(TEST_CID.to_owned()),
            size: 6,
        }
    }

    fn test_epoch(seq: u64, root: Option<Cid>) -> authority::Epoch {
        authority::Epoch {
            seq,
            root,
            head: Vec::new(),
        }
    }

    struct TestGeneration {
        generation: Generation,
        identity: IdentityState,
        epoch_tx: watch::Sender<authority::Epoch>,
        terminate_tx: watch::Sender<()>,
        constructed_rx: tokio::sync::oneshot::Receiver<()>,
        admit_tx: tokio::sync::oneshot::Sender<()>,
    }

    pub(super) async fn test_runtime_inputs(client: crate::ipfs::HttpClient) -> RuntimeInputs {
        let resources = crate::services::test_filesystem_resources();
        let pinset_cache = Arc::new(
            cache::PinsetCache::new(
                Arc::new(crate::deployment::RetainedPinner::new(client)),
                1024,
                resources.clone(),
            )
            .await
            .unwrap(),
        );
        let (compile_tx, _compile_rx) = mpsc::channel(1);
        RuntimeInputs::new(
            false,
            test_support::runtime(),
            compile_tx,
            rpc::CachePolicy::Shared,
            pinset_cache,
            resources,
        )
    }

    async fn test_generation(staging_dir: PathBuf) -> TestGeneration {
        let root_cid = test_support::ROOT.parse().unwrap();
        let (epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root_cid)));
        let identity_state = IdentityState::pending(epoch_rx.clone());
        let readiness_gate = Arc::new(authority::KernelReadyGate::new(epoch_rx.clone()));
        let client = crate::ipfs::HttpClient::new("http://127.0.0.1:1".into());
        let runtime_inputs = test_runtime_inputs(client.clone()).await;
        let tree = Arc::new(cell::vfs::CidTree::new(
            root_cid,
            client,
            staging_dir,
            runtime_inputs.filesystem_resources.clone(),
            crate::services::test_filesystem_scope(),
        ));
        let (swarm_cmd_tx, _swarm_cmd_rx) = mpsc::channel(1);
        let (terminate_tx, terminate_rx) = watch::channel(());
        let (constructed_tx, constructed_rx) = tokio::sync::oneshot::channel();
        let (admit_tx, admit_rx) = tokio::sync::oneshot::channel();
        let generation = Generation::new(
            test_support::prepared(test_support::ROOT),
            Root::new(root_cid, tree),
            EpochGuard {
                issued_seq: 1,
                receiver: epoch_rx,
            },
            identity_state.clone(),
            readiness_gate,
            Bootstrap::new(
                rpc::NetworkState::new(),
                swarm_cmd_tx,
                Arc::new(SigningKey::from_bytes(&[7; 32])),
                libp2p_stream::Behaviour::new().new_control(),
                Vec::new(),
            ),
            runtime_inputs,
            terminate_rx,
            LaunchAdmission {
                constructed: constructed_tx,
                admitted: admit_rx,
            },
        )
        .unwrap();
        TestGeneration {
            generation,
            identity: identity_state,
            epoch_tx,
            terminate_tx,
            constructed_rx,
            admit_tx,
        }
    }

    #[tokio::test]
    async fn generation_rejects_identity_from_an_unrelated_epoch_channel() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let staging = tempfile::tempdir().unwrap();
                let TestGeneration {
                    mut generation,
                    identity,
                    epoch_tx: _epoch_tx,
                    terminate_tx: _terminate_tx,
                    constructed_rx: _constructed_rx,
                    admit_tx,
                } = test_generation(staging.path().to_owned()).await;
                let (_unrelated_tx, unrelated_rx) =
                    watch::channel(generation.guard.receiver.borrow().clone());
                let unrelated_identity = IdentityState::pending(unrelated_rx);
                generation.identity_state = unrelated_identity.clone();
                let completion = generation.filesystem_completion();
                admit_tx.send(()).unwrap();

                let error = generation.run().await.unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("share the authoritative epoch channel"),
                    "{error:#}"
                );
                completion.wait().await.unwrap();
                assert!(identity.get().is_none());
                assert!(unrelated_identity.get().is_none());
            })
            .await;
    }

    #[tokio::test]
    async fn failed_async_generation_construction_never_publishes_identity() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let staging_file = tempfile::NamedTempFile::new().unwrap();
                let TestGeneration {
                    generation,
                    identity,
                    epoch_tx: _epoch_tx,
                    terminate_tx: _terminate_tx,
                    ..
                } = test_generation(staging_file.path().to_owned()).await;
                let completion = generation.filesystem_completion();
                let error = generation.run().await.unwrap_err();
                assert!(
                    format!("{error:#}").contains("failed to preopen CidTree staging dir"),
                    "{error:#}"
                );
                completion.wait().await.unwrap();
                assert!(identity.get().is_none());
            })
            .await;
    }

    #[tokio::test]
    async fn generation_process_keeps_its_cell_span_across_spawn() {
        use tracing::Instrument;
        struct Writer(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Writer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let output = Arc::new(Mutex::new(Vec::<u8>::new()));
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .json()
            .with_ansi(false)
            .with_writer(move || Writer(writer.clone()))
            .finish();
        let _subscriber = tracing::subscriber::set_default(subscriber);
        tokio::task::LocalSet::new()
            .run_until(async {
                let first_dir = tempfile::tempdir().unwrap();
                let second_dir = tempfile::tempdir().unwrap();
                let first = test_generation(first_dir.path().to_owned()).await;
                let second = test_generation(second_dir.path().to_owned()).await;
                let first_task = tokio::task::spawn_local(
                    first
                        .generation
                        .run()
                        .instrument(tracing::info_span!("cell", cell_name = "kernel-a")),
                );
                let second_task = tokio::task::spawn_local(
                    second
                        .generation
                        .run()
                        .instrument(tracing::info_span!("cell", cell_name = "kernel-b")),
                );
                first.constructed_rx.await.unwrap();
                second.constructed_rx.await.unwrap();
                tracing::info!("unrelated-kernel-probe");
                first.admit_tx.send(()).unwrap();
                second.admit_tx.send(()).unwrap();
                assert!(matches!(
                    first_task.await.unwrap().unwrap(),
                    Outcome::StartupFailed(_)
                ));
                assert!(matches!(
                    second_task.await.unwrap().unwrap(),
                    Outcome::StartupFailed(_)
                ));
            })
            .await;
        let events: Vec<serde_json::Value> = String::from_utf8(output.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let mut owners = Vec::new();
        for event in events {
            if event["fields"]["message"] == "unrelated-kernel-probe" {
                assert!(event.get("span").is_none(), "{event}");
            }
            if event["fields"]["message"] == "fuel.initial" {
                assert_eq!(event["span"]["name"], "cell", "{event}");
                owners.push(event["span"]["cell_name"].as_str().unwrap().to_owned());
            }
        }
        owners.sort();
        assert_eq!(owners, ["kernel-a", "kernel-b"]);
    }

    #[tokio::test]
    async fn generation_dropped_before_first_poll_certifies_empty_rpc_and_effects() {
        let staging = tempfile::tempdir().unwrap();
        let fixture = test_generation(staging.path().to_owned()).await;
        let filesystem = fixture.generation.filesystem_completion();
        let effects = fixture.generation.effects_completion();
        let rpc = fixture.generation.rpc_completion();
        drop(fixture.generation);
        filesystem.wait().await.unwrap();
        let effects = effects.wait().await.unwrap();
        assert!(effects.closed);
        assert_eq!(effects.active, 0);
        assert_eq!(effects.committed, 0);
        assert_eq!(rpc.wait().await, Ok(0));
    }

    #[tokio::test]
    async fn immediate_generation_exit_clears_identity_after_enqueue() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let staging = tempfile::tempdir().unwrap();
                let TestGeneration {
                    generation,
                    identity,
                    epoch_tx: _epoch_tx,
                    terminate_tx: _terminate_tx,
                    constructed_rx,
                    admit_tx,
                } = test_generation(staging.path().to_owned()).await;
                let completion = generation.filesystem_completion();
                let effects = generation.effects_completion();
                let rpc = generation.rpc_completion();
                let worker = tokio::task::spawn_local(generation.run());
                constructed_rx.await.unwrap();
                assert!(identity.get().is_none());
                admit_tx.send(()).unwrap();
                assert!(matches!(
                    worker.await.unwrap().unwrap(),
                    Outcome::StartupFailed(_)
                ));
                completion.wait().await.unwrap();
                assert!(effects.wait().await.unwrap().closed);
                assert_eq!(rpc.wait().await, Ok(0));
                assert!(identity.get().is_none());
            })
            .await;
    }

    #[tokio::test]
    async fn generation_rechecks_epoch_and_root_after_async_construction() {
        tokio::task::LocalSet::new()
            .run_until(async {
                for replacement in [
                    test_epoch(2, None),
                    test_epoch(1, Some(runtime_cid(b"different root"))),
                ] {
                    let staging = tempfile::tempdir().unwrap();
                    let TestGeneration {
                        generation,
                        identity,
                        epoch_tx,
                        terminate_tx: _terminate_tx,
                        constructed_rx,
                        admit_tx,
                    } = test_generation(staging.path().to_owned()).await;
                    let completion = generation.filesystem_completion();
                    let ready = generation.readiness_gate.clone();
                    let worker = tokio::task::spawn_local(generation.run());
                    constructed_rx.await.unwrap();
                    assert!(identity.get().is_none());
                    epoch_tx.send_replace(replacement);
                    // Approval and revocation are both ready. Revocation must win.
                    admit_tx.send(()).unwrap();
                    assert_eq!(worker.await.unwrap().unwrap(), Outcome::Terminated);
                    completion.wait().await.unwrap();
                    assert!(identity.get().is_none());
                    assert!(!ready.is_ready());
                }
            })
            .await;
    }

    #[tokio::test]
    async fn generation_abort_while_waiting_for_admission_never_publishes_identity() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let staging = tempfile::tempdir().unwrap();
                let TestGeneration {
                    generation,
                    identity,
                    epoch_tx: _epoch_tx,
                    terminate_tx: _terminate_tx,
                    constructed_rx,
                    admit_tx: _admit_tx,
                } = test_generation(staging.path().to_owned()).await;
                let completion = generation.filesystem_completion();
                let worker = tokio::task::spawn_local(generation.run());
                constructed_rx.await.unwrap();
                assert!(identity.get().is_none());
                worker.abort();
                assert!(worker.await.unwrap_err().is_cancelled());
                completion.wait().await.unwrap();
                assert!(identity.get().is_none());
            })
            .await;
    }

    #[test]
    fn identity_admission_checks_epoch_root_and_termination() {
        let root = runtime_cid(b"root");
        let (epoch_tx, epoch_rx) = watch::channel(test_epoch(1, None));
        let state = IdentityState::pending(epoch_rx);
        let (terminate_tx, terminate_rx) = watch::channel(());
        assert_eq!(state.pending_source(), "<pending: /boot/kernel.wasm>");
        assert!(state.get().is_none());
        assert!(state
            .publish(test_identity(), 1, root, &terminate_rx)
            .is_none());
        epoch_tx.send_replace(test_epoch(1, Some(root)));
        assert!(state
            .publish(test_identity(), 0, root, &terminate_rx)
            .is_none());
        assert!(state
            .publish(
                test_identity(),
                1,
                runtime_cid(b"wrong root"),
                &terminate_rx
            )
            .is_none());
        terminate_tx.send_replace(());
        assert!(state
            .publish(test_identity(), 1, root, &terminate_rx)
            .is_none());
        drop(terminate_tx);
        assert!(state
            .publish(test_identity(), 1, root, &terminate_rx)
            .is_none());
        assert!(state.get().is_none());
    }

    #[test]
    fn identity_hides_unrooted_and_mismatched_epochs_before_cleanup() {
        let root = runtime_cid(b"root");
        let (epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root)));
        let state = IdentityState::pending(epoch_rx);
        let (_terminate_tx, terminate_rx) = watch::channel(());
        let _identity = state
            .publish(test_identity(), 1, root, &terminate_rx)
            .unwrap();
        let running = state.get().unwrap();
        assert_eq!(running.content.cid, runtime_cid(b"kernel").to_string());
        assert_eq!(running.content.source_cid.as_deref(), Some(TEST_CID));
        assert_ne!(
            running.content.source_cid.as_deref(),
            Some(running.content.cid.as_str())
        );
        assert_eq!(running.epoch_seq, 1);
        assert_eq!(running.effective_root, root);

        epoch_tx.send_replace(test_epoch(1, Some(runtime_cid(b"different root"))));
        assert!(state.get().is_none());
        epoch_tx.send_replace(test_epoch(2, None));
        assert!(state.get().is_none());
        epoch_tx.send_replace(test_epoch(2, Some(root)));
        assert!(state.get().is_none());
        assert!(state
            .publish(test_identity(), 1, root, &terminate_rx)
            .is_none());
    }

    #[test]
    fn same_kernel_bytes_receive_new_epoch_and_old_cleanup_cannot_clear_them() {
        let root = runtime_cid(b"root");
        let (epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root)));
        let state = IdentityState::pending(epoch_rx);
        let (_terminate_tx, terminate_rx) = watch::channel(());
        let old = state
            .publish(test_identity(), 1, root, &terminate_rx)
            .unwrap();
        epoch_tx.send_replace(test_epoch(2, Some(root)));
        assert!(state.get().is_none());
        let current = state
            .publish(test_identity(), 2, root, &terminate_rx)
            .unwrap();
        drop(old);
        let running = state.get().unwrap();
        assert_eq!(running.epoch_seq, 2);
        assert_eq!(running.content, test_identity());
        drop(current);
        assert!(state.get().is_none());
    }

    #[test]
    fn identity_cleanup_uses_generation_owner_even_when_epoch_and_bytes_match() {
        let root = runtime_cid(b"root");
        let (_epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root)));
        let state = IdentityState::pending(epoch_rx);
        let (_terminate_tx, terminate_rx) = watch::channel(());
        let old = state
            .publish(test_identity(), 1, root, &terminate_rx)
            .unwrap();
        let current = state
            .publish(test_identity(), 1, root, &terminate_rx)
            .unwrap();
        drop(old);
        assert!(state.get().is_some());
        drop(current);
        assert!(state.get().is_none());
    }

    #[tokio::test]
    async fn identity_clears_when_enqueued_execution_exits_immediately() {
        let root = runtime_cid(b"root");
        let (_epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root)));
        let state = IdentityState::pending(epoch_rx);
        let (_terminate_tx, terminate_rx) = watch::channel(());
        let worker_state = state.clone();
        tokio::spawn(async move {
            let _identity = worker_state
                .publish(test_identity(), 1, root, &terminate_rx)
                .unwrap();
        })
        .await
        .unwrap();
        // The launcher has no publication to perform after the worker exits.
        assert!(state.get().is_none());
    }

    #[tokio::test]
    async fn identity_clears_after_panic_and_abort() {
        let root = runtime_cid(b"root");
        let (_epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root)));
        let state = IdentityState::pending(epoch_rx);
        let (_terminate_tx, terminate_rx) = watch::channel(());
        let worker_state = state.clone();
        let worker_terminate_rx = terminate_rx.clone();
        let panicked = tokio::spawn(async move {
            let _identity = worker_state
                .publish(test_identity(), 1, root, &worker_terminate_rx)
                .unwrap();
            panic!("injected generation panic");
        })
        .await
        .unwrap_err();
        assert!(panicked.is_panic());
        assert!(state.get().is_none());

        let (published_tx, published_rx) = tokio::sync::oneshot::channel();
        let worker_state = state.clone();
        let worker = tokio::spawn(async move {
            let _identity = worker_state
                .publish(test_identity(), 1, root, &terminate_rx)
                .unwrap();
            published_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        published_rx.await.unwrap();
        assert!(state.get().is_some());
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        assert!(state.get().is_none());
    }

    #[tokio::test]
    async fn generation_revocation_observes_updates_that_precede_its_first_poll() {
        let root = runtime_cid(b"root");
        let (epoch_tx, epoch_rx) = watch::channel(test_epoch(1, Some(root)));
        let guard = EpochGuard {
            issued_seq: 1,
            receiver: epoch_rx,
        };
        let (_terminate_tx, terminate_rx) = watch::channel(());
        assert!(generation_is_current(&guard, root, &terminate_rx));
        let revoked = generation_revoked(&guard, root);
        epoch_tx.send_replace(test_epoch(2, None));
        revoked.await;
        assert!(!generation_is_current(&guard, root, &terminate_rx));
    }
}
